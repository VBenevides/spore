use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

async fn next(
    lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
) -> Value {
    let line = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn response(
    write: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    id: &str,
    method: &str,
    params: Value,
) -> Value {
    write
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    loop {
        let value = next(lines).await;
        if value["id"] == id {
            return value;
        }
    }
}

#[tokio::test]
async fn selected_model_stays_in_its_session_and_fallback_stays_in_settings() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let state_dir = root.path().join("state");
    let config = Config {
        workspace,
        state_dir: state_dir.clone(),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    assert!(config.provider.is_none());
    assert!(config.model.is_none());

    let app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let (client, server) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(server);
    let server = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();

    let init = response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    let session = init["result"]["state"]["session"].as_str().unwrap();
    assert_eq!(init["result"]["state"]["provider"], Value::Null, "{init}");
    assert_eq!(init["result"]["state"]["model"], Value::Null, "{init}");
    assert_eq!(init["result"]["state"]["route_role"], "none", "{init}");

    let selected = response(
        &mut write,
        &mut lines,
        "select",
        "select_model",
        json!({"provider":"openai","model":"gpt-4.1"}),
    )
    .await;
    assert!(selected.get("error").is_none(), "{selected}");
    assert_eq!(selected["result"]["provider"], "openai", "{selected}");
    assert_eq!(selected["result"]["model"], "gpt-4.1", "{selected}");

    let fallback = response(
        &mut write,
        &mut lines,
        "fallback",
        "set_fallback",
        json!({"route":"claude/claude-sonnet-4-6"}),
    )
    .await;
    assert!(fallback.get("error").is_none(), "{fallback}");
    assert_eq!(
        fallback["result"]["fallback"], "claude/claude-sonnet-4-6",
        "{fallback}"
    );

    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();

    let config_path = state_dir.join("config.yml");
    let yaml = std::fs::read_to_string(&config_path).unwrap();
    assert!(yaml.contains("fallback:"), "{yaml}");
    assert!(yaml.contains("claude-sonnet-4-6"), "{yaml}");

    let persisted = Config::load(&config_path).unwrap();
    assert!(persisted.provider.is_none());
    assert!(persisted.model.is_none());
    assert!(persisted.pinned_model.is_none());
    assert_eq!(
        persisted
            .fallback
            .as_ref()
            .map(spore_harness::roles::RoleRoute::label),
        Some("claude/claude-sonnet-4-6".into())
    );

    let mut reopened =
        Application::open(persisted, std::env::current_exe().unwrap(), Some(session))
            .await
            .unwrap();
    let snapshot = reopened.snapshot();
    assert_eq!(snapshot["provider"], "openai");
    assert_eq!(snapshot["model"], "gpt-4.1");
    assert_eq!(snapshot["fallback"], "claude/claude-sonnet-4-6");
    assert_eq!(snapshot["route_role"], "custom");
    reopened.shutdown().await.unwrap();
}

async fn response_with_events(
    write: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    id: &str,
    method: &str,
    params: Value,
) -> (Value, Vec<Value>) {
    write
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut events = Vec::new();
    loop {
        let value = next(lines).await;
        if value["id"] == id {
            return (value, events);
        }
        events.push(value);
    }
}

#[tokio::test]
async fn selecting_a_model_publishes_the_new_route_to_the_client() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    let app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let (client, server) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(server);
    let server = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();

    let init = response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert_eq!(init["result"]["state"]["route_role"], "none", "{init}");
    assert_eq!(init["result"]["state"]["model"], Value::Null, "{init}");

    let (selected, events) = response_with_events(
        &mut write,
        &mut lines,
        "select",
        "select_model",
        json!({"provider":"openai","model":"gpt-4.1"}),
    )
    .await;
    assert!(selected.get("error").is_none(), "{selected}");
    // Without this event the footer keeps the provider and model from startup.
    let state = events
        .iter()
        .find(|event| event["params"]["event"] == "state")
        .unwrap_or_else(|| panic!("no state event in {events:?}"));
    assert_eq!(state["params"]["data"]["snapshot"]["model"], "gpt-4.1");
    assert_ne!(state["params"]["data"]["snapshot"]["provider"], Value::Null);
    assert_ne!(state["params"]["data"]["snapshot"]["route_role"], "none");

    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}
