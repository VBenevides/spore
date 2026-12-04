use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;
async fn next(lines: &mut Lines) -> Value {
    serde_json::from_str(
        &tokio::time::timeout(std::time::Duration::from_secs(8), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
    )
    .unwrap()
}

type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;

async fn send_request(write: &mut Writer, request: &Value) {
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
}

fn assert_output_contains(value: &Value, marker: &str) {
    assert!(
        value["params"]["data"]["output"]
            .as_str()
            .unwrap()
            .contains(marker)
    );
}

async fn open_application(root: &std::path::Path) -> Application {
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    let script = root.join("script.json");
    std::fs::write(
        &script,
        serde_json::to_vec(&vec![spore_models::scripted::Step {
            delay_ms: 1_500,
            reply: spore_models::Reply {
                text: "model-answer".into(),
                ..Default::default()
            },
            ..Default::default()
        }])
        .unwrap(),
    )
    .unwrap();
    Application::open(
        Config {
            workspace: work,
            state_dir: root.join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            approval_policy: Some(spore_policy::approval_policy::Mode::Off),
            script: Some(script),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap()
}

/// Run an exec request while no turn runs. No turn event may appear.
async fn exec_while_idle(lines: &mut Lines, write: &mut Writer) {
    for request in [
        json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{"version":1}}),
        json!({"jsonrpc":"2.0","id":"exec-idle","method":"exec","params":{"command":"printf isolated-idle-marker"}}),
    ] {
        send_request(write, &request).await;
        loop {
            let value = next(lines).await;
            if value["id"] == request["id"] {
                assert!(value.get("error").is_none(), "{value}");
                break;
            }
        }
    }
    loop {
        let value = next(lines).await;
        assert_ne!(value["params"]["event"], "turn_started");
        assert_ne!(value["params"]["event"], "turn_finished");
        if value["params"]["event"] == "exec_finished" {
            assert_output_contains(&value, "isolated-idle-marker");
            return;
        }
    }
}

/// Run an exec request while the model runs. It must finish before the turn.
async fn exec_during_turn(lines: &mut Lines, write: &mut Writer) {
    let prompt =
        json!({"jsonrpc":"2.0","id":"prompt","method":"prompt","params":{"text":"model question"}});
    send_request(write, &prompt).await;
    loop {
        if next(lines).await["params"]["event"] == "request_started" {
            break;
        }
    }
    let exec = json!({"jsonrpc":"2.0","id":"exec-live","method":"exec","params":{"command":"printf isolated-live-marker"}});
    send_request(write, &exec).await;
    let mut accepted = false;
    let mut done = false;
    loop {
        let value = next(lines).await;
        if value["id"] == "exec-live" {
            assert_eq!(value["result"]["accepted"], true, "{value}");
            accepted = true;
        }
        if value["params"]["event"] == "exec_finished" {
            assert_output_contains(&value, "isolated-live-marker");
            assert!(value["params"]["turn_id"].is_null());
            done = true;
        }
        if value["params"]["event"] == "turn_finished" {
            assert!(
                accepted && done,
                "exec must finish while the model is running"
            );
            return;
        }
    }
}

#[tokio::test]
async fn exec_is_independent_of_agent_turns_and_never_enters_the_session() {
    let root = tempfile::tempdir().unwrap();
    let app = open_application(root.path()).await;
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
    exec_while_idle(&mut lines, &mut write).await;
    exec_during_turn(&mut lines, &mut write).await;
    write
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"stop\",\"method\":\"shutdown\"}\n")
        .await
        .unwrap();
    server.await.unwrap().unwrap();
    let journal = std::fs::read_to_string(
        root.path()
            .join("state/sessions")
            .join(format!("{session}.jsonl")),
    )
    .unwrap();
    assert!(!journal.contains("isolated-idle-marker"));
    assert!(!journal.contains("isolated-live-marker"));
    assert!(!journal.contains("exec_intent"));
    assert!(journal.contains("model question"));
}
