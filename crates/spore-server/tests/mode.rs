use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use spore_models::{Reply, ToolCall, scripted::Step};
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
    assert_eq!(delegate["result"]["enabled"], true, "{delegate}");

    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;
type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;

/// Send one request and keep every event that arrives before the reply.
async fn response_logged(
    write: &mut Writer,
    lines: &mut Lines,
    id: &str,
    method: &str,
    params: Value,
    log: &mut Vec<Value>,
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
        if value["method"] == "event" {
            log.push(value);
        }
    }
}

/// Serve an application that answers the first turn with one `write` call.
async fn write_turn_server(
    root: &std::path::Path,
    mode: spore_policy::Mode,
    delay_ms: u64,
) -> (
    Writer,
    Lines,
    tokio::task::JoinHandle<std::io::Result<Option<String>>>,
) {
    let steps = vec![write_step("one", delay_ms), text_step()];
    scripted_server(root, mode, steps).await
}

fn write_step(content: &str, delay_ms: u64) -> Step {
    Step {
        reply: Reply {
            tool_calls: vec![ToolCall {
                id: content.into(),
                name: "write".into(),
                arguments: json!({"path":"note.txt","content":content}),
            }],
            ..Default::default()
        },
        delay_ms,
        ..Default::default()
    }
}

fn text_step() -> Step {
    Step {
        reply: Reply {
            text: "done".into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Serve an application with an explicit script.
async fn scripted_server(
    root: &std::path::Path,
    mode: spore_policy::Mode,
    steps: Vec<Step>,
) -> (
    Writer,
    Lines,
    tokio::task::JoinHandle<std::io::Result<Option<String>>>,
) {
    let workspace = root.join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    let script = root.join("script.json");
    std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
    let app = Application::open(
        Config {
            workspace,
            state_dir: root.join("state"),
            script: Some(script),
            backend: "none".into(),
            delegation_enabled: false,
            mode,
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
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
    let init = response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version": spore_protocol::VERSION}),
    )
    .await;
    assert!(init["error"].is_null(), "{init}");
    (write, lines, task)
}

/// Send one prompt and wait for its terminal event.
async fn run_prompt(write: &mut Writer, lines: &mut Lines) {
    let started = response(write, lines, "start", "prompt", json!({"text":"write it"})).await;
    assert_eq!(started["result"]["accepted"], true, "{started}");
    loop {
        let event = next(lines).await;
        if event["params"]["event"] == "turn_finished" {
            return;
        }
    }
}

#[tokio::test]
async fn act_switch_before_a_turn_allows_the_write() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, server) =
        write_turn_server(root.path(), spore_policy::Mode::Ask, 0).await;
    let act = response(
        &mut write,
        &mut lines,
        "act",
        "set_mode",
        json!({"mode":"act"}),
    )
    .await;
    assert_eq!(act["result"]["mode"], "act", "{act}");
    run_prompt(&mut write, &mut lines).await;
    let text = std::fs::read_to_string(root.path().join("work").join("note.txt")).unwrap();
    assert_eq!(text, "one");
    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn act_switch_during_a_turn_allows_the_next_write() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, server) =
        write_turn_server(root.path(), spore_policy::Mode::Ask, 300).await;
    let mut log = Vec::new();
    let started = response_logged(
        &mut write,
        &mut lines,
        "start",
        "prompt",
        json!({"text":"write it"}),
        &mut log,
    )
    .await;
    assert_eq!(started["result"]["accepted"], true, "{started}");
    let act = response_logged(
        &mut write,
        &mut lines,
        "act",
        "set_mode",
        json!({"mode":"act"}),
        &mut log,
    )
    .await;
    assert_eq!(act["result"]["mode"], "act", "{act}");
    loop {
        let event = next(&mut lines).await;
        if event["params"]["event"] == "turn_finished" {
            break;
        }
        log.push(event);
    }
    let events: Vec<&str> = log
        .iter()
        .filter_map(|event| event["params"]["event"].as_str())
        .collect();
    let text = std::fs::read_to_string(root.path().join("work").join("note.txt"));
    assert_eq!(text.as_deref().ok(), Some("one"), "events: {events:?}");
    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

async fn run_turn_logged(write: &mut Writer, lines: &mut Lines, id: &str, log: &mut Vec<Value>) {
    let started = response_logged(write, lines, id, "prompt", json!({"text":"go"}), log).await;
    assert_eq!(started["result"]["accepted"], true, "{started}");
    loop {
        let event = next(lines).await;
        let finished = event["params"]["event"] == "turn_finished";
        log.push(event);
        if finished {
            return;
        }
    }
}

/// Every `mode` record in the session journals, in file and line order.
fn mode_records(dir: &std::path::Path) -> Vec<String> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|kind| kind.to_str()) == Some("jsonl") {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut modes = Vec::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        for line in text.lines() {
            let Ok(value) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if value["entry"]["type"] == "mode" {
                modes.push(
                    value["entry"]["mode"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                );
            }
        }
    }
    modes
}

#[tokio::test]
async fn ask_switch_applies_between_turns_and_switches_back() {
    let root = tempfile::tempdir().unwrap();
    let steps = vec![
        write_step("one", 0),
        write_step("two", 0),
        text_step(),
        write_step("three", 0),
        text_step(),
    ];
    let (mut write, mut lines, server) =
        scripted_server(root.path(), spore_policy::Mode::Ask, steps).await;
    let note = root.path().join("work").join("note.txt");
    let mut log = Vec::new();
    run_turn_logged(&mut write, &mut lines, "t1", &mut log).await;
    assert!(!note.exists(), "ASK must refuse the first write");
    let act = response_logged(
        &mut write,
        &mut lines,
        "act",
        "set_mode",
        json!({"mode":"act"}),
        &mut log,
    )
    .await;
    assert_eq!(act["result"]["mode"], "act", "{act}");
    run_turn_logged(&mut write, &mut lines, "t2", &mut log).await;
    assert_eq!(std::fs::read_to_string(&note).unwrap(), "two");
    let ask = response_logged(
        &mut write,
        &mut lines,
        "ask",
        "set_mode",
        json!({"mode":"ask"}),
        &mut log,
    )
    .await;
    assert_eq!(ask["result"]["mode"], "ask", "{ask}");
    run_turn_logged(&mut write, &mut lines, "t3", &mut log).await;
    assert_eq!(
        std::fs::read_to_string(&note).unwrap(),
        "two",
        "ASK must refuse the third write"
    );
    let raw = serde_json::to_string(&log).unwrap();
    assert!(
        raw.contains("ASK mode does not permit file writes or mutating commands"),
        "ASK refusal text missing: {raw}"
    );
    // The journal writer flushes when the server drops the application.
    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
    assert_eq!(
        mode_records(&root.path().join("state")),
        vec!["act".to_owned(), "ask".to_owned()]
    );
}
