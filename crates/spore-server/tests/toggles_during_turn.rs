use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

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

async fn request(
    write: &mut Writer,
    lines: &mut Lines,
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

async fn running_server(
    root: &std::path::Path,
    mode: spore_policy::Mode,
) -> (
    Writer,
    Lines,
    tokio::task::JoinHandle<std::io::Result<Option<String>>>,
) {
    let workspace = root.join("work");
    std::fs::create_dir(&workspace).unwrap();
    let script = root.join("script.json");
    let steps = vec![spore_models::scripted::Step {
        reply: spore_models::Reply {
            text: "done".into(),
            ..Default::default()
        },
        delay_ms: 30_000,
        ..Default::default()
    }];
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
    let initialized = request(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":spore_protocol::VERSION}),
    )
    .await;
    assert!(initialized["error"].is_null(), "{initialized}");
    let started = request(
        &mut write,
        &mut lines,
        "start",
        "prompt",
        json!({"text":"keep running"}),
    )
    .await;
    assert_eq!(started["result"]["accepted"], true, "{started}");
    (write, lines, task)
}

async fn finish_turn(write: &mut Writer, lines: &mut Lines) {
    let cancelled = request(write, lines, "cancel", "cancel", Value::Null).await;
    assert_eq!(cancelled["result"]["requested"], true, "{cancelled}");
    loop {
        let event = next(lines).await;
        if event["params"]["event"] == "turn_finished" {
            break;
        }
    }
}

async fn state(write: &mut Writer, lines: &mut Lines, id: &str) -> Value {
    request(write, lines, id, "state", Value::Null).await["result"].clone()
}

fn saved(root: &std::path::Path) -> Config {
    Config::load(&root.join("state").join("config.yml")).unwrap()
}

#[tokio::test]
async fn adhd_is_saved_during_a_turn_and_applies_after_it() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, task) = running_server(root.path(), spore_policy::Mode::Act).await;
    let reply = request(
        &mut write,
        &mut lines,
        "adhd",
        "set_adhd",
        json!({"enabled":true}),
    )
    .await;
    assert!(reply["error"].is_null(), "{reply}");
    assert_eq!(reply["result"]["deferred"], true, "{reply}");
    assert!(
        saved(root.path()).adhd,
        "the value is durable before the turn ends"
    );
    assert_eq!(
        state(&mut write, &mut lines, "during").await["adhd"],
        false,
        "the running turn keeps its own presentation rules"
    );
    finish_turn(&mut write, &mut lines).await;
    assert_eq!(
        state(&mut write, &mut lines, "after").await["adhd"],
        true,
        "the next turn reads the saved value"
    );
    drop(write);
    task.abort();
}

#[tokio::test]
async fn ask_mode_limits_the_running_turn_at_once_and_act_waits() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, task) = running_server(root.path(), spore_policy::Mode::Act).await;
    let ask = request(
        &mut write,
        &mut lines,
        "ask",
        "set_mode",
        json!({"mode":"ask"}),
    )
    .await;
    assert!(ask["error"].is_null(), "{ask}");
    assert_eq!(
        ask["result"]["deferred"], false,
        "lowering applies now: {ask}"
    );
    assert_eq!(
        state(&mut write, &mut lines, "ask-state").await["mode"],
        "ask"
    );

    let act = request(
        &mut write,
        &mut lines,
        "act",
        "set_mode",
        json!({"mode":"act"}),
    )
    .await;
    assert!(act["error"].is_null(), "{act}");
    assert_eq!(act["result"]["deferred"], true, "raising waits: {act}");
    assert_eq!(
        state(&mut write, &mut lines, "act-state").await["mode"],
        "ask",
        "the running turn gains no power"
    );
    finish_turn(&mut write, &mut lines).await;
    assert_eq!(
        state(&mut write, &mut lines, "final").await["mode"],
        "act",
        "the last request wins once the turn ends"
    );
    drop(write);
    task.abort();
}

#[tokio::test]
async fn stricter_approval_applies_at_once_and_looser_waits() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, task) = running_server(root.path(), spore_policy::Mode::Act).await;
    let strict = request(
        &mut write,
        &mut lines,
        "strict",
        "set_approval_policy",
        json!({"mode":"strict"}),
    )
    .await;
    assert!(strict["error"].is_null(), "{strict}");
    assert_eq!(strict["result"]["deferred"], false, "{strict}");
    assert_eq!(
        state(&mut write, &mut lines, "strict-state").await["approval_policy"],
        "strict"
    );

    let off = request(
        &mut write,
        &mut lines,
        "off",
        "set_approval_policy",
        json!({"mode":"off"}),
    )
    .await;
    assert!(off["error"].is_null(), "{off}");
    assert_eq!(off["result"]["deferred"], true, "loosening waits: {off}");
    assert_eq!(
        state(&mut write, &mut lines, "off-state").await["approval_policy"],
        "strict",
        "the running turn keeps the stricter policy"
    );
    finish_turn(&mut write, &mut lines).await;
    assert_eq!(
        state(&mut write, &mut lines, "final").await["approval_policy"],
        "off"
    );
    assert_eq!(
        spore_harness::approval_policy::load(&root.path().join("state")),
        spore_policy::approval_policy::Mode::Off
    );
    drop(write);
    task.abort();
}

#[tokio::test]
async fn delegation_and_fallback_are_saved_during_a_turn() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, task) = running_server(root.path(), spore_policy::Mode::Act).await;

    // The scripted fixture has no isolated backend, so enabling is refused at
    // once instead of failing after the turn.
    let delegate = request(
        &mut write,
        &mut lines,
        "delegate",
        "set_delegation",
        json!({"enabled":true}),
    )
    .await;
    assert!(
        delegate["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("isolated execution backend"),
        "{delegate}"
    );
    let off = request(
        &mut write,
        &mut lines,
        "delegate-off",
        "set_delegation",
        json!({"enabled":false}),
    )
    .await;
    assert!(off["error"].is_null(), "{off}");
    assert_eq!(off["result"]["deferred"], true, "{off}");

    let invalid = request(
        &mut write,
        &mut lines,
        "bad-fallback",
        "set_fallback",
        json!({"route":"nowhere/some-model"}),
    )
    .await;
    assert!(invalid["error"].is_object(), "{invalid}");
    let fallback = request(
        &mut write,
        &mut lines,
        "fallback",
        "set_fallback",
        json!({"route":"claude/claude-sonnet-4-6"}),
    )
    .await;
    assert!(fallback["error"].is_null(), "{fallback}");
    assert_eq!(fallback["result"]["deferred"], true, "{fallback}");
    finish_turn(&mut write, &mut lines).await;
    assert_eq!(
        state(&mut write, &mut lines, "final").await["fallback"],
        "claude/claude-sonnet-4-6"
    );
    drop(write);
    task.abort();
}

#[tokio::test]
async fn list_sessions_works_during_a_turn_and_goal_resume_does_not() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, task) = running_server(root.path(), spore_policy::Mode::Act).await;
    let during = request(&mut write, &mut lines, "list", "list_sessions", Value::Null).await;
    assert!(during["error"].is_null(), "{during}");
    let sessions = during["result"]["sessions"].as_array().unwrap();
    assert!(
        sessions.iter().any(|session| session["current"] == true),
        "the live session is listed: {sessions:?}"
    );
    let resume = request(&mut write, &mut lines, "resume", "goal_resume", Value::Null).await;
    assert!(resume["error"].is_object(), "{resume}");
    assert_eq!(
        resume["result"]["status"],
        Value::Null,
        "no second turn starts: {resume}"
    );
    finish_turn(&mut write, &mut lines).await;
    drop(write);
    task.abort();
}

#[tokio::test]
async fn deferred_and_refused_commands_have_a_stable_contract() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, task) = running_server(root.path(), spore_policy::Mode::Act).await;
    let (session, prompt_id) = {
        let state = state(&mut write, &mut lines, "init-state").await;
        (
            state["session"].as_str().unwrap().to_owned(),
            state["page"]["prompt_id"].as_u64().unwrap(),
        )
    };
    // Every deferred command answers while the turn runs. A refused command
    // returns an error. Both keep the turn alive.
    for (id, method, params) in [
        (
            "model",
            "select_model",
            json!({"provider":"scripted","model":"invalid"}),
        ),
        (
            "account",
            "select_account",
            json!({"provider":"openai-api","account_id":"missing"}),
        ),
        ("adhd", "set_adhd", json!({"enabled":true})),
        ("mode", "set_mode", json!({"mode":"ask"})),
        ("approval", "set_approval_policy", json!({"mode":"strict"})),
        ("delegate", "set_delegation", json!({"enabled":false})),
        (
            "fallback",
            "set_fallback",
            json!({"route":"claude/claude-sonnet-4-6"}),
        ),
        ("new", "new_session", Value::Null),
        ("compact", "compact", Value::Null),
    ] {
        let reply = request(&mut write, &mut lines, id, method, params).await;
        assert!(reply.get("id").is_some(), "{method}: {reply}");
        let state = state(&mut write, &mut lines, &format!("state-{id}")).await;
        assert!(
            state["active_turn"].as_str().is_some(),
            "{method} ended the turn: {state}"
        );
    }
    let favorite = request(
        &mut write,
        &mut lines,
        "favorite",
        "set_favorite",
        json!({"session":session,"prompt_id":prompt_id,"favorite":true}),
    )
    .await;
    assert!(favorite["error"].is_null(), "{favorite}");
    finish_turn(&mut write, &mut lines).await;
    drop(write);
    task.abort();
}
