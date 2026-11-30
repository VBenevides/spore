//! A panic inside one provider call must end the turn, not the session.
//!
//! The barrier sends one failure event and returns the application value, so
//! the same connection still answers `state` afterwards.

use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;
type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;

fn script(root: &std::path::Path, steps: Vec<spore_models::scripted::Step>) -> std::path::PathBuf {
    let path = root.join("script.json");
    std::fs::write(&path, serde_json::to_vec(&steps).unwrap()).unwrap();
    path
}

fn panicking(message: &str) -> spore_models::scripted::Step {
    spore_models::scripted::Step {
        panic: Some(message.into()),
        ..Default::default()
    }
}

fn reply(text: &str) -> spore_models::scripted::Step {
    spore_models::scripted::Step {
        reply: spore_models::Reply {
            text: text.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn config(root: &std::path::Path, script: std::path::PathBuf) -> Config {
    Config {
        workspace: root.join("work"),
        state_dir: root.join("state"),
        backend: "none".into(),
        provider: Some(spore_models::http::Kind::Codex),
        model: Some("explicit-model".into()),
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
    let line = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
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
) -> (Value, Vec<Value>) {
    let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut notifications = vec![];
    loop {
        let value = next(lines).await;
        if value["id"] == id {
            return (value, notifications);
        }
        notifications.push(value);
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
async fn a_provider_panic_keeps_the_session_and_the_connection() {
    let root = tempfile::tempdir().unwrap();
    let config = config(
        root.path(),
        script(
            root.path(),
            vec![panicking("provider call exploded"), reply("still here")],
        ),
    );
    let app = open(&config).await;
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

    let (initialized, _) = response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert!(initialized.get("error").is_none(), "{initialized}");

    let (accepted, _) = response(
        &mut write,
        &mut lines,
        "turn",
        "prompt",
        json!({"text":"panic in the provider"}),
    )
    .await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");

    let events = events_until_finished(&mut lines).await;
    let finished: Vec<&Value> = events
        .iter()
        .filter(|event| event["params"]["event"] == "turn_finished")
        .collect();
    assert_eq!(finished.len(), 1, "one terminal event: {events:?}");
    let data = &finished[0]["params"]["data"];
    assert_eq!(data["status"], "failed", "{data}");
    assert!(
        data["text"]
            .as_str()
            .unwrap()
            .starts_with("The task stopped unexpectedly"),
        "{data}"
    );

    // The connection and the application survive: the same session still
    // answers state, and the next turn runs on the kept state.
    let (state, _) = response(&mut write, &mut lines, "state", "state", json!(null)).await;
    assert!(state.get("error").is_none(), "{state}");
    assert_eq!(state["result"]["session"], session, "{state}");

    let (again, _) = response(
        &mut write,
        &mut lines,
        "retry",
        "prompt",
        json!({"text":"continue after the panic"}),
    )
    .await;
    assert_eq!(again["result"]["accepted"], true, "{again}");
    let mut seen = vec![];
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(3), lines.next_line()).await {
            Ok(Ok(Some(line))) => {
                let value: Value = serde_json::from_str(&line).unwrap();
                let finished = value["params"]["event"] == "turn_finished";
                seen.push(value);
                if finished {
                    break;
                }
            }
            other => panic!("no terminal event after the retry: {seen:?} / {other:?}"),
        }
    }
    let data = &seen
        .iter()
        .find(|event| event["params"]["event"] == "turn_finished")
        .expect("turn finished")["params"]["data"];
    assert_eq!(data["status"], "completed", "{data}");
    assert_eq!(data["text"], "still here", "{data}");
    assert!(!server.is_finished(), "the server task must stay alive");
}
