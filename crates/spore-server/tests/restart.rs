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
    let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    write
        .write_all(format!("{request}\n").as_bytes())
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
async fn every_registered_provider_accepts_a_backend_change_and_schedules_the_same_session() {
    for name in spore_protocol::providers::names() {
        let root = tempfile::tempdir().unwrap();
        let kind = serde_json::from_value(json!(name)).unwrap();
        let config = Config {
            workspace: root.path().join("work"),
            state_dir: root.path().join("state"),
            backend: "none".into(),
            provider: Some(kind),
            model: Some("selected-model".into()),
            endpoint: (kind == spore_models::http::Kind::OpenAiCompatible)
                .then(|| "http://127.0.0.1:1/v1/chat/completions".into()),
            ..Default::default()
        };
        std::fs::create_dir_all(&config.workspace).unwrap();
        spore_harness::state::ensure_private_dir(&config.state_dir).unwrap();
        let path = spore_harness::state::config_path(&config.state_dir);
        config.save_yaml(&path).unwrap();
        let app = Application::open(config, std::env::current_exe().unwrap(), None)
            .await
            .unwrap();
        let session = app.snapshot()["session"].as_str().unwrap().to_owned();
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
        response(
            &mut write,
            &mut lines,
            "init",
            "initialize",
            json!({"version":1}),
        )
        .await;
        let settings = response(
            &mut write,
            &mut lines,
            "before",
            "get_settings",
            Value::Null,
        )
        .await;
        let applied = response(
            &mut write,
            &mut lines,
            "apply",
            "apply_settings",
            json!({"revision":settings["result"]["revision"],"changes":{"agent_backend":"spore-slim"}}),
        )
        .await;
        assert!(applied.get("error").is_none(), "{name}: {applied}");
        assert_eq!(
            applied["result"]["revision"].as_u64().unwrap(),
            settings["result"]["revision"].as_u64().unwrap() + 1
        );
        let announced = loop {
            let frame = next(&mut lines).await;
            if frame["params"]["event"] == "restarting" {
                break frame;
            }
        };
        assert_eq!(
            announced["params"]["data"]["keys"],
            json!(["agent_backend"])
        );
        assert_eq!(
            server.await.unwrap().unwrap().as_deref(),
            Some(session.as_str())
        );
        let saved = Config::load(&path).unwrap();
        assert_eq!(saved.provider, Some(kind), "{name}");
        assert_eq!(saved.model.as_deref(), Some("selected-model"), "{name}");
        assert_eq!(saved.agent_backend.preset, spore_agent::native::Source::Pi);
    }
}

#[tokio::test]
async fn applying_launch_settings_announces_a_restart_and_returns_the_session() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        workspace: root.path().join("work"),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    std::fs::create_dir_all(&config.workspace).unwrap();
    let app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let session = app.snapshot()["session"].as_str().unwrap().to_owned();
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
    response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    let settings = response(
        &mut write,
        &mut lines,
        "settings",
        "get_settings",
        json!(null),
    )
    .await;
    let revision = settings["result"]["revision"].as_u64().unwrap();

    let applied = response(
        &mut write,
        &mut lines,
        "apply",
        "apply_settings",
        json!({"revision": revision, "changes": {"tools": ["read"]}}),
    )
    .await;
    assert!(applied.get("error").is_none(), "{applied}");
    let announced = loop {
        let value = next(&mut lines).await;
        if value["params"]["event"] == "restarting" {
            break value;
        }
    };
    assert_eq!(
        announced["params"]["data"]["keys"],
        json!(["tools"]),
        "{announced}"
    );

    // The client keeps its streams; the same session comes back to a fresh process.
    assert_eq!(server.await.unwrap().unwrap(), Some(session));
}

#[tokio::test]
async fn settings_the_running_session_reads_keep_the_same_process() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        workspace: root.path().join("work"),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    std::fs::create_dir_all(&config.workspace).unwrap();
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
    response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    let settings = response(
        &mut write,
        &mut lines,
        "settings",
        "get_settings",
        json!(null),
    )
    .await;
    let revision = settings["result"]["revision"].as_u64().unwrap();

    let applied = response(
        &mut write,
        &mut lines,
        "apply",
        "apply_settings",
        json!({"revision": revision, "changes": {"mode": "ask"}}),
    )
    .await;
    assert!(applied.get("error").is_none(), "{applied}");
    let state = response(&mut write, &mut lines, "state", "state", json!(null)).await;
    assert_eq!(state["result"]["mode"], "ask", "{state}");

    write.shutdown().await.unwrap();
    assert_eq!(server.await.unwrap().unwrap(), None);
}

#[tokio::test]
async fn permission_edits_wait_for_jobs_then_restart_without_another_request() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        workspace: root.path().join("work"),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    std::fs::create_dir_all(&config.workspace).unwrap();
    let app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let session = app.snapshot()["session"].as_str().unwrap().to_owned();
    let jobs = app.job_handle().unwrap();
    jobs.start(&session, "hold", "sleep 30", 60_000)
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
    response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    let saved = response(
        &mut write,
        &mut lines,
        "edit",
        "permission_edit",
        json!({
            "list":"deny_write", "action":"add", "value":"/a-new-denied-path"
        }),
    )
    .await;
    assert!(saved.get("error").is_none(), "{saved}");
    assert_eq!(saved["result"]["permissions"]["restart_pending"], true);
    assert!(
        !server.is_finished(),
        "a running job must prevent replacement"
    );
    let state = response(&mut write, &mut lines, "state", "state", json!(null)).await;
    assert!(
        state.get("error").is_none(),
        "the server must remain available: {state}"
    );
    jobs.cancel(&session, "hold").await.unwrap();
    jobs.wait(&session, "hold", 5_000, CancellationToken::new())
        .await
        .unwrap();
    let announced = loop {
        let value = next(&mut lines).await;
        if value["params"]["event"] == "restarting" {
            break value;
        }
    };
    assert_eq!(
        announced["params"]["data"]["keys"],
        json!(["permissions.deny_write"])
    );
    assert_eq!(server.await.unwrap().unwrap(), Some(session));
}

#[tokio::test]
async fn rejected_and_unchanged_permission_edits_do_not_restart() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        workspace: root.path().join("work"),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    std::fs::create_dir_all(&config.workspace).unwrap();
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
    response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    let rejected = response(
        &mut write,
        &mut lines,
        "bad",
        "permission_edit",
        json!({
            "list":"deny_write", "action":"add", "value":""
        }),
    )
    .await;
    assert!(rejected.get("error").is_some(), "{rejected}");
    let lists = response(
        &mut write,
        &mut lines,
        "lists",
        "permission_list",
        json!(null),
    )
    .await;
    let row = lists["result"]["permissions"]["deny_write"][0]
        .as_str()
        .unwrap();
    let unchanged = response(
        &mut write,
        &mut lines,
        "same",
        "permission_edit",
        json!({
            "list":"deny_write", "action":"update", "index":0, "value":row
        }),
    )
    .await;
    assert!(unchanged.get("error").is_none(), "{unchanged}");
    assert_eq!(unchanged["result"]["permissions"]["restart_pending"], false);
    let state = response(&mut write, &mut lines, "state", "state", json!(null)).await;
    assert!(state.get("error").is_none(), "{state}");
    write.shutdown().await.unwrap();
    assert_eq!(server.await.unwrap().unwrap(), None);
}
