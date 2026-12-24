//! A goal keeps its own turns alive until it reports an outcome.
//!
//! The turn ending is not the goal ending: without a terminal marker the server
//! starts the next goal turn by itself, and the marker decides how it ends.

use serde_json::{Value, json};
use spore_harness::goals::{Budget, Goals, Status};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;
type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;
type Server = tokio::task::JoinHandle<Result<Option<String>, std::io::Error>>;

/// Idle window for deciding that no further event is coming.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(300);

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

fn fail(message: &str) -> spore_models::scripted::Step {
    spore_models::scripted::Step {
        error: Some(message.into()),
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
) -> Value {
    let request = match params {
        Value::Null => json!({"jsonrpc":"2.0","id":id,"method":method}),
        params => json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
    };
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

/// Open a server with an active goal and one accepted prompt.
async fn open(
    root: &std::path::Path,
    steps: Vec<spore_models::scripted::Step>,
    budget: Budget,
) -> (Writer, Lines, Goals, Server) {
    let (write, lines, goals, server) = open_idle(root, steps, budget).await;
    let mut write = write;
    let mut lines = lines;
    prompt(&mut write, &mut lines, "start the goal").await;
    (write, lines, goals, server)
}

/// Open the server with an active goal and no prompt sent yet.
async fn open_idle(
    root: &std::path::Path,
    steps: Vec<spore_models::scripted::Step>,
    budget: Budget,
) -> (Writer, Lines, Goals, Server) {
    let config = config(root, script(root, steps));
    std::fs::create_dir_all(&config.state_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The host refuses a state directory anyone else can read.
        std::fs::set_permissions(&config.state_dir, std::fs::Permissions::from_mode(0o700))
            .unwrap();
    }
    std::fs::create_dir_all(&config.workspace).unwrap();
    let app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    // `open` may relocate the state directory, so start the goal where the
    // server will look for it.
    let goals = Goals::for_session(app.config.state_dir.clone(), app.session_id()).unwrap();
    goals.start("finish the item", budget, None).unwrap();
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
    let initialized = response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert!(initialized.get("error").is_none(), "{initialized}");
    (write, lines, goals, server)
}

async fn prompt(write: &mut Writer, lines: &mut Lines, text: &str) {
    let accepted = response(write, lines, "turn", "prompt", json!({"text":text})).await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
}

/// Read events until `turns` turns have finished and the stream goes quiet, so
/// notices the server sends after a turn are collected too. Returns the
/// finished turn payloads, the notices, and how many turns started.
async fn until_settled(
    lines: &mut Lines,
    turns: usize,
) -> (Vec<Value>, Vec<String>, usize, Vec<Value>) {
    let mut finished = vec![];
    let mut notices = vec![];
    let mut started = 0;
    let mut pages = vec![];
    let mut seen = 0;
    while finished.len() < turns {
        let event = match tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
            .await
        {
            Ok(Ok(Some(line))) => serde_json::from_str::<Value>(&line).unwrap(),
            other => panic!("stalled after {started} turns and {seen} events; {other:?}"),
        };
        seen += 1;
        collect(event, &mut finished, &mut notices, &mut started, &mut pages);
    }
    // A goal that keeps going starts its next turn immediately, so an idle
    // window is enough to tell "nothing more is coming" from "it moved on".
    loop {
        match tokio::time::timeout(SETTLE, lines.next_line()).await {
            Err(_) => break,
            Ok(Ok(Some(line))) => {
                collect(
                    serde_json::from_str::<Value>(&line).unwrap(),
                    &mut finished,
                    &mut notices,
                    &mut started,
                    &mut pages,
                );
            }
            Ok(_) => break,
        }
    }
    (finished, notices, started, pages)
}

fn collect(
    event: Value,
    finished: &mut Vec<Value>,
    notices: &mut Vec<String>,
    started: &mut usize,
    pages: &mut Vec<Value>,
) {
    match event["params"]["event"].as_str() {
        Some("turn_started") => *started += 1,
        Some("page_state") => pages.push(event["params"]["data"].clone()),
        Some("turn_finished") => finished.push(event["params"]["data"].clone()),
        Some("notice") => notices.push(
            event["params"]["data"]["message"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        ),
        _ => {}
    }
}

#[tokio::test]
async fn an_idle_server_starts_an_active_goal_by_itself() {
    let root = tempfile::tempdir().unwrap();
    let (_write, mut lines, _goals, _server) = open_idle(
        root.path(),
        vec![reply(
            "Still working.\nGOAL_COMPLETE: the goal ran from an idle server",
        )],
        Budget::default(),
    )
    .await;

    // No prompt is sent. The goal is active and no turn is running, so the
    // server must start the continuation turn on its own.
    let (finished, notices, started, _pages) = until_settled(&mut lines, 1).await;
    assert_eq!(started, 1, "the idle server starts the goal turn");
    assert_eq!(finished[0]["status"], "completed", "{}", finished[0]);
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("Goal continued automatically")),
        "{notices:?}"
    );
    assert!(
        finished[0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("GOAL_COMPLETE"),
        "{}",
        finished[0]
    );
}

#[tokio::test]
async fn an_unfinished_goal_starts_its_next_turn_by_itself() {
    let root = tempfile::tempdir().unwrap();
    let (_write, mut lines, goals, server) = open(
        root.path(),
        vec![
            reply("Worked on the first part."),
            reply("All of it is done.\nGOAL_COMPLETE: the item is finished"),
            reply("This turn must never start."),
        ],
        Budget::default(),
    )
    .await;

    // The first turn ends without a marker; the goal turn after it starts on
    // its own and ends with the completion marker.
    let (finished, notices, started, _pages) = until_settled(&mut lines, 2).await;
    assert_eq!(started, 2, "the finished turn is followed by another one");
    for data in &finished {
        assert_eq!(data["status"], "completed", "{data}");
    }
    assert!(
        finished[1]["text"]
            .as_str()
            .unwrap()
            .contains("GOAL_COMPLETE"),
        "{}",
        finished[1]
    );
    assert!(
        notices
            .iter()
            .any(|notice| notice == "Goal complete: the item is finished"),
        "{notices:?}"
    );
    assert_eq!(goals.load().unwrap().unwrap().status, Status::Completed);
    assert_eq!(started, 2, "a completed goal starts nothing else");
    assert!(!server.is_finished(), "the server keeps serving");
}

#[tokio::test]
async fn a_context_checkpoint_continues_without_stopping_the_goal() {
    let root = tempfile::tempdir().unwrap();
    let (_write, mut lines, goals, _server) = open(
        root.path(),
        vec![
            reply("Context pressure: saved coverage and the next batch in a durable checkpoint."),
            reply("Resumed the checkpoint and finished.\nGOAL_COMPLETE: review report"),
            reply("This turn must never start."),
        ],
        Budget::default(),
    )
    .await;

    let (finished, notices, started, _pages) = until_settled(&mut lines, 2).await;
    assert_eq!(started, 2);
    assert_eq!(finished.len(), 2);
    assert!(finished.iter().all(|turn| turn["status"] == "completed"));
    assert!(
        notices
            .iter()
            .all(|notice| !notice.contains("Goal blocked"))
    );
    let goal = goals.load().unwrap().unwrap();
    assert_eq!(goal.status, Status::Completed);
    assert_eq!(
        goal.turns, 1,
        "the checkpoint turn counts toward the goal budget"
    );
    assert_eq!(goal.outputs, vec!["review report".to_owned()]);
}

#[tokio::test]
async fn a_user_requested_pause_returns_the_answer_without_another_goal_turn() {
    let root = tempfile::tempdir().unwrap();
    let (_write, mut lines, goals, _server) = open(
        root.path(),
        vec![reply("Here is the requested summary.\nGOAL_PAUSED: user requested a stop after this iteration"),
             reply("This turn must never start.")],
        Budget::default(),
    ).await;
    let (finished, notices, started, _pages) = until_settled(&mut lines, 1).await;
    assert_eq!(started, 1);
    assert_eq!(finished[0]["status"], "completed");
    assert!(
        finished[0]["text"]
            .as_str()
            .unwrap()
            .contains("requested summary")
    );
    assert!(notices.iter().any(|notice| notice.contains("Goal paused")));
    assert_eq!(goals.load().unwrap().unwrap().status, Status::Paused);
    assert_eq!(goals.resume().unwrap().status, Status::Active);
}

#[tokio::test]
async fn a_failed_goal_turn_pauses_instead_of_retrying() {
    let root = tempfile::tempdir().unwrap();
    // The agent retries a provider error once, so one failing step is what a
    // failed turn looks like.
    let (_write, mut lines, goals, _server) = open(
        root.path(),
        vec![fail("the provider refused")],
        Budget::default(),
    )
    .await;

    let (finished, notices, started, _pages) = until_settled(&mut lines, 1).await;
    assert_eq!(started, 1, "a failed turn is not retried by the goal");
    assert_eq!(finished[0]["status"], "failed", "{}", finished[0]);
    assert!(
        notices.iter().any(|notice| notice.contains("Goal paused")),
        "{notices:?}"
    );
    let goal = goals.load().unwrap().unwrap();
    assert_eq!(goal.status, Status::Paused);
    assert_eq!(goal.turns, 0, "a failed turn is not counted");
}

#[tokio::test]
async fn a_blocking_turn_stops_the_goal() {
    let root = tempfile::tempdir().unwrap();
    let (_write, mut lines, goals, _server) = open(
        root.path(),
        vec![reply(
            "I cannot reach the provider.\nGOAL_BLOCKED: no credentials",
        )],
        Budget::default(),
    )
    .await;

    let (finished, notices, started, _pages) = until_settled(&mut lines, 1).await;
    assert_eq!(started, 1, "a blocked goal starts nothing else");
    assert_eq!(finished[0]["status"], "completed", "{}", finished[0]);
    assert!(
        notices
            .iter()
            .any(|notice| notice == "Goal blocked: no credentials"),
        "{notices:?}"
    );
    let goal = goals.load().unwrap().unwrap();
    assert_eq!(goal.status, Status::Stopped);
    assert_eq!(
        goal.stop_reason.as_deref(),
        Some("no credentials"),
        "{goal:?}"
    );
}

#[tokio::test]
async fn a_resumed_goal_starts_its_next_turn() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, goals, _server) = open_idle(
        root.path(),
        vec![reply(
            "Finished after resuming.\nGOAL_COMPLETE: the item is finished",
        )],
        Budget::default(),
    )
    .await;
    goals.pause().unwrap();
    assert_eq!(goals.load().unwrap().unwrap().status, Status::Paused);

    let resumed = response(&mut write, &mut lines, "resume", "goal_resume", Value::Null).await;
    assert!(resumed.get("error").is_none(), "{resumed}");
    assert_eq!(resumed["result"]["status"], "active", "{resumed}");

    // Resuming re-arms the goal, so the host takes the next turn itself
    // instead of waiting for the user to retype the objective.
    let (finished, notices, started, _pages) = until_settled(&mut lines, 1).await;
    assert_eq!(started, 1, "resume starts exactly one turn");
    assert_eq!(finished[0]["status"], "completed", "{}", finished[0]);
    assert!(
        notices
            .iter()
            .any(|notice| notice == "Goal complete: the item is finished"),
        "{notices:?}"
    );
    assert_eq!(goals.load().unwrap().unwrap().status, Status::Completed);
    assert_continue_message(&mut write, &mut lines).await;

    let completed = response(
        &mut write,
        &mut lines,
        "completed-resume",
        "goal_resume",
        Value::Null,
    )
    .await;
    assert!(completed.get("error").is_some(), "{completed}");
    let (finished, _, started, _pages) = until_settled(&mut lines, 0).await;
    assert_eq!(started, 0);
    assert!(finished.is_empty());
}

async fn assert_continue_message(write: &mut Writer, lines: &mut Lines) {
    let state = response(write, lines, "snapshot", "state", Value::Null).await;
    let messages = state["result"]["messages"].as_array().unwrap();
    assert!(
        messages
            .iter()
            .any(|message| message["role"] == "user" && message["text"] == "Continue your goal"),
        "{state}"
    );
}

#[tokio::test]
async fn resume_sends_continue_for_a_stopped_goal() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, goals, server) = open_idle(
        root.path(),
        vec![reply("GOAL_COMPLETE: finished")],
        Budget::default(),
    )
    .await;
    goals.record_turn(120).unwrap();
    goals.stop("credentials were unavailable").unwrap();
    let resumed = response(&mut write, &mut lines, "resume", "goal_resume", Value::Null).await;
    assert_eq!(resumed["result"]["status"], "active", "{resumed}");
    assert_eq!(resumed["result"]["turns"], 1);
    assert!(resumed["result"]["stop_reason"].is_null());
    let (finished, _, started, _pages) = until_settled(&mut lines, 1).await;
    assert_eq!(started, 1);
    assert_eq!(finished[0]["status"], "completed");
    assert_eq!(goals.load().unwrap().unwrap().status, Status::Completed);
    assert_continue_message(&mut write, &mut lines).await;
    server.abort();
}

#[tokio::test]
async fn resume_sends_continue_for_an_already_active_goal() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, goals, server) = open_idle(
        root.path(),
        vec![reply("GOAL_COMPLETE: finished")],
        Budget::default(),
    )
    .await;
    let resumed = response(&mut write, &mut lines, "resume", "goal_resume", Value::Null).await;
    assert_eq!(resumed["result"]["status"], "active", "{resumed}");
    let (finished, _, started, _pages) = until_settled(&mut lines, 1).await;
    assert_eq!(started, 1);
    assert_eq!(finished[0]["status"], "completed");
    assert_eq!(goals.load().unwrap().unwrap().status, Status::Completed);
    assert_continue_message(&mut write, &mut lines).await;
    server.abort();
}

#[tokio::test]
async fn resuming_during_a_turn_uses_that_turn_without_starting_a_duplicate() {
    let root = tempfile::tempdir().unwrap();
    let mut delayed = reply("The existing turn finished.\nGOAL_COMPLETE: existing turn output");
    delayed.delay_ms = 1_000;
    let (mut write, mut lines, goals, server) =
        open_idle(root.path(), vec![delayed], Budget::default()).await;
    goals.pause().unwrap();
    prompt(&mut write, &mut lines, "finish the item").await;

    // Synchronize on the existing turn rather than hoping resume wins a race.
    loop {
        let event = next(&mut lines).await;
        assert_ne!(event["params"]["event"], "turn_finished", "{event}");
        if event["params"]["event"] == "turn_started" {
            break;
        }
    }
    let resumed = response(&mut write, &mut lines, "resume", "goal_resume", Value::Null).await;
    assert_eq!(resumed["result"]["status"], "active", "{resumed}");
    let (finished, notices, started, _pages) = until_settled(&mut lines, 1).await;
    assert_eq!(started, 0, "resume must not start another turn");
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0]["status"], "completed");
    assert!(
        notices.iter().any(|notice| notice.contains("Goal resumed")),
        "{notices:?}"
    );
    let goal = goals.load().unwrap().unwrap();
    assert_eq!(goal.status, Status::Completed);
    assert_eq!(goal.outputs, vec!["existing turn output"]);
    assert!(!server.is_finished());
    server.abort();
}

#[tokio::test]
async fn a_goal_stops_when_its_token_budget_runs_out() {
    let root = tempfile::tempdir().unwrap();
    let budget = Budget {
        max_tokens: 1,
        ..Default::default()
    };
    let mut first = reply("Part one.");
    first.reply.usage.output_tokens = 1;
    let (_write, mut lines, goals, _server) = open(
        root.path(),
        vec![first, reply("This turn must never start.")],
        budget,
    )
    .await;

    let (finished, notices, started, _pages) = until_settled(&mut lines, 1).await;
    assert_eq!(started, 1, "an exhausted budget starts nothing else");
    assert_eq!(finished[0]["status"], "completed", "{}", finished[0]);
    assert!(
        notices
            .iter()
            .any(|notice| notice.starts_with("Goal stopped:")),
        "{notices:?}"
    );
    let goal = goals.load().unwrap().unwrap();
    assert_eq!(goal.status, Status::Stopped);
    assert_eq!(goal.turns, 1);
}

#[tokio::test]
async fn every_goal_continuation_writes_one_page_the_client_can_reload() {
    let root = tempfile::tempdir().unwrap();
    let (_write, mut lines, _goals, _server) = open(
        root.path(),
        vec![
            reply("Worked on the first part."),
            reply("All of it is done.\nGOAL_COMPLETE: the item is finished"),
            reply("This turn must never start."),
        ],
        Budget::default(),
    )
    .await;

    let (_finished, _notices, started, pages) = until_settled(&mut lines, 2).await;
    assert_eq!(started, 2);
    assert_eq!(pages.len(), 2, "one saved page for each turn: {pages:?}");
    let totals: Vec<_> = pages
        .iter()
        .map(|page| page["total"].as_u64().unwrap())
        .collect();
    assert_eq!(totals, [1, 2], "{pages:?}");
    let last = pages.last().unwrap();
    let total = last["total"].as_u64().unwrap();
    assert_eq!(
        last["page"]["index"].as_u64().unwrap(),
        total - 1,
        "the saved page is the newest one: {last}"
    );
    assert_eq!(last["page"]["detached"], false, "{last}");
    assert!(last["page"]["prompt_id"].as_u64().is_some(), "{last}");
}
