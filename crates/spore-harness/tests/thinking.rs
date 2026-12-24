use serde_json::json;
use spore_harness::{application::Application, config::Config};
use spore_models::http::Kind;

#[tokio::test(flavor = "multi_thread")]
async fn compatible_thinking_uses_discovered_levels_and_preserves_selection() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0; 4096];
        let n = socket.read(&mut buf).await.unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).starts_with("GET /v1/models "));
        let body = r#"{"data":[{"id":"local","supported_reasoning_efforts":["none","low","medium","high","xhigh"]}]}"#;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let mut app = Application::open(
        Config {
            workspace,
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            provider: Some(Kind::OpenAiCompatible),
            endpoint: Some(endpoint),
            model: Some("local".into()),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    // A snapshot does not wait for the list. The levels appear when it arrives.
    let expected = json!(["none", "low", "medium", "high", "xhigh"]);
    for _ in 0..200 {
        if app.snapshot()["reasoning_efforts"] == expected {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(app.snapshot()["reasoning_efforts"], expected);
    app.set_thinking(Some("xhigh".into())).unwrap();
    assert_eq!(app.snapshot()["reasoning_effort"], "xhigh");
    assert!(app.set_thinking(Some("max".into())).is_err());
    assert_eq!(app.snapshot()["reasoning_effort"], "xhigh");
    app.config.resolve_reasoning();
    assert_eq!(app.config.reasoning_effort.unwrap().as_str(), "xhigh");
    app.config.validate().unwrap();
    let default = spore_harness::default_models::DefaultModel {
        provider: Kind::OpenAiCompatible,
        model: "local".into(),
        thinking: Some(spore_models::ReasoningEffort::XHigh),
    };
    default.validate(&app.config).unwrap();
    app.shutdown().await.unwrap();
    server.await.unwrap();
}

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
