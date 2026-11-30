use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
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
                reply("summary facts"),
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
    let activity: Vec<bool> = events
        .iter()
        .filter(|event| event["params"]["event"] == "context_compaction")
        .map(|event| event["params"]["data"]["active"].as_bool().unwrap())
        .collect();
    assert_eq!(activity, [true, false]);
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
                "compact_background": true,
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
        ("compact_background", json!(true)),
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
    assert_eq!(
        compacted["result"],
        json!({"accepted":true,"compacting":true}),
        "{compacted}"
    );
    for _ in 0..50 {
        let (state, _) = response(&mut write, &mut lines, "state", "state", json!(null)).await;
        if state["result"]["compacting"] == false {
            break;
        }
        tokio::task::yield_now().await;
    }

    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn background_compact_accepts_rejects_commands_until_completion_then_allows_prompt() {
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
    assert_eq!(
        accepted["result"],
        json!({"accepted":true,"compacting":true}),
        "{accepted}"
    );

    // Resume must refuse before changing the goal: compaction completion does
    // not schedule a goal turn, so re-arming here would leave it idle.
    let (resumed, _) = response(&mut write, &mut lines, "resume", "goal_resume", json!(null)).await;
    assert_eq!(resumed["error"]["code"], -32000, "{resumed}");
    assert_eq!(
        goals.load().unwrap().unwrap().status,
        spore_harness::goals::Status::Paused
    );

    // Prompts submitted during background compaction are queued, not rejected.
    write
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":"queued","method":"prompt","params":{"text":"third"}})
            )
            .as_bytes(),
        )
        .await
        .unwrap();

    let (state, _) = response(&mut write, &mut lines, "state", "state", json!(null)).await;
    assert_eq!(state["result"]["compacting"], true, "{state}");
    assert_eq!(state["result"]["active_turn"], Value::Null, "{state}");

    // Only one turn may wait for the same compaction.
    let (blocked, _) = response(
        &mut write,
        &mut lines,
        "blocked",
        "prompt",
        json!({"text":"fourth"}),
    )
    .await;
    assert_eq!(blocked["error"]["code"], -32000, "{blocked}");
    assert!(
        blocked["error"]["message"]
            .as_str()
            .unwrap()
            .contains("a turn is already waiting for compaction"),
        "{blocked}"
    );

    // The queued prompt is accepted once compaction finishes.
    let accepted = loop {
        let value = next(&mut lines).await;
        if value["id"] == "queued" {
            break value;
        }
    };
    assert!(accepted.get("error").is_none(), "{accepted}");
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    assert!(
        accepted["result"]["turn_id"].as_str().is_some(),
        "{accepted}"
    );

    loop {
        let event = next(&mut lines).await;
        if event["params"]["event"] == "turn_finished" {
            let finished = &event["params"]["data"];
            assert_eq!(finished["text"], "third reply", "{finished}");
            assert_eq!(finished["status"], "completed", "{finished}");
            break;
        }
    }

    let (state, _) = response(&mut write, &mut lines, "state-after", "state", json!(null)).await;
    assert_eq!(state["result"]["compacting"], false, "{state}");
    assert_eq!(state["result"]["active_turn"], Value::Null, "{state}");

    write.shutdown().await.unwrap();
    server.await.unwrap().unwrap();
}
