use spore_agent::ContextPass;
use spore_harness::context::ContextManager;
use spore_models::{scripted::*, *};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn summary_usage_is_reported_once() {
    let manager = ContextManager::new(Arc::new(ScriptedProvider::new(vec![Step {
        reply: Reply {
            text: "summary".into(),
            usage: Usage {
                input_tokens: 12,
                output_tokens: 3,
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    }])));
    manager.compact_next();
    let request = Request {
        system: "test".into(),
        messages: vec![Message::user("old"), Message::user("hello")].into(),
        tools: vec![],
        max_output_tokens: 10,
    };
    let (result, usage) = manager
        .prepare(request.clone(), CancellationToken::new())
        .await;
    result.unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].input_tokens, 12);
    let (next, next_usage) = manager.prepare(request, CancellationToken::new()).await;
    next.unwrap();
    assert!(next_usage.is_empty());
}
