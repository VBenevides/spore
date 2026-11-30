use serde_json::json;
use spore_harness::{application::Application, config::Config};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn snapshot_aggregates_all_usage_fields_and_measured_context() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        json!([
            {"reply": {
                "text": "one",
                "tool_calls": [],
                "usage": {
                    "input_tokens": 10,
                    "output_tokens": 2,
                    "cache_read_tokens": 3,
                    "cache_write_tokens": 4
                },
                "stop_reason": "end_turn"
            }},
            {"reply": {
                "text": "two",
                "tool_calls": [],
                "usage": {
                    "input_tokens": 7,
                    "output_tokens": 1,
                    "cache_read_tokens": 2,
                    "cache_write_tokens": 1
                },
                "stop_reason": "end_turn"
            }}
        ])
        .to_string(),
    )
    .unwrap();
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
    for prompt in ["First", "Second"] {
        let (tx, mut rx) = mpsc::channel(64);
        app.prompt(prompt, tx, CancellationToken::new())
            .await
            .unwrap();
        while rx.try_recv().is_ok() {}
    }
    let snapshot = app.snapshot();
    let usage = &snapshot["usage"];
    assert_eq!(usage["input_tokens"], 17);
    assert_eq!(usage["output_tokens"], 3);
    assert_eq!(usage["cache_read_tokens"], 5);
    assert_eq!(usage["cache_write_tokens"], 5);
    assert_eq!(usage["prompt_tokens"], 27);
    assert_eq!(snapshot["context_used"], 10);
    assert_eq!(snapshot["context_limit"], 32_000);
    let percent = snapshot["context_percent"].as_f64().unwrap();
    assert!((percent - 10.0 * 100.0 / 32_000.0).abs() < f64::EPSILON);
    assert!(snapshot.get("cost_usd").is_none());
    assert!(snapshot["quota"].is_null());
    app.shutdown().await.unwrap();
}
