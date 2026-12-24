use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn extensions_round_trip_without_network_or_tool_permission_changes() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        web_network: false,
        ..Config::default()
    };
    let app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let (client, server) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(server);
    // The production entry point must remain responsive with startup provisioning blocked.
    let task = tokio::spawn(spore_server::serve_with_extensions(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let mut revision = 0;
    let mut tools = Value::Null;
    for (id, method, mut params) in [
        ("init", "initialize", json!({"version":1})),
        ("settings", "get_settings", Value::Null),
        (
            "disable",
            "apply_settings",
            json!({"revision":0,"changes":{"extensions.typst":false,"extensions.ouro":false}}),
        ),
        ("install", "install_extension", json!({"name":"typst"})),
        ("state", "state", Value::Null),
    ] {
        if id == "disable" {
            params["revision"] = json!(revision);
        }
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
        if id == "install" {
            assert!(
                value["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("web network access is off"),
                "{value}"
            );
            continue;
        }
        assert!(value.get("error").is_none(), "{value}");
        if id == "init" {
            tools = value["result"]["state"]["tools"].clone();
        }
        if id == "settings" || id == "disable" {
            revision = value["result"]["revision"].as_u64().unwrap();
            for name in ["typst", "ouro"] {
                let row = value["result"]["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["key"] == format!("extensions.{name}"))
                    .unwrap();
                assert_eq!(row["value"], json!(id == "settings"));
                assert_eq!(row["default"], json!(true));
            }
        }
        if id == "state" {
            assert_eq!(value["result"]["tools"], tools);
        }
    }
    write.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
    let saved = Config::load(&spore_harness::state::config_path(
        &root.path().join("state"),
    ))
    .unwrap();
    assert!(!saved.extensions.typst);
    assert!(!saved.extensions.ouro);
}
