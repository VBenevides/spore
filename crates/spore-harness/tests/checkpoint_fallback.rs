use serde_json::json;
use spore_agent::{ContextPass, SessionStore};
use spore_harness::{context::ContextManager, pages, sessions::Session};
use spore_models::{Message, Request, scripted::ScriptedProvider};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn conversation(session: &mut Session) {
    session
        .append(json!({"type":"message","message":Message::user("Keep all instructions")}))
        .unwrap();
    session
        .append(json!({"type":"message","message":Message::assistant_text("Original answer")}))
        .unwrap();
}

#[test]
fn invalid_checkpoint_restores_originals_and_starts_one_durable_interaction() {
    for checkpoint in [
        json!({"type":"context_checkpoint","through":999,"active_from":1000,"summary":"untrusted summary"}),
        json!({"type":"context_checkpoint","through":1,"active_from":2,"summary":"untrusted summary","preserved_users":[]}),
        json!({"type":"context_checkpoint","unknown_format":true}),
    ] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("test.jsonl");
        let mut session = Session::create_new(&path).unwrap();
        conversation(&mut session);
        session.append(checkpoint).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(session.history().is_err());
        drop(session);
        let source = Session::open_complete(&path).unwrap();
        assert!(source.history().is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        drop(source);
        let session = Session::open(&path).unwrap();
        let history = session.history().unwrap();
        assert_eq!(history[0].text, "Keep all instructions");
        assert_eq!(history[1].text, "Original answer");
        assert_eq!(history[2].role, "user");
        assert!(history[2].text.contains("Continue the interrupted work"));
        // The recovery line is durable context, never a page.
        assert!(
            session
                .records()
                .iter()
                .any(|record| record["type"] == "continuation")
        );
        assert_eq!(pages::index(session.records()).len(), 1);
        assert!(
            !history
                .iter()
                .any(|message| message.text == "untrusted summary")
        );
        assert_eq!(pages::archived_end(session.records()).unwrap(), 0);
        let after = std::fs::read(&path).unwrap();
        assert!(after.starts_with(&before));
        drop(session);
        let session = Session::open(&path).unwrap();
        assert_eq!(session.history().unwrap(), history);
        assert_eq!(std::fs::read(&path).unwrap(), after);
    }
}

#[test]
fn recovery_does_not_hide_corrupt_messages_metadata_or_incomplete_tool_groups() {
    for invalid in [
        json!({"type":"message","message":{"role":"user","text":123}}),
        json!({"type":"page_favorite","prompt_id":999,"favorite":true}),
        json!({"type":"context_checkpoint_reset","through":999}),
        json!({"type":"message","message":{"role":"assistant","text":"","tool_calls":[{"id":"call","name":"bash","arguments":{"command":"touch file"}}]}}),
    ] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("test.jsonl");
        let mut session = Session::create_new(&path).unwrap();
        conversation(&mut session);
        session.append(invalid).unwrap();
        session
            .append(json!({"type":"context_checkpoint","summary":"invalid"}))
            .unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(session.recover_context_checkpoint().is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn a_valid_checkpoint_is_not_reset_and_new_checkpoints_can_follow_recovery() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("test.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    conversation(&mut session);
    session
        .append(json!({"type":"message","message":Message::user("Next request")}))
        .unwrap();
    session.append(json!({"type":"context_checkpoint","through":1,"active_from":3,"summary":"Valid summary"})).unwrap();
    assert!(!session.recover_context_checkpoint().unwrap());
    assert_eq!(session.history().unwrap()[0].text, "Valid summary");
    session.append(json!({"type":"context_checkpoint","through":900,"active_from":999,"summary":"invalid"})).unwrap();
    assert!(session.recover_context_checkpoint().unwrap());
    let history = session.history().unwrap();
    let mut retained = vec![Message::assistant_text("New summary")];
    retained.extend(
        history
            .iter()
            .filter(|message| message.role == "user")
            .cloned(),
    );
    let checkpoint = spore_agent::checkpoint_transition(session.records(), &history, &retained)
        .unwrap()
        .unwrap();
    session.append(json!({"type":"context_checkpoint","through":checkpoint.through,
        "active_from":checkpoint.active_from,"summary":checkpoint.summary,"preserved_users":checkpoint.preserved_users})).unwrap();
    assert_eq!(session.history().unwrap(), retained);
}

#[test]
fn recovery_keeps_steering_and_completed_tool_results_once() {
    let root = tempfile::tempdir().unwrap();
    let mut session = Session::create_new(&root.path().join("test.jsonl")).unwrap();
    session
        .append(json!({"type":"message","message":Message::user("Original task")}))
        .unwrap();
    session
        .append(json!({"type":"steering","prompt_id":1,"id":"constraint","text":"Keep this constraint"}))
        .unwrap();
    session
        .append(
            json!({"type":"message","message":{"role":"assistant","text":"",
        "tool_calls":[{"id":"done","name":"bash","arguments":{"command":"touch file"}}]}}),
        )
        .unwrap();
    session
        .append(
            json!({"type":"message","message":Message::tool("done", "Already completed", false)}),
        )
        .unwrap();
    session
        .append(json!({"type":"context_checkpoint","summary":"invalid"}))
        .unwrap();
    assert!(session.recover_context_checkpoint().unwrap());
    assert!(!session.recover_context_checkpoint().unwrap());
    let history = session.history().unwrap();
    assert_eq!(history.len(), 4);
    assert_eq!(history[0].text.matches("Keep this constraint").count(), 1);
    assert_eq!(history[1].tool_calls[0].id, "done");
    assert_eq!(history[2].text, "Already completed");
    assert_eq!(history[2].tool_call_id.as_deref(), Some("done"));
    assert!(spore_agent::complete_context_groups(&history));
}

#[tokio::test]
async fn first_request_after_recovery_keeps_full_context_even_with_manual_compaction() {
    let manager = ContextManager::new(Arc::new(ScriptedProvider::new(vec![])));
    manager.compact_next();
    manager.use_full_context_once();
    let request = Request {
        system: "Protected system".into(),
        messages: vec![
            Message::user("Old instructions"),
            Message::assistant_text("Old answer"),
            Message::user("Continue"),
        ]
        .into(),
        tools: vec![],
        max_output_tokens: 100,
    };
    let (result, usage) = manager
        .prepare(request.clone(), CancellationToken::new())
        .await;
    let restored = result.unwrap();
    assert_eq!(restored.messages, request.messages);
    assert_eq!(restored.system, request.system);
    assert!(usage.is_empty());
}
