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
async fn a_side_question_keeps_its_page_out_of_the_main_session() {
    let root = tempfile::tempdir().unwrap();
    let config = config(
        root.path(),
        script(
            root.path(),
            vec![reply("first answer"), reply("second answer")],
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

    // One normal interaction is the baseline page before the detached turn.
    let (normal, _) = response(
        &mut write,
        &mut lines,
        "normal",
        "prompt",
        json!({"text":"normal question"}),
    )
    .await;
    assert_eq!(normal["result"]["accepted"], true, "{normal}");
    let normal_events = events_until_finished(&mut lines).await;
    let normal_page = &event_named(&normal_events, "page_state")["params"]["data"];
    assert_eq!(normal_page["page"]["detached"], false, "{normal_page}");
    assert_eq!(normal_page["page"]["index"], 0, "{normal_page}");
    assert_eq!(normal_page["total"], 1, "{normal_page}");

    let (accepted, immediate) = response(
        &mut write,
        &mut lines,
        "side",
        "btw",
        json!({"text":"side question"}),
    )
    .await;
    assert!(immediate.is_empty(), "{immediate:?}");
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    assert_eq!(accepted["result"]["detached"], true, "{accepted}");
    assert!(
        accepted["result"]["turn_id"].as_str().is_some(),
        "{accepted}"
    );

    // The side application writes its own page in its own session, and the
    // designation tells the client which page that is without touching the page
    // this session is writing.
    let btw_events = events_until_finished(&mut lines).await;
    let side_page = &event_named(&btw_events, "page_state")["params"]["data"];
    assert_eq!(side_page["page"]["detached"], true, "{side_page}");
    assert_eq!(side_page["page"]["index"], 1, "{side_page}");
    assert_eq!(side_page["total"], 2, "{side_page}");
    assert_eq!(
        btw_events
            .iter()
            .filter(|event| event["params"]["event"] == "page_state")
            .count(),
        1,
        "{btw_events:?}"
    );
    let side_session = accepted["result"]["session"].as_str().unwrap().to_owned();
    assert_ne!(
        side_session, session,
        "the side page lives in its own session: {accepted}"
    );
    let finished = &event_named(&btw_events, "turn_finished")["params"]["data"];
    assert_eq!(finished["status"], "completed", "{finished}");
    assert!(!finished["text"].as_str().unwrap().is_empty(), "{finished}");

    let (state, _) = response(&mut write, &mut lines, "state-btw", "state", json!(null)).await;
    assert_eq!(state["result"]["active_turn"], Value::Null, "{state}");
    assert_eq!(state["result"]["page"]["detached"], false, "{state}");
    assert_eq!(state["result"]["page"]["index"], 0, "{state}");
    assert_eq!(state["result"]["page_count"], 1, "{state}");

    // A second side question names the first side session, so it continues the
    // same detached page history instead of opening another side session.
    let (continued, immediate) = response(
        &mut write,
        &mut lines,
        "side-continue",
        "btw",
        json!({"text":"continue side","session":side_session}),
    )
    .await;
    assert!(immediate.is_empty(), "{immediate:?}");
    assert_eq!(continued["result"]["accepted"], true, "{continued}");
    assert_eq!(continued["result"]["detached"], true, "{continued}");
    assert_eq!(continued["result"]["session"], side_session, "{continued}");
    let continued_events = events_until_finished(&mut lines).await;
    let continued_pages: Vec<_> = continued_events
        .iter()
        .filter(|event| event["params"]["event"] == "page_state")
        .collect();
    assert_eq!(continued_pages.len(), 1, "{continued_events:?}");
    // The continuation extends the same detached thread page, so its page state
    // keeps the first side page's index and total instead of opening a page.
    let continued_page = &continued_pages[0]["params"]["data"];
    assert_eq!(continued_page["page"]["detached"], true, "{continued_page}");
    assert_eq!(
        continued_page["page"]["index"], side_page["page"]["index"],
        "{continued_page}"
    );
    assert_eq!(
        continued_page["total"], side_page["total"],
        "{continued_page}"
    );
    assert_eq!(continued_page["page"]["index"], 1, "{continued_page}");
    assert_eq!(continued_page["total"], 2, "{continued_page}");
    let finished = &event_named(&continued_events, "turn_finished")["params"]["data"];
    assert_eq!(finished["status"], "completed", "{finished}");

    // The continuation writes only in the side session; the main page stays put.
    let (state, _) = response(
        &mut write,
        &mut lines,
        "state-continued",
        "state",
        json!(null),
    )
    .await;
    assert_eq!(state["result"]["active_turn"], Value::Null, "{state}");
    assert_eq!(state["result"]["page"]["detached"], false, "{state}");
    assert_eq!(state["result"]["page"]["index"], 0, "{state}");
    assert_eq!(state["result"]["page_count"], 1, "{state}");

    // A normal prompt still counts only the pages this session owns.
    let (follow_up, _) = response(
        &mut write,
        &mut lines,
        "follow-up",
        "prompt",
        json!({"text":"follow up"}),
    )
    .await;
    assert_eq!(follow_up["result"]["accepted"], true, "{follow_up}");
    let follow_events = events_until_finished(&mut lines).await;
    let follow_page = &event_named(&follow_events, "page_state")["params"]["data"];
    assert_eq!(follow_page["page"]["detached"], false, "{follow_page}");
    assert_eq!(follow_page["page"]["index"], 1, "{follow_page}");
    assert_eq!(follow_page["total"], 2, "{follow_page}");

    let _ = response(&mut write, &mut lines, "shutdown", "shutdown", json!(null)).await;
    drop(write);
    server.await.unwrap().unwrap();

    let dir = spore_harness::state::sessions_dir(&config.state_dir);
    let main_path = dir.join(format!("{session}.jsonl"));
    let main_records = records(&main_path);
    let user_texts: Vec<_> = main_records
        .iter()
        .filter(|record| record["type"] == "message" && record["message"]["role"] == "user")
        .map(|record| record["message"]["text"].as_str().unwrap())
        .collect();
    assert_eq!(user_texts, vec!["normal question", "follow up"]);
    assert!(
        main_records
            .iter()
            .all(|record| record["type"] != "btw_message"),
        "the side session keeps the detached record: {main_records:?}"
    );
    assert_eq!(pages::index(&main_records).len(), 2);
    let history = pages::restore(&main_records).unwrap();
    assert!(
        history
            .iter()
            .all(|message| !message.text.contains("side question"))
    );
    assert!(
        history
            .iter()
            .any(|message| message.text == "second answer")
    );

    // The question and its answer are persisted in the side session instead,
    // which starts from a copy of the context it was asked from.
    let mut others: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| *path != main_path && path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    assert_eq!(others.len(), 1, "one side session: {others:?}");
    let side_records = records(&others.pop().unwrap());
    let seeded: Vec<_> = side_records
        .iter()
        .filter(|record| record["type"] == "message")
        .map(|record| record["message"]["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        seeded,
        vec!["normal question", "first answer"],
        "the detached agent starts from the current context: {side_records:?}"
    );
    let btw: Vec<_> = side_records
        .iter()
        .filter(|record| record["type"] == "btw_message")
        .collect();
    assert_eq!(btw.len(), 2, "two detached records: {side_records:?}");
    assert_eq!(btw[0]["prompt"], "side question");
    assert_eq!(btw[1]["prompt"], "continue side");
    assert!(!btw[1]["reply"].as_str().unwrap().is_empty(), "{btw:?}");
    // Both exchanges accumulate in one detached thread page after the copied
    // context, so the side session keeps exactly two pages.
    let side_pages = pages::index(&side_records);
    assert_eq!(side_pages.len(), 2, "{side_records:?}");
    assert!(!side_pages[0].detached, "{side_pages:?}");
    assert!(side_pages[1].detached, "{side_pages:?}");
    assert_eq!(side_pages[1].index, 1, "{side_pages:?}");
    let first_btw = side_records
        .iter()
        .position(|record| record["type"] == "btw_message")
        .unwrap();
    assert_eq!(
        side_pages[1].prompt_id,
        (first_btw + 1) as u64,
        "{side_pages:?}"
    );
}

#[tokio::test]
async fn a_btw_continuation_must_name_an_existing_detached_session() {
    let root = tempfile::tempdir().unwrap();
    let config = config(
        root.path(),
        script(root.path(), vec![reply("unused answer")]),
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

    // The main session is never a detached context, even though its id is valid.
    let (main_rejection, immediate) = response(
        &mut write,
        &mut lines,
        "main-rejection",
        "btw",
        json!({"text":"continue main","session":session}),
    )
    .await;
    assert!(
        immediate
            .iter()
            .all(|event| event["params"]["event"] != "page_state"),
        "{immediate:?}"
    );
    assert_eq!(main_rejection["error"]["code"], -32000, "{main_rejection}");
    assert!(
        main_rejection["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("main session")),
        "{main_rejection}"
    );

    // A session with no side journal cannot be resumed, so this cannot attach to
    // an arbitrary normal session either.
    let (missing_rejection, immediate) = response(
        &mut write,
        &mut lines,
        "missing-rejection",
        "btw",
        json!({"text":"continue missing","session":"missing-side"}),
    )
    .await;
    assert!(
        immediate
            .iter()
            .all(|event| event["params"]["event"] != "page_state"),
        "{immediate:?}"
    );
    assert_eq!(
        missing_rejection["error"]["code"], -32000,
        "{missing_rejection}"
    );
    assert!(
        missing_rejection["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("could not be resumed")),
        "{missing_rejection}"
    );

    let (state, _) = response(&mut write, &mut lines, "state", "state", json!(null)).await;
    assert_eq!(state["result"]["page_count"], 0, "{state}");
    assert_eq!(state["result"]["page"], Value::Null, "{state}");

    let _ = response(&mut write, &mut lines, "shutdown", "shutdown", json!(null)).await;
    drop(write);
    server.await.unwrap().unwrap();

    let dir = spore_harness::state::sessions_dir(&config.state_dir);
    let main_path = dir.join(format!("{session}.jsonl"));
    let main_records = records(&main_path);
    assert!(
        main_records
            .iter()
            .all(|record| record["type"] != "btw_message"),
        "rejected continuations write no side page: {main_records:?}"
    );
    let others: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| *path != main_path && path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    assert!(
        others.is_empty(),
        "rejected continuations open no side session: {others:?}"
    );
}

/// A side question asked while a turn runs cannot share the application, so the
/// server accepts it, answers it after that turn, and never stores it in history.
#[tokio::test]
async fn a_side_question_runs_beside_the_turn_that_owns_the_session() {
    let root = tempfile::tempdir().unwrap();
    let mut slow = reply("answer");
    slow.delay_ms = 2_000;
    let config = config(root.path(), script(root.path(), vec![slow]));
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

    let (normal, _) = response(
        &mut write,
        &mut lines,
        "normal",
        "prompt",
        json!({"text":"normal question"}),
    )
    .await;
    assert_eq!(normal["result"]["accepted"], true, "{normal}");

    // The side question is accepted at once: it never waits for the turn that
    // owns the session.
    let (side, _) = response(
        &mut write,
        &mut lines,
        "side",
        "btw",
        json!({"text":"side question"}),
    )
    .await;
    assert_eq!(side["result"]["accepted"], true, "{side}");
    assert_eq!(side["result"]["detached"], true, "{side}");
    assert!(side["result"]["deferred"].is_null(), "{side}");

    // The side turn starts while the normal turn still waits on the model.
    let mut events = Vec::new();
    let started = loop {
        let event = next(&mut lines).await;
        assert_ne!(
            event["params"]["event"], "turn_finished",
            "the side turn must start before any turn finishes: {event}"
        );
        events.push(event.clone());
        if event["params"]["event"] == "turn_started" {
            break event;
        }
    };
    assert_eq!(
        started["params"]["turn_id"], side["result"]["turn_id"],
        "{started}"
    );

    // Both turns finish. The side answer is streamed under its own turn id.
    events.extend(events_until_finished(&mut lines).await);
    events.extend(events_until_finished(&mut lines).await);
    let finishes = events
        .iter()
        .filter(|event| event["params"]["event"] == "turn_finished")
        .count();
    assert_eq!(finishes, 2, "{events:?}");
    // The side application owns its own session, so the only page event it adds
    // is its own designated page, flagged detached.
    let detached: Vec<_> = events
        .iter()
        .filter(|event| event["params"]["event"] == "page_state")
        .filter(|event| event["params"]["data"]["page"]["detached"] == true)
        .collect();
    assert_eq!(detached.len(), 1, "{events:?}");
    assert_eq!(
        detached[0]["params"]["data"]["page"]["index"], 0,
        "{events:?}"
    );
    assert_eq!(detached[0]["params"]["data"]["total"], 1, "{events:?}");

    let _ = response(&mut write, &mut lines, "shutdown", "shutdown", json!(null)).await;
    drop(write);
    server.await.unwrap().unwrap();

    let dir = spore_harness::state::sessions_dir(&config.state_dir);
    let main_path = dir.join(format!("{session}.jsonl"));
    let main = records(&main_path);
    let user_texts: Vec<_> = main
        .iter()
        .filter(|record| record["type"] == "message" && record["message"]["role"] == "user")
        .map(|record| record["message"]["text"].as_str().unwrap())
        .collect();
    assert_eq!(user_texts, vec!["normal question"]);
    assert!(
        main.iter().all(|record| record["type"] != "btw_message"),
        "the side session keeps the detached record: {main:?}"
    );
    let mut others: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| *path != main_path && path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    assert_eq!(others.len(), 1, "one side session: {others:?}");
    let side_records = records(&others.pop().unwrap());
    let btw = side_records
        .iter()
        .find(|record| record["type"] == "btw_message")
        .expect("persisted side record");
    assert_eq!(btw["prompt"], "side question");
    assert_eq!(btw["reply"], "answer");
    assert!(
        side_records
            .iter()
            .all(|record| record["message"]["text"] != json!("normal question")),
        "the side session never sees the main prompt: {side_records:?}"
    );
}
