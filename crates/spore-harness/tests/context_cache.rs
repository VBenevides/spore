use serde_json::json;
use spore_agent::{ContextPass, SessionStore};
use spore_harness::{context::ContextManager, sessions::Session};
use spore_models::{
    Message, Reply, Request,
    scripted::{ScriptedProvider, Step},
};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn one_durable_summary_stays_stable_through_followups_and_resume() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("cache-session.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    let mut previous = Message::user("previous answer");
    previous.role = "assistant".into();
    let original = vec![
        Message::user("older prompt"),
        previous,
        Message::user("current prompt"),
    ];
    for message in &original {
        session
            .append(json!({"type":"message", "message":message}))
            .unwrap();
    }
    let provider = Arc::new(ScriptedProvider::new(vec![Step {
        reply: Reply {
            text: "One stable summary of older work.".into(),
            ..Default::default()
        },
        ..Default::default()
    }]));
    let manager = ContextManager::new(provider.clone());
    manager.compact_next();
    let mut request = Request {
        system: "stable system".into(),
        messages: original.clone().into(),
        tools: vec![],
        max_output_tokens: 64,
    };
    request = manager
        .apply(request, CancellationToken::new())
        .await
        .unwrap();
    let summary = request.messages[0].text.clone();
    let checkpoint =
        spore_agent::checkpoint_transition(session.records(), &original, &request.messages)
            .unwrap()
            .unwrap();
    session
        .append(
            json!({"type":"context_checkpoint", "through":checkpoint.through,
        "active_from":checkpoint.active_from,"summary":checkpoint.summary,
        "preserved_users":checkpoint.preserved_users}),
        )
        .unwrap();
    assert_eq!(session.history().unwrap(), request.messages);
    for turn in 0..3 {
        let sent = manager
            .apply(request.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(sent.system, request.system);
        assert_eq!(sent.messages, request.messages);
        assert_eq!(sent.messages[0].text, summary);
        let mut answer = Message::user(format!("answer {turn}"));
        answer.role = "assistant".into();
        for message in [answer, Message::user(format!("followup {turn}"))] {
            session
                .append(json!({"type":"message", "message":message}))
                .unwrap();
            request.messages.push(message);
        }
        assert!(request.messages.starts_with(&sent.messages));
    }
    let durable_before_resume = std::fs::read(&path).unwrap();
    drop(session);
    let resumed = Session::open_complete(&path).unwrap();
    assert_eq!(resumed.history().unwrap(), request.messages);
    let restored = ContextManager::new(provider.clone())
        .apply(
            Request {
                messages: resumed.history().unwrap().into(),
                ..request
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(restored.messages[0].text, summary);
    assert_eq!(provider.requests().len(), 1);
    assert_eq!(
        resumed
            .records()
            .iter()
            .filter(|record| record["type"] == "context_checkpoint")
            .count(),
        1
    );
    assert_eq!(std::fs::read(&path).unwrap(), durable_before_resume);
    for (record, message) in resumed.records().iter().zip(&original) {
        assert_eq!(record["message"], serde_json::to_value(message).unwrap());
    }
}
