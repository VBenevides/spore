//! Saved settings that need the idle agent are accepted during a turn.
//!
//! The store takes the values at once. The running turn keeps the
//! configuration it started with, and the next interaction applies the save.

use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;
type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;

/// Scripted steps that hold each turn open until the test cancels it.
fn config(root: &std::path::Path) -> Config {
    let script = root.join("script.json");
    let steps = vec![
        spore_models::scripted::Step {
            reply: spore_models::Reply {
                text: "delayed answer".into(),
                ..Default::default()
            },
            delay_ms: 30_000,
            ..Default::default()
        };
        4
    ];
    std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
    Config {
        workspace: root.join("work"),
        state_dir: root.join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        ..Default::default()
    }
}

async fn open(config: &Config) -> Application {
    std::fs::create_dir_all(&config.workspace).unwrap();
    Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap()
}

async fn next(lines: &mut Lines) -> Value {
    let line = tokio::time::timeout(std::time::Duration::from_secs(10), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn response(
    write: &mut Writer,
    lines: &mut Lines,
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

async fn events_until_finished(lines: &mut Lines) -> Vec<Value> {
    let mut events = vec![];
    loop {
        let event = next(lines).await;
        let finished = event["params"]["event"] == "turn_finished";
        events.push(event);
        if finished {
            return events;
        }
    }
}

#[tokio::test]
async fn a_save_during_a_turn_reaches_the_next_interaction() {
    let root = tempfile::tempdir().unwrap();
    let app = open(&config(root.path())).await;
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
        Value::Null,
    )
    .await;
    let revision = settings["result"]["revision"].as_u64().unwrap_or(0);
    let before = response(&mut write, &mut lines, "before", "state", Value::Null).await;
    let session = before["result"]["session"].as_str().unwrap().to_owned();
    assert_eq!(before["result"]["mode"], "act", "{before}");

    let accepted = response(
        &mut write,
        &mut lines,
        "prompt",
        "prompt",
        json!({"text":"hold the turn"}),
    )
    .await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");

    // The save is accepted while the turn owns the agent.
    let applied = response(
        &mut write,
        &mut lines,
        "apply",
        "apply_settings",
        json!({"revision": revision, "changes": {"mode": "ask"}}),
    )
    .await;
    assert!(applied.get("error").is_none(), "{applied}");
    assert_eq!(applied["result"]["deferred"], true, "{applied}");
    assert!(
        applied["result"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("next interaction")),
        "{applied}"
    );
    let saved = applied["result"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["key"] == "mode")
        .expect("mode entry");
    assert_eq!(saved["value"], "ask", "{applied}");

    // The running turn keeps the configuration it started with.
    let running = response(&mut write, &mut lines, "running", "state", Value::Null).await;
    assert_eq!(running["result"]["mode"], "act", "{running}");
    assert!(
        running["result"]["active_turn"].as_str().is_some(),
        "{running}"
    );

    let cancelled = response(&mut write, &mut lines, "cancel", "cancel", Value::Null).await;
    assert_eq!(cancelled["result"]["requested"], true, "{cancelled}");
    let events = events_until_finished(&mut lines).await;
    assert!(
        events
            .iter()
            .any(|event| event["params"]["event"] == "turn_finished"),
        "{events:?}"
    );

    // The next interaction applies the save before it starts.
    let accepted = response(
        &mut write,
        &mut lines,
        "prompt-2",
        "prompt",
        json!({"text":"continue"}),
    )
    .await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    let applied_state = response(&mut write, &mut lines, "after", "state", Value::Null).await;
    assert_eq!(applied_state["result"]["mode"], "ask", "{applied_state}");
    assert_eq!(
        applied_state["result"]["session"], session,
        "the same session keeps the new settings"
    );

    response(&mut write, &mut lines, "cancel-2", "cancel", Value::Null).await;
    events_until_finished(&mut lines).await;
    drop(write);
    server.abort();
}

#[tokio::test]
async fn a_restart_key_waits_until_the_turn_ends() {
    restart_after_turn(false, false).await;
}

#[tokio::test]
async fn a_permission_edit_waits_until_the_turn_ends() {
    restart_after_turn(true, false).await;
}

#[tokio::test]
async fn a_backend_change_waits_until_the_turn_ends() {
    restart_after_turn(false, true).await;
}

async fn restart_after_turn(permission: bool, backend: bool) {
    let root = tempfile::tempdir().unwrap();
    let app = open(&config(root.path())).await;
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
        Value::Null,
    )
    .await;
    let revision = settings["result"]["revision"].as_u64().unwrap_or(0);
    let before = response(&mut write, &mut lines, "before", "state", Value::Null).await;
    let session = before["result"]["session"].as_str().unwrap().to_owned();

    let accepted = response(
        &mut write,
        &mut lines,
        "prompt",
        "prompt",
        json!({"text":"hold the turn"}),
    )
    .await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");

    let (method, params) = if permission {
        (
            "permission_edit",
            json!({"list":"deny_write", "action":"add", "value":"/new-denied-path"}),
        )
    } else {
        (
            "apply_settings",
            json!({"revision": revision, "changes": if backend { json!({"adhd":true,"agent_backend":"spore-slim"}) } else { json!({"adhd":true}) }}),
        )
    };
    let applied = response(&mut write, &mut lines, "apply", method, params).await;
    assert!(applied.get("error").is_none(), "{applied}");
    if permission {
        assert_eq!(
            applied["result"]["permissions"]["restart_pending"], true,
            "{applied}"
        );
    } else {
        assert_eq!(applied["result"]["deferred"], true, "{applied}");
    }

    // Nothing restarts while the turn runs.
    let running = response(&mut write, &mut lines, "running", "state", Value::Null).await;
    assert!(
        running["result"]["active_turn"].as_str().is_some(),
        "{running}"
    );
    assert_eq!(running["result"]["adhd"], false, "{running}");
    assert_eq!(
        running["result"]["agent_backend"]["preset"],
        "spore-regular"
    );

    let cancelled = response(&mut write, &mut lines, "cancel", "cancel", Value::Null).await;
    assert_eq!(cancelled["result"]["requested"], true, "{cancelled}");
    events_until_finished(&mut lines).await;

    // The replacement starts between interactions, after the turn has ended.
    let restarting = loop {
        let value = next(&mut lines).await;
        if value["params"]["event"] == "restarting" {
            break value;
        }
    };
    assert_eq!(
        restarting["params"]["data"]["keys"],
        if permission {
            json!(["permissions.deny_write"])
        } else if backend {
            json!(["adhd", "agent_backend"])
        } else {
            json!(["adhd"])
        },
        "{restarting}"
    );
    assert_eq!(server.await.unwrap().unwrap(), Some(session));
}
