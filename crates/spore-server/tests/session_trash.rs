use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;

async fn request(
    write: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: &mut Lines,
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
        let line = tokio::time::timeout(std::time::Duration::from_secs(10), lines.next_line())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {method} ({id})"))
            .unwrap()
            .unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        if value["id"] == id || (id == "invalid" && value.get("error").is_some()) {
            return value;
        }
    }
}

#[tokio::test]
async fn delete_list_restore_roundtrip_and_stale_delete_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        serde_json::to_vec(&vec![spore_models::scripted::Step {
            reply: spore_models::Reply {
                text: "saved answer".into(),
                ..Default::default()
            },
            ..Default::default()
        }])
        .unwrap(),
    )
    .unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        ..Default::default()
    };
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let original = app.session_id().to_owned();
    let (tx, mut rx) = tokio::sync::mpsc::channel(128);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    app.prompt("saved conversation", tx, CancellationToken::new())
        .await
        .unwrap();
    drain.await.unwrap();
    let (client, server) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(server);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(spore_server::serve(app, read, write, cancel.clone()));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let init = request(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert!(init.get("error").is_none(), "{init}");
    let stale = request(
        &mut write,
        &mut lines,
        "stale",
        "delete_session",
        json!({"session":"wrong"}),
    )
    .await;
    assert!(
        stale["error"]["message"]
            .as_str()
            .unwrap()
            .contains("stale")
    );
    let deleted = request(
        &mut write,
        &mut lines,
        "delete",
        "delete_session",
        json!({"session":original}),
    )
    .await;
    assert!(deleted.get("error").is_none(), "{deleted}");
    let fresh = deleted["result"]["session"].as_str().unwrap().to_owned();
    assert_ne!(fresh, original);
    let resume = request(
        &mut write,
        &mut lines,
        "hidden",
        "list_sessions",
        Value::Null,
    )
    .await;
    assert!(
        !resume["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == original)
    );
    let blocked = request(
        &mut write,
        &mut lines,
        "blocked",
        "resume",
        json!({"session":original}),
    )
    .await;
    assert!(
        blocked["error"]["message"]
            .as_str()
            .unwrap()
            .contains("trash")
    );
    let trash = request(
        &mut write,
        &mut lines,
        "trash",
        "list_session_trash",
        Value::Null,
    )
    .await;
    assert_eq!(trash["result"]["sessions"][0]["id"], original);
    let invalid = request(
        &mut write,
        &mut lines,
        "invalid",
        "restore_session",
        json!({"session":"../escape"}),
    )
    .await;
    assert!(invalid.get("error").is_some());
    let restored = request(
        &mut write,
        &mut lines,
        "restore",
        "restore_session",
        json!({"session":original}),
    )
    .await;
    assert_eq!(restored["result"]["restored"], original);
    let state = request(&mut write, &mut lines, "state", "state", Value::Null).await;
    assert_eq!(state["result"]["session"], fresh);
    let resume = request(
        &mut write,
        &mut lines,
        "visible",
        "list_sessions",
        Value::Null,
    )
    .await;
    assert!(
        resume["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == original)
    );
    cancel.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn deleting_an_idle_target_keeps_the_active_session_and_refuses_unsafe_targets() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        serde_json::to_vec(&vec![spore_models::scripted::Step {
            reply: spore_models::Reply {
                text: "saved answer".into(),
                ..Default::default()
            },
            ..Default::default()
        }])
        .unwrap(),
    )
    .unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        ..Default::default()
    };
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let saved = app.session_id().to_owned();
    let (tx, mut rx) = tokio::sync::mpsc::channel(128);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    app.prompt("keep this conversation", tx, CancellationToken::new())
        .await
        .unwrap();
    drain.await.unwrap();
    let (client, server) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(server);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(spore_server::serve(app, read, write, cancel.clone()));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let init = request(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert!(init.get("error").is_none(), "{init}");
    let fresh = request(&mut write, &mut lines, "new", "new_session", Value::Null).await;
    let active = fresh["result"]["session"].as_str().unwrap().to_owned();
    assert_ne!(active, saved);
    let unsafe_target = request(
        &mut write,
        &mut lines,
        "invalid",
        "delete_session",
        json!({"session":active,"target":"../escape"}),
    )
    .await;
    assert!(unsafe_target.get("error").is_some(), "{unsafe_target}");
    let missing_target = request(
        &mut write,
        &mut lines,
        "missing",
        "delete_session",
        json!({"session":active,"target":"absent"}),
    )
    .await;
    assert!(missing_target.get("error").is_some(), "{missing_target}");
    let stale = request(
        &mut write,
        &mut lines,
        "stale",
        "delete_session",
        json!({"session":"wrong","target":saved}),
    )
    .await;
    assert!(stale.get("error").is_some(), "{stale}");
    let trashed = request(
        &mut write,
        &mut lines,
        "trash-idle",
        "delete_session",
        json!({"session":active,"target":saved}),
    )
    .await;
    assert!(trashed.get("error").is_none(), "{trashed}");
    assert_eq!(trashed["result"]["trashed"], saved);
    assert_eq!(trashed["result"]["session"], active);
    let state = request(&mut write, &mut lines, "state", "state", Value::Null).await;
    assert_eq!(state["result"]["session"], active);
    let resume = request(&mut write, &mut lines, "list", "list_sessions", Value::Null).await;
    assert!(
        !resume["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == saved)
    );
    let trash = request(
        &mut write,
        &mut lines,
        "trash",
        "list_session_trash",
        Value::Null,
    )
    .await;
    assert_eq!(trash["result"]["sessions"][0]["id"], saved);
    cancel.cancel();
    task.await.unwrap().unwrap();
}
