use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config, pages};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;
type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;

fn script(root: &std::path::Path, steps: Vec<spore_models::scripted::Step>) -> std::path::PathBuf {
    let path = root.join("script.json");
    std::fs::write(&path, serde_json::to_vec(&steps).unwrap()).unwrap();
    path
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

fn event_named<'a>(events: &'a [Value], name: &str) -> &'a Value {
    events
        .iter()
        .find(|event| event["params"]["event"] == name)
        .unwrap_or_else(|| panic!("missing {name} in {events:?}"))
}

fn records(path: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| {
            let record: Value = serde_json::from_str(line).unwrap();
            record["entry"].clone()
        })
        .collect()
}

#[tokio::test]
async fn request_returns_a_notice_and_does_not_add_transcript_messages() {
    let root = tempfile::tempdir().unwrap();
    let document = "# Bug report: Crash on resume\n\n## Summary\n\nResuming a session crashes.\n\n## Regression tests\n\n- Resume after shutdown.\n";
    let config = config(
        root.path(),
        script(root.path(), vec![reply("normal answer"), reply(document)]),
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
    assert!(
        initialized["result"]["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|capability| capability == "request"),
        "{initialized}"
    );

    let (normal, _) = response(
        &mut write,
        &mut lines,
        "normal",
        "prompt",
        json!({"text":"normal question"}),
    )
    .await;
    assert_eq!(normal["result"]["accepted"], true, "{normal}");
    let _ = events_until_finished(&mut lines).await;
    let (before, _) = response(&mut write, &mut lines, "state-before", "state", json!(null)).await;

    let (accepted, immediate) = response(
        &mut write,
        &mut lines,
        "request",
        "request",
        json!({"text":"Fix the crash when resuming a session"}),
    )
    .await;
    assert!(immediate.is_empty(), "{immediate:?}");
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    assert_eq!(accepted["result"]["detached"], true, "{accepted}");
    assert!(
        accepted["result"]["turn_id"].as_str().is_some(),
        "{accepted}"
    );

    let events = events_until_finished(&mut lines).await;
    let notice = event_named(&events, "notice")["params"]["data"]["message"]
        .as_str()
        .unwrap();
    assert!(notice.starts_with("Request saved to "), "{notice}");
    let finished = &event_named(&events, "turn_finished")["params"]["data"];
    assert_eq!(finished["status"], "completed", "{finished}");
    assert_eq!(finished["prompt_id"], Value::Null, "{finished}");
    assert_eq!(finished["text"], notice, "{finished}");
    let path = notice
        .strip_prefix("Request saved to ")
        .expect("saved path");
    assert!(std::path::Path::new(path).is_file(), "{path}");
    assert!(
        path.ends_with("_BUG_crash-on-resume.md"),
        "unexpected request filename {path}"
    );
    let written = std::fs::read_to_string(path).unwrap();
    assert_eq!(
        written,
        format!(
            "> Spore version: {}\n\n{document}",
            spore_harness::request::SPORE_VERSION
        )
    );
    assert!(
        written.contains(&format!(
            "Spore version: {}",
            spore_harness::request::SPORE_VERSION
        )),
        "{written}"
    );
    assert!(
        std::path::Path::new(path).starts_with(
            config
                .state_dir
                .join(spore_harness::state::REQUESTS_DIRECTORY)
        ),
        "{path}"
    );

    let (after, _) = response(&mut write, &mut lines, "state-after", "state", json!(null)).await;
    assert_eq!(
        after["result"]["history_entries"], before["result"]["history_entries"],
        "{after}"
    );
    assert_eq!(
        after["result"]["page_count"], before["result"]["page_count"],
        "{after}"
    );
    assert_eq!(after["result"]["active_turn"], Value::Null, "{after}");

    let _ = response(&mut write, &mut lines, "shutdown", "shutdown", json!(null)).await;
    drop(write);
    server.await.unwrap().unwrap();

    let records = records(
        &spore_harness::state::sessions_dir(&config.state_dir).join(format!("{session}.jsonl")),
    );
    let user_texts: Vec<_> = records
        .iter()
        .filter(|record| record["type"] == "message" && record["message"]["role"] == "user")
        .map(|record| record["message"]["text"].as_str().unwrap())
        .collect();
    assert_eq!(user_texts, vec!["normal question"]);
    assert!(
        records
            .iter()
            .any(|record| { record["type"] == "usage" && record["source"] == "request" })
    );
    let history = pages::restore(&records).unwrap();
    assert!(history.iter().all(|message| {
        !message
            .text
            .contains("Fix the crash when resuming a session")
            && !message.text.contains("Crash on resume")
    }));
}
