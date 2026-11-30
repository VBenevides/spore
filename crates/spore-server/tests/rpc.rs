use serde_json::{Value, json};
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

#[tokio::test]
async fn server_negotiates_rejects_duplicate_ids_and_shuts_down() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let script = root.path().join("script.json");
    std::fs::write(&script, "[]").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_spore-server"))
        .args(["--backend", "none", "--no-delegate", "--workspace"])
        .arg(&work)
        .arg("--state-dir")
        .arg(root.path().join("state"))
        .arg("--script")
        .arg(&script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    for request in [
        json!({"jsonrpc":"2.0","id":"1","method":"initialize","params":{"version":1}}),
        json!({"jsonrpc":"2.0","id":"1","method":"state"}),
        json!({"jsonrpc":"2.0","id":"2","method":"shutdown"}),
    ] {
        input
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let response = loop {
            let line = tokio::time::timeout(std::time::Duration::from_secs(3), output.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let response: Value = serde_json::from_str(&line).unwrap();
            if response["id"] == request["id"] {
                break response;
            }
        };
        if request["method"] == "state" {
            assert!(response.get("error").is_some());
        } else {
            assert!(response.get("result").is_some(), "{response}");
        }
    }
    drop(input);
    assert!(child.wait().await.unwrap().success());
}
