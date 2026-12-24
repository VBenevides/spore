use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn changing_agent_forwarding_in_either_direction_restarts_the_same_session() {
    for enabled in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let config = Config {
            workspace: root.path().join("work"),
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            web_network: false,
            sandbox_ssh_agent: !enabled,
            ..Default::default()
        };
        std::fs::create_dir_all(&config.workspace).unwrap();
        let app = Application::open(config, std::env::current_exe().unwrap(), None)
            .await
            .unwrap();
        let session = app.snapshot()["session"].as_str().unwrap().to_owned();
        let (client, server) = tokio::io::duplex(65536);
        let (read, write) = tokio::io::split(server);
        let server = tokio::spawn(spore_server::serve_with_extensions(
            app,
            read,
            write,
            CancellationToken::new(),
        ));
        let (read, mut write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        let mut revision = 0;
        for (id, method, params) in [
            ("init", "initialize", json!({"version":1})),
            ("settings", "get_settings", Value::Null),
            ("apply", "apply_settings", Value::Null),
        ] {
            let params = if id == "apply" {
                json!({"revision":revision, "changes":{"sandbox_ssh_agent":enabled}})
            } else {
                params
            };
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
            let value = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let value: Value =
                        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                    if value["id"] == id {
                        break value;
                    }
                }
            })
            .await
            .unwrap();
            assert!(value.get("error").is_none(), "{value}");
            if id == "settings" {
                revision = value["result"]["revision"].as_u64().unwrap();
            }
        }
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let value: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                if value["params"]["event"] == "restarting" {
                    assert_eq!(
                        value["params"]["data"]["keys"],
                        json!(["sandbox_ssh_agent"])
                    );
                    break;
                }
            }
        })
        .await
        .unwrap();
        let restart = server.await.unwrap().unwrap().unwrap();
        assert_eq!(restart.session, session);
        assert_eq!(restart.ssh_agent, Some(enabled));
        let saved = Config::load(&spore_harness::state::config_path(
            &root.path().join("state"),
        ))
        .unwrap();
        assert_eq!(saved.sandbox_ssh_agent, enabled);
    }
}
