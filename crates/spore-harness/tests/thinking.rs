use serde_json::json;
use spore_harness::{application::Application, config::Config};
use spore_models::http::Kind;

#[tokio::test]
async fn runtime_thinking_validates_before_mutation_and_preserves_session() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let mut app = Application::open(
        Config {
            workspace,
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            provider: Some(Kind::Codex),
            model: Some("gpt-6.1-sol".into()),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    let before = app.snapshot();
    assert!(
        before["reasoning_efforts"]
            .as_array()
            .unwrap()
            .contains(&json!("high"))
    );
    app.set_thinking(Some("high".into())).unwrap();
    assert_eq!(app.snapshot()["reasoning_effort"], "high");
    assert_eq!(app.snapshot()["session"], before["session"]);
    assert_eq!(app.snapshot()["model"], before["model"]);
    assert!(app.set_thinking(Some("invalid".into())).is_err());
    assert_eq!(app.snapshot()["reasoning_effort"], "high");
    app.set_thinking(None).unwrap();
    assert_eq!(app.snapshot()["reasoning_effort"], json!(null));
    app.select_model("openai", "gpt-4.1").unwrap();
    assert_eq!(app.snapshot()["reasoning_efforts"], json!([]));
    assert!(app.set_thinking(Some("high".into())).is_err());
    assert_eq!(app.snapshot()["reasoning_effort"], json!(null));
    app.shutdown().await.unwrap();
}
