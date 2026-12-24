use serde_json::{Value, json};
use spore_harness::{
    application::Application,
    config::Config,
    sessions::read_live_records,
    state::{session_path, sessions_dir},
};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

const LIMIT: u64 = 64 * 1024 * 1024;

fn config(root: &Path, script: std::path::PathBuf) -> Config {
    Config {
        workspace: root.join("work"),
        state_dir: root.join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        ..Default::default()
    }
}

async fn open(config: &Config, resume: Option<&str>) -> Application {
    fs::create_dir_all(&config.workspace).unwrap();
    Application::open(config.clone(), std::env::current_exe().unwrap(), resume)
        .await
        .unwrap()
}

/// Append valid filler records after the existing chain until the journal is
/// close to `target` bytes.
fn fill_to(path: &Path, mut id: usize, target: u64) {
    let mut file = OpenOptions::new().append(true).open(path).unwrap();
    let mut length = file.metadata().unwrap().len();
    while length < target {
        id += 1;
        let parent = if id == 1 { Value::Null } else { json!(id - 1) };
        let probe = serde_json::to_string(&json!({
            "version": 1,
            "id": id,
            "parent": parent,
            "entry": {"type": "note", "text": ""},
        }))
        .unwrap();
        let overhead = probe.len() as u64 + 1;
        let left = target - length;
        if left < overhead {
            break;
        }
        let text_len = (left - overhead).min(1_800_000) as usize;
        let line = serde_json::to_string(&json!({
            "version": 1,
            "id": id,
            "parent": parent,
            "entry": {"type": "note", "text": "x".repeat(text_len)},
        }))
        .unwrap();
        assert_eq!(line.len() as u64 + 1, overhead + text_len as u64);
        file.write_all(line.as_bytes()).unwrap();
        file.write_all(b"\n").unwrap();
        length += line.len() as u64 + 1;
    }
}

fn journal_files(state: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(sessions_dir(state))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".jsonl"))
        .collect();
    names.sort();
    names
}

type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;
type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;

async fn next(lines: &mut Lines) -> Value {
    let line = tokio::time::timeout(std::time::Duration::from_secs(10), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn request_collect(
    write: &mut Writer,
    lines: &mut Lines,
    id: &str,
    method: &str,
    params: Value,
) -> (Value, Vec<Value>) {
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
    let mut notifications = Vec::new();
    loop {
        let value = next(lines).await;
        if value["id"] == id {
            return (value, notifications);
        }
        notifications.push(value);
    }
}

async fn request(
    write: &mut Writer,
    lines: &mut Lines,
    id: &str,
    method: &str,
    params: Value,
) -> Value {
    request_collect(write, lines, id, method, params).await.0
}

async fn wait_turn_finished(lines: &mut Lines) -> Value {
    loop {
        let value = next(lines).await;
        if value["params"]["event"] == "turn_finished" {
            return value;
        }
    }
}

#[tokio::test]
async fn a_prompt_that_crosses_the_limit_rolls_the_journal_over() {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("script.json");
    let reply = spore_models::scripted::Step {
        reply: spore_models::Reply {
            text: "first answer".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    fs::write(&script, serde_json::to_vec(&vec![reply]).unwrap()).unwrap();
    let config = config(root.path(), script);

    let app = open(&config, None).await;
    let session = app.session_id().to_owned();
    drop(app);
    let path = session_path(&config.state_dir, &session);
    let count = read_live_records(&config.state_dir, &session)
        .unwrap()
        .len();
    fill_to(&path, count, LIMIT - 1024);
    let filled_count = read_live_records(&config.state_dir, &session)
        .unwrap()
        .len();
    let before = fs::metadata(&path).unwrap().len();
    assert!(before < LIMIT);
    let original_files = journal_files(&config.state_dir);

    let app = open(&config, Some(&session)).await;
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

    let prompt = "p".repeat(4096);
    let (started, _) = request_collect(
        &mut write,
        &mut lines,
        "crossing",
        "prompt",
        json!({"text":prompt}),
    )
    .await;
    assert_eq!(started["result"]["accepted"], true, "{started}");
    let finished = wait_turn_finished(&mut lines).await;
    assert_eq!(finished["params"]["data"]["status"], "completed", "{finished}");

    // The same session rolled over, the old filler text is gone, and both the
    // new prompt and its response are durably kept.
    assert!(fs::metadata(&path).unwrap().len() < 1024 * 1024);
    assert_eq!(journal_files(&config.state_dir), original_files);
    let state = request(&mut write, &mut lines, "state", "state", Value::Null).await;
    assert_eq!(state["result"]["session"], json!(session));
    let records = read_live_records(&config.state_dir, &session).unwrap();
    assert_eq!(records[..filled_count].iter().filter(|record| record["type"] == "rollover").count(), filled_count - count);
    assert!(!records.iter().any(|record| record["type"] == "note"));
    let texts: Vec<&str> = records
        .iter()
        .filter_map(|record| record["message"]["text"].as_str())
        .collect();
    assert_eq!(texts, [prompt.as_str(), "first answer"]);
    let timing = records
        .iter()
        .find(|record| record["type"] == "interaction_timing")
        .expect("interaction timing");
    assert_eq!(timing["prompt_id"], json!(filled_count + 1));
    assert!(records.len() >= filled_count + 2);

    cancel.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_reply_that_crosses_the_limit_rolls_over_and_finishes() {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("script.json");
    let reply = spore_models::scripted::Step {
        reply: spore_models::Reply {
            text: "z".repeat(8192),
            ..Default::default()
        },
        ..Default::default()
    };
    fs::write(&script, serde_json::to_vec(&vec![reply]).unwrap()).unwrap();
    let config = config(root.path(), script);

    let app = open(&config, None).await;
    let session = app.session_id().to_owned();
    drop(app);
    let path = session_path(&config.state_dir, &session);
    let count = read_live_records(&config.state_dir, &session)
        .unwrap()
        .len();
    fill_to(&path, count, LIMIT - 1024);
    let filled_count = read_live_records(&config.state_dir, &session)
        .unwrap()
        .len();
    let original_files = journal_files(&config.state_dir);

    let app = open(&config, Some(&session)).await;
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

    // The prompt fits; the large scripted reply crosses the limit during the
    // active turn and rolls the old records away instead of failing the turn.
    let (started, _) = request_collect(
        &mut write,
        &mut lines,
        "crossing",
        "prompt",
        json!({"text":"hi"}),
    )
    .await;
    assert_eq!(started["result"]["accepted"], true, "{started}");
    let finished = wait_turn_finished(&mut lines).await;
    assert_eq!(finished["params"]["data"]["status"], "completed", "{finished}");
    assert_eq!(journal_files(&config.state_dir), original_files);
    assert!(fs::metadata(&path).unwrap().len() < 1024 * 1024);
    let records = read_live_records(&config.state_dir, &session).unwrap();
    let texts: Vec<&str> = records
        .iter()
        .filter_map(|record| record["message"]["text"].as_str())
        .collect();
    assert_eq!(texts, ["hi", &"z".repeat(8192)]);
    assert!(records[..filled_count].iter().any(|record| record["type"] == "rollover"));
    let timing = records
        .iter()
        .find(|record| record["type"] == "interaction_timing")
        .expect("interaction timing");
    assert_eq!(timing["prompt_id"], json!(filled_count + 1));

    cancel.cancel();
    task.await.unwrap().unwrap();
}
