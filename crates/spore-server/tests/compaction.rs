use serde_json::{Value, json};
use spore_agent::{
    SessionStore,
    native::{Composition, Source},
};
use spore_harness::{application::Application, config::Config, sessions::Session};
use spore_models::{Message, ToolCall};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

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

fn reply_with_usage(
    text: &str,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
) -> spore_models::scripted::Step {
    spore_models::scripted::Step {
        reply: spore_models::Reply {
            text: text.into(),
            usage: spore_models::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    }
}

fn write_session(
    state: &std::path::Path,
    id: &str,
    workspace: &std::path::Path,
    records: &[Value],
) {
    let path = state.join(format!("{id}.jsonl"));
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({
            "type":"session",
            "workspace":workspace,
            "page_context_version":1
        }))
        .unwrap();
    for record in records {
        session.append(record.clone()).unwrap();
    }
}

fn compaction_stages(events: &[Value], turn: Option<&str>) -> Vec<(bool, String)> {
    events
        .iter()
        .filter(|event| event["params"]["event"] == "context_compaction")
        .filter(|event| {
            let actual = event["params"]["turn_id"].as_str();
            actual == turn
        })
        .map(|event| {
            (
                event["params"]["data"]["active"].as_bool().unwrap(),
                event["params"]["data"]["stage"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            )
        })
        .collect()
}

fn reports(events: &[Value]) -> Vec<&Value> {
    events
        .iter()
        .filter(|event| event["params"]["event"] == "compaction_report")
        .collect()
}

fn config(root: &std::path::Path, script: std::path::PathBuf, background: bool) -> Config {
    Config {
        workspace: root.join("work"),
        state_dir: root.join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        compact_background: background,
        ..Default::default()
    }
}

async fn open(config: &Config) -> Application {
    std::fs::create_dir_all(&config.workspace).unwrap();
    Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap()
}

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

async fn finish_turn(
    lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
) {
    loop {
        if next(lines).await["params"]["event"] == "turn_finished" {
            return;
        }
    }
}

async fn prompt(
    write: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    id: &str,
    text: &str,
) -> Value {
    let (response, notifications) =
        response(write, lines, id, "prompt", json!({"text":text})).await;
    if !notifications
        .iter()
        .any(|value| value["params"]["event"] == "turn_finished")
    {
        finish_turn(lines).await;
    }
    response
}

#[tokio::test]
async fn foreground_compact_archives_one_interaction_and_reports_nothing_afterward() {
    let root = tempfile::tempdir().unwrap();
    let config = config(
        root.path(),
        script(
            root.path(),
            vec![
                reply("first reply"),
                reply("second reply"),
                reply_with_usage("summary facts", 50, 10, 7),
            ],
        ),
        false,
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
    assert!(initialized.get("error").is_none());
    prompt(&mut write, &mut lines, "one", "first").await;
    prompt(&mut write, &mut lines, "two", "second").await;

    let (compacted, events) =
        response(&mut write, &mut lines, "compact", "compact", json!(null)).await;
    assert_eq!(
        compaction_stages(&events, None),
        [
            (true, "preparing".to_owned()),
            (true, "summarizing".to_owned()),
            (true, "applying summary".to_owned()),
            (false, "complete".to_owned()),
        ]
    );
    let report_events = reports(&events);
    assert_eq!(report_events.len(), 1, "{events:?}");
    let report = &report_events[0]["params"]["data"];
    assert_eq!(report["input_tokens"], 50);
    assert_eq!(report["output_tokens"], 10);
    assert_eq!(report["cache_read_tokens"], 7);
    assert!(report["elapsed_ms"].is_u64(), "{report}");
    let result = &compacted["result"];
    assert_eq!(result["compacted"], true, "{compacted}");
    let through = result["through"].as_u64().unwrap();
    let active_from = result["active_from"].as_u64().unwrap();
    assert!(through > 0);
    assert!(active_from > through);
    assert!(events.iter().any(|event| {
        event["params"]["event"] == "context_archived"
            && event["params"]["data"]["through"] == through
    }));
    assert!(events.iter().any(|event| {
        event["params"]["event"] == "notice"
            && event["params"]["data"]["message"]
                .as_str()
                .unwrap()
                .contains("Context compacted")
    }));

    let (nothing, _) = response(
        &mut write,
        &mut lines,
        "compact-again",
        "compact",
        json!(null),
    )
    .await;
    assert_eq!(
        nothing["result"],
        json!({"compacted":false,"reason":"no older interaction"})
    );

    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();

    let mut resumed = Application::open(config, std::env::current_exe().unwrap(), Some(&session))
        .await
        .unwrap();
    let checkpoints: Vec<_> = resumed
        .display_records()
        .iter()
        .filter(|record| record["type"] == "context_checkpoint")
        .collect();
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0]["through"], through);
    assert_eq!(checkpoints[0]["active_from"], active_from);
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn applied_compaction_settings_reach_the_running_application() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path(), script(root.path(), vec![]), false);
    let app = open(&config).await;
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
    let (settings, _) = response(
        &mut write,
        &mut lines,
        "settings",
        "get_settings",
        json!(null),
    )
    .await;
    let revision = settings["result"]["revision"].as_u64().unwrap();
    let (applied, _) = response(
        &mut write,
        &mut lines,
        "apply",
        "apply_settings",
        json!({
            "revision": revision,
            "changes": {
                "compact_reserve_tokens": 20_000,
                "compact_threshold_percent": 75,
                "compact_after_tokens": 12_000,
            },
        }),
    )
    .await;
    assert!(applied.get("error").is_none(), "{applied}");
    let entries = applied["result"]["entries"].as_array().unwrap();
    for (key, expected) in [
        ("compact_reserve_tokens", json!(20_000)),
        ("compact_threshold_percent", json!(75)),
        ("compact_after_tokens", json!(12_000)),
    ] {
        let entry = entries
            .iter()
            .find(|entry| entry["key"] == key)
            .unwrap_or_else(|| panic!("missing {key}: {applied}"));
        assert_eq!(entry["value"], expected, "{key}: {applied}");
    }
    // The cached state drives the footer meter, so it must follow the new trigger.
    let (state, _) = response(&mut write, &mut lines, "limited", "state", json!(null)).await;
    assert_eq!(state["result"]["compact_limit"], json!(12_000), "{state}");

    let (compacted, _) = response(&mut write, &mut lines, "compact", "compact", json!(null)).await;
    // E2: the summary runs inside the command, so no `accepted` reply follows.
    assert_eq!(
        compacted["result"]["compacted"],
        json!(false),
        "{compacted}"
    );
    assert!(compacted["result"].get("accepted").is_none(), "{compacted}");

    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn compact_runs_in_the_turn_and_refuses_a_goal_resume() {
    let root = tempfile::tempdir().unwrap();
    let mut summary = reply("summary facts");
    summary.delay_ms = 2_000;
    let config = config(
        root.path(),
        script(
            root.path(),
            vec![
                reply("first reply"),
                reply("second reply"),
                summary,
                reply("third reply"),
            ],
        ),
        true,
    );
    let app = open(&config).await;
    let goals = spore_harness::goals::Goals::new(app.config.state_dir.clone());
    goals
        .start("finish the item", Default::default(), None)
        .unwrap();
    goals.pause().unwrap();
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
    prompt(&mut write, &mut lines, "one", "first").await;
    prompt(&mut write, &mut lines, "two", "second").await;

    let (accepted, _) = response(&mut write, &mut lines, "compact", "compact", json!(null)).await;
    // No `accepted` reply arrives, because the summary runs inside the command.
    assert_eq!(accepted["result"]["compacted"], json!(true), "{accepted}");

    // Resume must refuse before changing the goal: compaction completion does
    // not schedule a goal turn, so re-arming here would leave it idle.
    let (resumed, _) = response(&mut write, &mut lines, "resume", "goal_resume", json!(null)).await;
    assert_eq!(resumed["error"]["code"], -32000, "{resumed}");
    assert_eq!(
        goals.load().unwrap().unwrap().status,
        spore_harness::goals::Status::Paused
    );

    // E3: the inline summary finished before the command returned, so no turn
    // waits and no second compaction can start.
    let (state, _) = response(&mut write, &mut lines, "state", "state", json!(null)).await;
    assert_eq!(state["result"]["compacting"], false, "{state}");
    assert_eq!(state["result"]["active_turn"], Value::Null, "{state}");

    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_message_sent_during_compaction_is_kept_in_the_committed_context() {
    let root = tempfile::tempdir().unwrap();
    let mut summary = reply("summary facts");
    summary.delay_ms = 500;
    let config = config(
        root.path(),
        script(
            root.path(),
            vec![
                reply("first reply"),
                reply("second reply"),
                summary,
                reply("third reply"),
            ],
        ),
        false,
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
    response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    prompt(&mut write, &mut lines, "one", "first").await;
    prompt(&mut write, &mut lines, "two", "second").await;

    let request = json!({"jsonrpc":"2.0","id":"compact","method":"compact","params":null});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let value = next(&mut lines).await;
        if value["params"]["event"] == "context_compaction"
            && value["params"]["data"]["active"] == true
        {
            break;
        }
    }

    let (accepted, notifications) = response(
        &mut write,
        &mut lines,
        "three",
        "prompt",
        json!({"text":"third"}),
    )
    .await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    let mut finished = notifications
        .iter()
        .any(|value| value["params"]["event"] == "turn_finished");
    let mut compact_early = notifications
        .iter()
        .find(|value| value["id"] == "compact")
        .cloned();
    while !finished {
        let value = next(&mut lines).await;
        if value["params"]["event"] == "turn_finished" {
            finished = true;
        }
        if value["id"] == "compact" {
            compact_early = Some(value);
        }
    }
    assert!(
        compact_early.is_none(),
        "compaction answered before the new turn finished: {compact_early:?}"
    );
    let compacted = loop {
        let value = next(&mut lines).await;
        if value["id"] == "compact" {
            break value;
        }
    };
    assert_eq!(compacted["result"]["compacted"], true, "{compacted}");

    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();

    let mut resumed = Application::open(config, std::env::current_exe().unwrap(), Some(&session))
        .await
        .unwrap();
    let snapshot = resumed.snapshot();
    let messages = snapshot["messages"].as_array().unwrap();
    let added = messages
        .iter()
        .position(|message| message["role"] == "user" && message["text"] == "third")
        .unwrap_or_else(|| panic!("new message missing after compaction: {snapshot}"));
    assert_eq!(messages[0]["role"], "assistant", "{snapshot}");
    assert!(added > 0, "{snapshot}");
    assert!(
        messages[added + 1..]
            .iter()
            .any(|message| message["role"] == "assistant")
    );
    assert_eq!(
        resumed
            .display_records()
            .iter()
            .filter(|record| record["type"] == "context_checkpoint")
            .count(),
        1
    );
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_returns_while_the_compaction_summary_is_running() {
    let root = tempfile::tempdir().unwrap();
    let mut summary = reply("summary facts");
    summary.delay_ms = 1_000;
    let config = config(
        root.path(),
        script(
            root.path(),
            vec![reply("first reply"), reply("second reply"), summary],
        ),
        false,
    );
    let app = open(&config).await;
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
    prompt(&mut write, &mut lines, "one", "first").await;
    prompt(&mut write, &mut lines, "two", "second").await;

    let request = json!({"jsonrpc":"2.0","id":"compact","method":"compact","params":null});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let value = next(&mut lines).await;
        if value["params"]["event"] == "context_compaction"
            && value["params"]["data"]["active"] == true
            && value["params"]["data"]["stage"] == "summarizing"
        {
            break;
        }
    }

    // Scrolling and settings stay usable while the summary runs.
    for (id, method, params) in [
        (
            "page",
            "read_interaction",
            json!({"index":null,"direction":0,"offset":0,"tail":true}),
        ),
        ("settings", "get_settings", json!(null)),
    ] {
        let (read, _) = response(&mut write, &mut lines, id, method, params).await;
        assert!(read.get("error").is_none(), "{read}");
    }

    let started = std::time::Instant::now();
    let (cancelled, _) = tokio::time::timeout(
        std::time::Duration::from_millis(400),
        response(&mut write, &mut lines, "cancel", "cancel", json!(null)),
    )
    .await
    .expect("cancel waited for the summary request");
    assert_eq!(cancelled["result"]["requested"], true, "{cancelled}");
    assert!(started.elapsed() < std::time::Duration::from_millis(400));

    let mut after_cancel = Vec::new();
    let compacted = loop {
        let value = next(&mut lines).await;
        if value["id"] == "compact" {
            break value;
        }
        after_cancel.push(value);
    };
    assert!(compacted.get("error").is_some(), "{compacted}");
    assert_eq!(
        compaction_stages(&after_cancel, None),
        [(false, "complete".to_owned())],
        "{after_cancel:?}"
    );
    assert!(reports(&after_cancel).is_empty(), "{after_cancel:?}");
    let (state, _) = response(&mut write, &mut lines, "state", "state", json!(null)).await;
    assert_eq!(state["result"]["compacting"], false, "{state}");

    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn shutdown_during_compaction_leaves_a_valid_journal() {
    let root = tempfile::tempdir().unwrap();
    let mut summary = reply("summary facts");
    summary.delay_ms = 30_000;
    let config = config(
        root.path(),
        script(
            root.path(),
            vec![reply("first reply"), reply("second reply"), summary],
        ),
        false,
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
    response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    prompt(&mut write, &mut lines, "one", "first").await;
    prompt(&mut write, &mut lines, "two", "second").await;
    let request = json!({"jsonrpc":"2.0","id":"compact","method":"compact","params":null});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let value = next(&mut lines).await;
        if value["params"]["event"] == "context_compaction"
            && value["params"]["data"]["active"] == true
        {
            break;
        }
    }

    write.shutdown().await.unwrap();
    // Keep the output drained so that the server can finish.
    let drain = tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    tokio::time::timeout(std::time::Duration::from_secs(10), server)
        .await
        .expect("shutdown waited for the summary request")
        .unwrap()
        .unwrap();
    drain.abort();

    let mut resumed = Application::open(config, std::env::current_exe().unwrap(), Some(&session))
        .await
        .unwrap();
    let records = resumed.display_records();
    assert!(
        records
            .iter()
            .all(|record| record["type"] != "context_checkpoint")
    );
    let snapshot = resumed.snapshot();
    assert_eq!(
        snapshot["messages"].as_array().unwrap().len(),
        4,
        "{snapshot}"
    );
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn slim_manual_compaction_reports_each_summary_request_and_one_report() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let script = script(
        root.path(),
        vec![
            reply_with_usage("history summary", 30, 6, 2),
            reply_with_usage("turn summary", 20, 4, 1),
        ],
    );
    let mut call = Message::assistant_text("working");
    call.tool_calls.push(ToolCall {
        id: "call-1".into(),
        name: "fixture".into(),
        arguments: json!({}),
    });
    write_session(
        &state,
        "slim-progress",
        &work,
        &[
            json!({"type":"message","message":Message::user("old question")}),
            json!({"type":"message","message":Message::assistant_text("old answer")}),
            json!({"type":"message","message":Message::user("current question")}),
            json!({"type":"message","message":call}),
            json!({
                "type":"tool_outcome",
                "id":"call-1",
                "message":Message::tool("call-1", "x".repeat(4_000), false)
            }),
        ],
    );
    let config = Config {
        workspace: work,
        state_dir: state,
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        agent_backend: Composition {
            preset: Source::Pi,
            ..Default::default()
        },
        compact_keep_recent_tokens: 10,
        ..Default::default()
    };
    let app = Application::open(
        config,
        std::env::current_exe().unwrap(),
        Some("slim-progress"),
    )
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
    let (initialized, _) = response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert!(initialized.get("error").is_none());
    let (compacted, events) =
        response(&mut write, &mut lines, "compact", "compact", json!(null)).await;
    assert_eq!(compacted["result"]["projected"], true, "{compacted}");
    assert_eq!(
        compaction_stages(&events, None),
        [
            (true, "preparing".to_owned()),
            (true, "summarizing request 1 of 2".to_owned()),
            (true, "summarizing request 2 of 2".to_owned()),
            (true, "applying summary".to_owned()),
            (false, "complete".to_owned()),
        ],
        "{events:?}"
    );
    let report_events = reports(&events);
    assert_eq!(report_events.len(), 1, "{events:?}");
    let report = &report_events[0]["params"]["data"];
    assert_eq!(report["input_tokens"], 50);
    assert_eq!(report["output_tokens"], 10);
    assert_eq!(report["cache_read_tokens"], 3);
    assert!(report["elapsed_ms"].is_u64(), "{report}");
    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn manual_and_automatic_compaction_keep_separate_progress_sequences() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut manual = reply_with_usage("manual summary", 50, 10, 0);
    manual.delay_ms = 400;
    let script = script(
        root.path(),
        vec![
            manual,
            reply_with_usage("automatic summary", 40, 8, 0),
            reply_with_usage("third answer", 10, 5, 0),
        ],
    );
    write_session(
        &state,
        "interleaved",
        &work,
        &[
            json!({"type":"message","message":Message::user("first question")}),
            json!({"type":"message","message":Message::assistant_text("first answer")}),
            json!({"type":"message","message":Message::user("second question")}),
            json!({"type":"message","message":Message::assistant_text("second answer")}),
        ],
    );
    let config = Config {
        workspace: work,
        state_dir: state,
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        compact_after_tokens: 1,
        compact_reserve_tokens: 0,
        ..Default::default()
    };
    let app = Application::open(
        config,
        std::env::current_exe().unwrap(),
        Some("interleaved"),
    )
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
    let (initialized, _) = response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert!(initialized.get("error").is_none());

    let compact_request = json!({"jsonrpc":"2.0","id":"compact","method":"compact","params":null});
    write
        .write_all(format!("{compact_request}\n").as_bytes())
        .await
        .unwrap();
    let mut notifications = Vec::new();
    loop {
        let value = next(&mut lines).await;
        let manual_progress = value["params"]["event"] == "context_compaction"
            && value["params"]["turn_id"].is_null()
            && value["params"]["data"]["active"] == true
            && value["params"]["data"]["stage"] == "summarizing";
        notifications.push(value);
        if manual_progress {
            break;
        }
    }
    // Let the manual summary request take the delayed script step first.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let prompt_request = json!({
        "jsonrpc":"2.0",
        "id":"third",
        "method":"prompt",
        "params":{"text":"third question"}
    });
    write
        .write_all(format!("{prompt_request}\n").as_bytes())
        .await
        .unwrap();
    let mut prompt_reply = None;
    let mut compact_reply = None;
    let mut turn_finished = false;
    for _ in 0..100 {
        let value = next(&mut lines).await;
        if value["id"] == "third" {
            prompt_reply = Some(value);
        } else if value["id"] == "compact" {
            compact_reply = Some(value);
        } else {
            if value["params"]["event"] == "turn_finished" {
                turn_finished = true;
            }
            notifications.push(value);
        }
        if prompt_reply.is_some() && compact_reply.is_some() && turn_finished {
            break;
        }
    }
    let prompt_reply = prompt_reply.expect("prompt reply");
    assert_eq!(prompt_reply["result"]["accepted"], true, "{prompt_reply}");
    let turn_id = prompt_reply["result"]["turn_id"].as_str().unwrap();
    assert!(turn_finished, "{notifications:?}");
    let compact_reply = compact_reply.expect("compaction reply");
    // The automatic checkpoint changes the context first, so the manual
    // summary is discarded as stale and keeps its billed usage.
    assert_eq!(
        compact_reply["error"]["message"],
        json!(
            "agent stopped: context changed while compaction was running; the summary was discarded"
        ),
        "{compact_reply}"
    );

    let manual_stages = compaction_stages(&notifications, None);
    assert_eq!(
        manual_stages,
        [
            (true, "preparing".to_owned()),
            (true, "summarizing".to_owned()),
            (true, "applying summary".to_owned()),
            (false, "complete".to_owned()),
        ],
        "{notifications:?}"
    );
    let automatic_stages = compaction_stages(&notifications, Some(turn_id));
    assert_eq!(
        automatic_stages,
        [
            (true, "preparing".to_owned()),
            (true, "applying summary".to_owned()),
            (false, "checkpoint ready".to_owned()),
        ],
        "{notifications:?}"
    );
    let (state, _) = response(&mut write, &mut lines, "state", "state", json!(null)).await;
    assert_eq!(state["result"]["compacting"], false, "{state}");
    assert_eq!(state["result"]["active_turn"], Value::Null, "{state}");

    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

/// Start a delayed manual compaction after two completed interactions.
async fn start_delayed_compaction(
    root: &std::path::Path,
    delay_ms: u64,
) -> (
    Config,
    tokio::io::WriteHalf<tokio::io::DuplexStream>,
    tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    tokio::task::JoinHandle<std::io::Result<Option<String>>>,
    String,
) {
    let mut summary = reply("summary facts");
    summary.delay_ms = delay_ms;
    let config = config(
        root,
        script(
            root,
            vec![reply("first reply"), reply("second reply"), summary],
        ),
        false,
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
    response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    prompt(&mut write, &mut lines, "one", "first").await;
    prompt(&mut write, &mut lines, "two", "second").await;
    let request = json!({"jsonrpc":"2.0","id":"compact","method":"compact","params":null});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let value = next(&mut lines).await;
        if value["params"]["event"] == "context_compaction"
            && value["params"]["data"]["active"] == true
            && value["params"]["data"]["stage"] == "summarizing"
        {
            break;
        }
    }
    (config, write, lines, server, session)
}

async fn finish_compaction(
    lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
) -> Value {
    loop {
        let value = next(lines).await;
        if value["id"] == "compact" {
            return value;
        }
    }
}

#[tokio::test]
async fn read_only_commands_work_during_compaction() {
    let root = tempfile::tempdir().unwrap();
    let (config, mut write, mut lines, server, session) =
        start_delayed_compaction(root.path(), 2_000).await;
    let (before, _) = response(&mut write, &mut lines, "before", "state", json!(null)).await;
    let before = before["result"].clone();
    let cases = [
        ("list-sessions", "list_sessions", Value::Null, "sessions"),
        (
            "session-tree",
            "session_tree",
            json!({"session":session}),
            "branches",
        ),
        (
            "list-trash",
            "list_session_trash",
            Value::Null,
            "sessions",
        ),
        ("list-models", "list_models", Value::Null, "models"),
        ("list-accounts", "list_accounts", json!({}), "accounts"),
        (
            "permissions",
            "permission_list",
            Value::Null,
            "permissions",
        ),
        (
            "api-proxy",
            "api_proxy",
            json!({"action":"status"}),
            "enabled",
        ),
        ("settings", "get_settings", Value::Null, "entries"),
        ("usage", "usage", Value::Null, "accounts"),
        ("stats", "stats", Value::Null, "records"),
    ];
    for (id, method, params, key) in cases {
        let (reply, _) = response(&mut write, &mut lines, id, method, params).await;
        assert!(reply.get("error").is_none(), "{method}: {reply}");
        assert!(
            reply["result"].get(key).is_some(),
            "{method} missing {key}: {reply}"
        );
    }
    let (after, _) = response(&mut write, &mut lines, "after", "state", json!(null)).await;
    assert_eq!(after["result"], before, "read-only commands changed state");
    let (cancelled, _) = response(&mut write, &mut lines, "cancel", "cancel", json!(null)).await;
    assert_eq!(cancelled["result"]["requested"], true, "{cancelled}");
    finish_compaction(&mut lines).await;
    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
    let _ = config;
}

#[tokio::test]
async fn queued_writes_apply_after_compaction_in_request_order() {
    let root = tempfile::tempdir().unwrap();
    let (config, mut write, mut lines, server, session) =
        start_delayed_compaction(root.path(), 700).await;
    let (settings, _) = response(&mut write, &mut lines, "settings", "get_settings", json!(null)).await;
    let revision = settings["result"]["revision"].clone();
    let (initial, _) = response(&mut write, &mut lines, "initial", "state", json!(null)).await;
    let page = initial["result"]["page"]["prompt_id"].as_u64().unwrap();
    let approval_before = initial["result"]["approval_policy"].clone();

    let (favorite, _) = response(
        &mut write,
        &mut lines,
        "favorite",
        "set_favorite",
        json!({"session":session,"prompt_id":page,"favorite":true}),
    )
    .await;
    assert_eq!(favorite["result"]["queued"], true, "{favorite}");
    assert_eq!(favorite["result"]["deferred"], true, "{favorite}");
    let (strict, _) = response(
        &mut write,
        &mut lines,
        "approval",
        "set_approval_policy",
        json!({"mode":"strict"}),
    )
    .await;
    assert_eq!(strict["result"]["queued"], true, "{strict}");
    let (goal, _) = response(
        &mut write,
        &mut lines,
        "goal",
        "goal_set",
        json!({"objective":"queued goal"}),
    )
    .await;
    assert_eq!(goal["result"]["queued"], true, "{goal}");
    let (paused, _) = response(&mut write, &mut lines, "pause", "goal_pause", json!(null)).await;
    assert_eq!(paused["result"]["queued"], true, "{paused}");

    let (during, _) = response(&mut write, &mut lines, "during", "state", json!(null)).await;
    assert_eq!(during["result"]["approval_policy"], approval_before, "{during}");
    assert_eq!(during["result"]["page"]["favorite"], false, "{during}");
    let (during_goal, _) = response(&mut write, &mut lines, "goal-state", "goal_status", json!(null)).await;
    assert_ne!(
        during_goal["result"]["objective"],
        json!("queued goal"),
        "{during_goal}"
    );

    let compacted = finish_compaction(&mut lines).await;
    assert!(compacted.get("error").is_none(), "{compacted}");
    // The loop applies queued writes before it reads the next request.
    let (after, _) = response(&mut write, &mut lines, "after", "state", json!(null)).await;
    assert_eq!(after["result"]["approval_policy"], "strict", "{after}");
    assert_eq!(after["result"]["page"]["favorite"], true, "{after}");
    let (after_goal, _) = response(&mut write, &mut lines, "goal-after", "goal_status", json!(null)).await;
    assert_eq!(after_goal["result"]["objective"], "queued goal", "{after_goal}");
    assert_eq!(after_goal["result"]["status"], "paused", "{after_goal}");
    // The queued settings queue did not restart compaction.
    let (idle, _) = response(&mut write, &mut lines, "idle", "state", json!(null)).await;
    assert_eq!(idle["result"]["compacting"], false, "{idle}");
    assert_eq!(idle["result"]["active_turn"], Value::Null, "{idle}");
    let _ = (config, revision);
    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn session_changes_are_blocked_during_compaction_and_retry_after() {
    let root = tempfile::tempdir().unwrap();
    let (_config, mut write, mut lines, server, session) =
        start_delayed_compaction(root.path(), 1_500).await;
    for (id, method, params) in [
        ("new", "new_session", json!(null)),
        ("resume", "resume", json!({"session":session})),
        (
            "branch",
            "branch_session",
            json!({"session":session,"page":1}),
        ),
        ("rewind", "rewind_session", json!({"session":session,"page":1})),
        (
            "delete",
            "delete_session",
            json!({"session":session}),
        ),
        (
            "restore",
            "restore_session",
            json!({"session":session}),
        ),
    ] {
        let (reply, _) = response(&mut write, &mut lines, id, method, params).await;
        assert_eq!(reply["error"]["code"], -32000, "{method}: {reply}");
        let message = reply["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("compaction") && message.contains("session"),
            "{method}: {message}"
        );
    }
    let (state, _) = response(&mut write, &mut lines, "state", "state", json!(null)).await;
    assert_eq!(state["result"]["session"], json!(session));
    let (cancelled, _) = response(&mut write, &mut lines, "cancel", "cancel", json!(null)).await;
    assert_eq!(cancelled["result"]["requested"], true, "{cancelled}");
    finish_compaction(&mut lines).await;
    let (resumed, _) = response(
        &mut write,
        &mut lines,
        "resume-after",
        "resume",
        json!({"session":session}),
    )
    .await;
    assert!(resumed.get("error").is_none(), "{resumed}");
    let (fresh, _) = response(&mut write, &mut lines, "new-after", "new_session", json!(null)).await;
    assert!(fresh.get("error").is_none(), "{fresh}");
    let fresh_session = fresh["result"]["session"].as_str().unwrap().to_owned();
    let (deleted, _) = response(
        &mut write,
        &mut lines,
        "delete-after",
        "delete_session",
        json!({"session":fresh_session}),
    )
    .await;
    assert!(deleted.get("error").is_none(), "{deleted}");
    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn cancelled_compaction_still_applies_queued_writes_once() {
    let root = tempfile::tempdir().unwrap();
    let (_config, mut write, mut lines, server, _session) =
        start_delayed_compaction(root.path(), 2_000).await;
    let (strict, _) = response(
        &mut write,
        &mut lines,
        "strict",
        "set_approval_policy",
        json!({"mode":"strict"}),
    )
    .await;
    assert_eq!(strict["result"]["queued"], true, "{strict}");
    let (off, _) = response(
        &mut write,
        &mut lines,
        "off",
        "set_approval_policy",
        json!({"mode":"off"}),
    )
    .await;
    assert_eq!(off["result"]["queued"], true, "{off}");
    let (cancelled, _) = response(&mut write, &mut lines, "cancel", "cancel", json!(null)).await;
    assert_eq!(cancelled["result"]["requested"], true, "{cancelled}");
    let compacted = finish_compaction(&mut lines).await;
    assert!(compacted.get("error").is_some(), "{compacted}");
    let (state, _) = response(&mut write, &mut lines, "state", "state", json!(null)).await;
    assert_eq!(state["result"]["approval_policy"], "off", "{state}");
    assert_eq!(state["result"]["compacting"], false, "{state}");
    assert_eq!(state["result"]["active_turn"], Value::Null, "{state}");
    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn settings_queued_during_an_overlapping_interaction_apply_after_it() {
    let root = tempfile::tempdir().unwrap();
    let mut summary = reply("summary facts");
    summary.delay_ms = 800;
    let mut third = reply("third answer");
    third.delay_ms = 400;
    let config = config(
        root.path(),
        script(
            root.path(),
            vec![reply("first reply"), reply("second reply"), summary, third],
        ),
        false,
    );
    let app = open(&config).await;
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
    prompt(&mut write, &mut lines, "one", "first").await;
    prompt(&mut write, &mut lines, "two", "second").await;
    let (settings, _) = response(&mut write, &mut lines, "settings", "get_settings", json!(null)).await;
    let revision = settings["result"]["revision"].clone();

    let request = json!({"jsonrpc":"2.0","id":"compact","method":"compact","params":null});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let value = next(&mut lines).await;
        if value["params"]["event"] == "context_compaction"
            && value["params"]["data"]["stage"] == "summarizing"
        {
            break;
        }
    }
    let (accepted, _) =
        response(&mut write, &mut lines, "third", "prompt", json!({"text":"third question"})).await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    let (queued, _) = response(
        &mut write,
        &mut lines,
        "apply",
        "apply_settings",
        json!({"revision": revision, "changes": {"mode": "ask"}}),
    )
    .await;
    assert_eq!(queued["result"]["deferred"], true, "{queued}");
    assert_eq!(queued["result"]["queued"], true, "{queued}");
    let (during, _) = response(&mut write, &mut lines, "during", "state", json!(null)).await;
    assert_eq!(during["result"]["mode"], "act", "{during}");

    let mut compact_reply = None;
    let mut turn_finished = false;
    while compact_reply.is_none() || !turn_finished {
        let value = next(&mut lines).await;
        let finished = value["params"]["event"] == "turn_finished";
        if value["id"] == "compact" {
            compact_reply = Some(value);
        }
        if finished {
            turn_finished = true;
        }
    }
    assert!(compact_reply.unwrap().get("error").is_none());
    let (after, _) = response(&mut write, &mut lines, "after", "state", json!(null)).await;
    assert_eq!(after["result"]["mode"], "ask", "{after}");
    assert_eq!(after["result"]["compacting"], false, "{after}");
    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}
