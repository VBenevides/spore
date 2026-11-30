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
async fn mode_switches_live_and_delegate_reports_backend_requirement() {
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
    let init = response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert_eq!(init["result"]["state"]["mode"], "act");

    let ask = response(
        &mut write,
        &mut lines,
        "ask",
        "set_mode",
        json!({"mode":"ask"}),
    )
    .await;
    assert_eq!(ask["result"]["mode"], "ask");
    let state = response(&mut write, &mut lines, "state", "state", json!(null)).await;
    assert_eq!(state["result"]["mode"], "ask");

    let act = response(
        &mut write,
        &mut lines,
        "act",
        "set_mode",
        json!({"mode":"act"}),
    )
    .await;
    assert_eq!(act["result"]["mode"], "act");

    let delegate = response(
        &mut write,
        &mut lines,
        "delegate",
        "set_delegation",
        json!({"enabled":true}),
    )
    .await;
    assert!(
        delegate["error"]["message"]
            .as_str()
            .unwrap()
            .contains("isolated execution backend"),
        "{delegate}"
    );

    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}
