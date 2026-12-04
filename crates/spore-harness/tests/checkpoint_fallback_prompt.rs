// Keep the application/backend test in its own process: backend startup can
// briefly inherit descriptors that journal-only tests need to reopen.
use serde_json::json;
use spore_agent::AgentEvent;
use spore_harness::{application::Application, config::Config};
use spore_models::Message;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn prompt_continues_after_an_invalid_live_checkpoint() {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("script.json");
    std::fs::write(&script, json!([{"reply":{
        "text":"continued", "tool_calls":[], "usage":{"input_tokens":1,"output_tokens":1,"cache_read_tokens":0,"cache_write_tokens":0},
        "stop_reason":"stop"
    }}]).to_string()).unwrap();
    let mut app = Application::open(
        Config {
            workspace: root.path().into(),
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            script: Some(script),
            compact_after_tokens: 4096,
            compact_parallel_prepare: false,
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    let handle = app.journal_handle();
    handle
        .append(json!({"type":"message","message":Message::user("Original task")}))
        .unwrap();
    handle.append(json!({"type":"message","message":Message::assistant_text("Original context ".repeat(2000))})).unwrap();
    handle
        .append(json!({"type":"context_checkpoint","summary":"invalid"}))
        .unwrap();
    let (events, mut received) = tokio::sync::mpsc::channel(256);
    assert_eq!(
        app.prompt("Please continue", events, CancellationToken::new())
            .await
            .unwrap(),
        "continued"
    );
    let mut notice = false;
    while let Ok(event) = received.try_recv() {
        if let AgentEvent::Notice { message } = event {
            notice |= message.contains("Invalid context checkpoint ignored");
        }
    }
    assert!(notice);
    app.shutdown().await.unwrap();
}
