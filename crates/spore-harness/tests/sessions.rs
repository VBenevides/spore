use serde_json::json;
use spore_agent::SessionStore;
use spore_harness::sessions::Session;
use spore_models::{Message, Reply, ToolCall};
use std::io::Write;

#[test]
fn restart_preserves_records_and_rejects_competing_writers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut first = Session::open(&path).unwrap();
    first.append(json!({"type":"message","message":{"role":"user","text":"hello","tool_calls":[],"tool_call_id":null,"is_error":false}})).unwrap();
    assert!(Session::open(&path).is_err());
    drop(first);
    let second = Session::open(&path).unwrap();
    assert_eq!(second.history().unwrap()[0].text, "hello");
}

#[test]
fn partial_tail_recovers_but_interior_corruption_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut session = Session::open(&path).unwrap();
    session.append(json!({"type":"note"})).unwrap();
    drop(session);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{partial")
        .unwrap();
    let recovered = Session::open(&path).unwrap();
    assert_eq!(recovered.records().len(), 1);
    drop(recovered);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"broken\n")
        .unwrap();
    assert!(Session::open(&path).is_err());
}

#[test]
fn an_interrupted_tool_call_is_dropped_and_the_session_stays_usable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut session = Session::open(&path).unwrap();
    session
        .append(json!({"type":"message","message":Message::user("go")}))
        .unwrap();
    let reply = Reply {
        text: "running".into(),
        tool_calls: vec![ToolCall {
            id: "call".into(),
            name: "bash".into(),
            arguments: json!({"command":"false"}),
        }],
        ..Default::default()
    };
    session
        .append(json!({"type":"message","message":Message::assistant(&reply)}))
        .unwrap();
    session
        .append(json!({"type":"tool_intent","id":"call"}))
        .unwrap();
    assert!(session.require_complete_calls().is_err());
    let messages = session.history().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[2].role, "tool");
    assert_eq!(messages[2].tool_call_id.as_deref(), Some("call"));
    assert!(messages[2].is_error);
    assert!(messages[2].text.contains("did not complete"));
}

fn open_with(entries: &[serde_json::Value]) -> (tempfile::TempDir, Session) {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::open(&dir.path().join("session.jsonl")).unwrap();
    for entry in entries {
        session.append(entry.clone()).unwrap();
    }
    (dir, session)
}

fn call_message(id: &str) -> serde_json::Value {
    let reply = Reply {
        text: "running".into(),
        tool_calls: vec![ToolCall {
            id: id.into(),
            name: "bash".into(),
            arguments: json!({"command":"true"}),
        }],
        ..Default::default()
    };
    json!({"type":"message","message":Message::assistant(&reply)})
}

#[test]
fn an_empty_journal_has_no_pending_calls() {
    let (_dir, session) = open_with(&[]);
    assert!(session.require_complete_calls().is_ok());
}

#[test]
fn a_tool_result_message_closes_its_announced_call() {
    let (_dir, session) = open_with(&[
        call_message("call"),
        json!({"type":"message","message":Message::tool("call", "done", false)}),
    ]);
    assert!(session.require_complete_calls().is_ok());
}

#[test]
fn an_outcome_or_a_reconciliation_closes_its_call() {
    let (_dir, outcome) = open_with(&[
        json!({"type":"tool_intent","id":"a"}),
        json!({"type":"tool_outcome","id":"a","message":Message::tool("a", "done", false)}),
    ]);
    assert!(outcome.require_complete_calls().is_ok());
    let (_dir, reconciled) = open_with(&[
        json!({"type":"tool_intent","id":"b"}),
        json!({"type":"tool_reconciliation","tool_id":"b"}),
    ]);
    assert!(reconciled.require_complete_calls().is_ok());
}

#[test]
fn an_announced_call_without_a_result_stays_pending() {
    let (_dir, session) = open_with(&[call_message("open")]);
    assert!(session.require_complete_calls().is_err());
    let (_dir, other) = open_with(&[
        call_message("one"),
        json!({"type":"message","message":Message::tool("two", "done", false)}),
    ]);
    assert!(other.require_complete_calls().is_err());
}

#[test]
fn a_non_string_intent_or_outcome_identity_is_refused_by_name() {
    let (_dir, intent) = open_with(&[json!({"type":"tool_intent","id":7})]);
    let error = intent.require_complete_calls().unwrap_err();
    assert!(error.to_string().contains("invalid tool intent"), "{error}");
    let (_dir, outcome) = open_with(&[json!({"type":"tool_outcome","id":null})]);
    let error = outcome.require_complete_calls().unwrap_err();
    assert!(
        error.to_string().contains("invalid tool outcome"),
        "{error}"
    );
}

#[test]
fn a_malformed_message_field_is_still_an_error() {
    for message in [
        json!("not an object"),
        json!({"role":"user"}),
        json!({"role":"user","text":"x","tool_calls":[{"id":"c"}]}),
        json!({"role":"user","text":"x","tool_calls":[{"id":3,"name":"n","arguments":{}}]}),
        json!({"role":"user","text":"x","tool_call_id":9}),
        json!({"role":"user","text":"x","is_error":"yes"}),
        json!({"role":"user","text":"x","images":[{"media_type":"image/png"}]}),
        json!({"role":"user","text":"x","images":[{"media_type":"image/png","data":"","extra":1}]}),
    ] {
        let (_dir, session) = open_with(&[json!({"type":"message","message":message.clone()})]);
        assert!(
            session.require_complete_calls().is_err(),
            "a malformed message was accepted: {message}"
        );
    }
}

#[test]
fn a_message_with_every_optional_field_is_accepted() {
    let mut message = Message::user("hello");
    message.provider_data = Some(json!([{"type":"reasoning","encrypted_content":"abc"}]));
    message.images.push(
        spore_models::ImagePart::new(
            "image/png",
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0],
            None,
        )
        .unwrap(),
    );
    let (_dir, session) = open_with(&[json!({"type":"message","message":message})]);
    assert!(session.require_complete_calls().is_ok());
}
