use spore_agent::AgentEvent;
use spore_harness::{application::Application, config::Config};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn uncertain_history_still_reports_a_terminal_outcome() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let script = root.path().join("script.json");
    std::fs::write(&script, serde_json::json!([{"reply": {
        "text": "", "tool_calls": [{"id":"call", "name":"unknown", "arguments":{}}],
        "usage":{"input_tokens":0,"output_tokens":0,"cache_read_tokens":0,"cache_write_tokens":0},
        "stop_reason":"tool_calls"
    }}]).to_string()).unwrap();
    let mut app = Application::open(
        Config {
            workspace,
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            script: Some(script),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    let (tx, _rx) = mpsc::channel(64);
    assert!(
        app.prompt("Work", tx, CancellationToken::new())
            .await
            .is_err()
    );
    let (tx, mut rx) = mpsc::channel(64);
    assert!(
        app.prompt("Continue", tx, CancellationToken::new())
            .await
            .is_err()
    );
    let mut starts = 0;
    let mut terminals = 0;
    while let Some(event) = rx.recv().await {
        match event {
            AgentEvent::Started => starts += 1,
            AgentEvent::Finished { status, .. } => {
                assert_eq!(status, "failed");
                terminals += 1;
            }
            _ => {}
        }
    }
    assert_eq!(starts, 1);
    assert_eq!(terminals, 1);
    app.shutdown().await.unwrap();
}
