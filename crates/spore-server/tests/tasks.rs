use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn task_rpc_uses_revision_guards_and_durable_events_without_grant_fields() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let script = root.path().join("script.json");
    std::fs::write(&script, "[]").unwrap();
    let mut config = Config {
        workspace: work,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        ..Default::default()
    };
    config.tools.push("todo".into());
    let app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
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
    for (id, method, params, expected) in [
        ("init", "initialize", json!({"version":1}), false),
        (
            "new",
            "update_tasks",
            json!({"session":session,"revision":0,"change":{"op":"init","phases":[{"name":"Build","tasks":["Inspect source","Run tests"]}]}}),
            false,
        ),
        (
            "stale",
            "update_tasks",
            json!({"session":session,"revision":0,"change":{"op":"start","task":"Run tests"}}),
            true,
        ),
        ("read", "read_tasks", json!({"session":session}), false),
        ("other", "read_tasks", json!({"session":"other"}), true),
    ] {
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        write
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        loop {
            let response = next(&mut lines).await;
            if response["params"]["event"] == "tasks_state"
                && response["params"]["data"]["board"]["revision"] == 1
            {
                let record: Value = serde_json::from_slice(
                    &std::fs::read(
                        config
                            .state_dir
                            .join("tasks")
                            .join(&session)
                            .join("board.json"),
                    )
                    .unwrap(),
                )
                .unwrap();
                assert_eq!(record["board"]["revision"], 1);
            }
            if response["id"] == id {
                assert_eq!(response.get("error").is_some(), expected, "{id}");
                if id == "read" {
                    assert_eq!(response["result"]["revision"], 1);
                    assert_eq!(
                        response["result"]["phases"][0]["tasks"][0]["status"],
                        "active"
                    );
                }
                break;
            }
        }
    }
    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
    let mut resumed = Application::open(config, std::env::current_exe().unwrap(), Some(&session))
        .await
        .unwrap();
    assert_eq!(resumed.tasks().unwrap().read(&session).unwrap().revision, 1);
    assert!(
        !resumed
            .display_records()
            .iter()
            .any(|record| record.to_string().contains("Inspect source"))
    );
    resumed.shutdown().await.unwrap();
}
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
