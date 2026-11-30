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
