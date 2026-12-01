use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn user_can_save_approval_policy_without_unlocking_read_only_tools() {
    let home = tempfile::tempdir().unwrap();
    let mut config = Config {
        workspace: home.path().into(),
        state_dir: home.path().join(".spore"),
        ..Default::default()
    };
    config.force_read_only_host("sandbox cannot mount credentials under home");
    let app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let (client, server) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(server);
    let task = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    for (id, method, params) in [
        ("init", "initialize", json!({"version": 1})),
        ("policy", "set_approval_policy", json!({"mode": "off"})),
        ("state", "state", Value::Null),
    ] {
        write
            .write_all(
                format!(
                    "{}\n",
                    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let value: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                if value["id"] != id {
                    continue;
                }
                assert!(value.get("error").is_none(), "{value}");
                if id == "policy" {
                    assert_eq!(value["result"]["approval_policy"], "off");
                }
                if id == "state" {
                    let state = &value["result"];
                    assert_eq!(state["approval_policy"], "off");
                    assert_eq!(state["read_only_host"], true);
                    assert_eq!(state["tools"], json!(["read", "inspect"]));
                }
                break;
            }
        })
        .await
        .unwrap();
    }
    assert_eq!(
        spore_harness::approval_policy::load(&home.path().join(".spore")),
        spore_policy::approval_policy::Mode::Off
    );
    write.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
}
