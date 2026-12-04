//! Goal replacement returns the previous record without changing a running turn.
use serde_json::{Value, json};
use spore_harness::{
    application::Application,
    config::Config,
    goals::{Budget, Goals, Status},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;
type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;

async fn next(lines: &mut Lines) -> Value {
    let line = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn exchange(
    write: &mut Writer,
    lines: &mut Lines,
    id: &str,
    method: &str,
    params: Value,
) -> Value {
    let request = if params.is_null() {
        json!({"jsonrpc":"2.0", "id":id, "method":method})
    } else {
        json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params})
    };
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let message = next(lines).await;
        if message["id"] == id {
            return message;
        }
    }
}

async fn open(root: &std::path::Path) -> (Writer, Lines, Goals, tokio::task::JoinHandle<()>) {
    let workspace = root.join("work");
    let state_dir = root.join("state");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&state_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let script = root.join("script.json");
    std::fs::write(
        &script,
        serde_json::to_vec(&vec![spore_models::scripted::Step {
            delay_ms: 1_000,
            reply: spore_models::Reply {
                text: "GOAL_COMPLETE: scripted output".into(),
                ..Default::default()
            },
            ..Default::default()
        }])
        .unwrap(),
    )
    .unwrap();
    let config = Config {
        workspace,
        state_dir,
        script: Some(script),
        backend: "none".into(),
        provider: Some(spore_models::http::Kind::Codex),
        model: Some("explicit-model".into()),
        delegation_enabled: false,
        ..Default::default()
    };
    let app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let goals = Goals::for_session(app.config.state_dir.clone(), app.session_id()).unwrap();
    goals
        .start("old objective", Budget::default(), None)
        .unwrap();
    goals.record_turn(120).unwrap();
    goals.pause().unwrap();
    let (client, server) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(server);
    let task = tokio::spawn(async move {
        spore_server::serve(app, read, write, CancellationToken::new())
            .await
            .unwrap();
    });
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let initialized = exchange(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert!(initialized.get("error").is_none(), "{initialized}");
    (write, lines, goals, task)
}

#[tokio::test]
async fn set_and_select_replace_a_paused_goal_and_return_its_old_status() {
    for (method, params) in [
        ("goal_set", json!({"objective":"new objective"})),
        ("goal_select", json!({"name":"solve"})),
    ] {
        let root = tempfile::tempdir().unwrap();
        let (mut write, mut lines, goals, server) = open(root.path()).await;
        let old = goals.load().unwrap().unwrap();
        let changed = exchange(&mut write, &mut lines, "change", method, params).await;
        assert!(changed.get("error").is_none(), "{changed}");
        let current = &changed["result"];
        assert_eq!(current["previous_goal"]["id"], old.id);
        assert_eq!(current["previous_goal"]["objective"], "old objective");
        assert_eq!(current["previous_goal"]["status"], "paused");
        assert_eq!(current["previous_goal"]["tokens"], 120);
        assert_ne!(current["id"], current["previous_goal"]["id"]);
        assert_eq!(current["status"], "active");
        assert_eq!(current["turns"], 0);
        assert_eq!(current["tokens"], 0);
        if method == "goal_set" {
            assert_eq!(current["objective"], "new objective");
        } else {
            assert!(
                current["objective"]
                    .as_str()
                    .unwrap()
                    .contains("/skill:todo-solver")
            );
        }
        let saved = goals.load().unwrap().unwrap();
        assert_eq!(current["id"], saved.id);
        assert_eq!(current["objective"], saved.objective);
        exchange(&mut write, &mut lines, "shutdown", "shutdown", Value::Null).await;
        server.await.unwrap();
    }
}

#[tokio::test]
async fn an_invalid_replacement_keeps_the_old_goal() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, goals, server) = open(root.path()).await;
    let before = std::fs::read(goals.path()).unwrap();
    for (index, (method, params)) in [
        ("goal_set", json!({"objective":""})),
        ("goal_select", json!({"name":"missing"})),
    ]
    .into_iter()
    .enumerate()
    {
        let reply = exchange(
            &mut write,
            &mut lines,
            &format!("invalid-{index}"),
            method,
            params,
        )
        .await;
        assert!(reply.get("error").is_some(), "{reply}");
        assert_eq!(std::fs::read(goals.path()).unwrap(), before);
    }
    exchange(&mut write, &mut lines, "shutdown", "shutdown", Value::Null).await;
    server.await.unwrap();
}

#[tokio::test]
async fn a_running_turn_cannot_be_reassigned_to_a_new_goal() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, goals, server) = open(root.path()).await;
    let old = goals.load().unwrap().unwrap();
    let accepted = exchange(
        &mut write,
        &mut lines,
        "prompt",
        "prompt",
        json!({"text":"continue old work"}),
    )
    .await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    loop {
        let event = next(&mut lines).await;
        assert_ne!(event["params"]["event"], "turn_finished");
        if event["params"]["event"] == "turn_started" {
            break;
        }
    }
    for (index, (method, params)) in [
        ("goal_set", json!({"objective":"new objective"})),
        ("goal_select", json!({"name":"solve"})),
    ]
    .into_iter()
    .enumerate()
    {
        let refused = exchange(
            &mut write,
            &mut lines,
            &format!("change-{index}"),
            method,
            params,
        )
        .await;
        assert!(
            refused["error"]["message"]
                .as_str()
                .unwrap()
                .contains("a turn is active"),
            "{refused}"
        );
        let current = goals.load().unwrap().unwrap();
        assert_eq!(current.id, old.id);
        assert_eq!(current.status, Status::Paused);
    }
    exchange(&mut write, &mut lines, "shutdown", "shutdown", Value::Null).await;
    server.await.unwrap();
}
