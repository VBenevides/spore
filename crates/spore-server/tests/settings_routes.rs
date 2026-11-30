//! A saved default resolves an unselected route before the State event.
use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config, default_models::DefaultModels};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn a_saved_primary_publishes_the_resolved_provider_and_model() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        workspace: root.path().join("work"),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        provider: None,
        model: None,
        default_models: Some(DefaultModels::default()),
        ..Default::default()
    };
    std::fs::create_dir_all(&config.workspace).unwrap();
    let app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert!(app.config.provider.is_none());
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
    for request in [
        json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{"version":1}}),
        json!({"jsonrpc":"2.0","id":"settings","method":"get_settings"}),
    ] {
        write
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        loop {
            let line = lines.next_line().await.unwrap().unwrap();
            let value: Value = serde_json::from_str(&line).unwrap();
            if value["id"] == request["id"] {
                assert!(value["error"].is_null(), "{value}");
                if request["id"] == "settings" {
                    let update = json!({"jsonrpc":"2.0","id":"apply","method":"apply_settings","params":{
                        "revision":value["result"]["revision"],
                        "changes":{"default_models.primary":{"provider":"openai","model":"gpt-4.1"}}
                    }});
                    write
                        .write_all(format!("{update}\n").as_bytes())
                        .await
                        .unwrap();
                }
                break;
            }
        }
    }
    let mut resolved = false;
    loop {
        let line = tokio::time::timeout(std::time::Duration::from_secs(10), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        if value["params"]["event"] == "state" {
            assert_eq!(value["params"]["data"]["snapshot"]["provider"], "openai");
            assert_eq!(value["params"]["data"]["snapshot"]["model"], "gpt-4.1");
            resolved = true;
        }
        if value["id"] == "apply" {
            assert!(value["error"].is_null(), "{value}");
            assert!(resolved, "the State event must precede the save reply");
            break;
        }
    }
    server.await.unwrap().unwrap();
}
