//! Commands that need the idle application must refuse during a turn.
//!
//! Each row drives one command while a turn owns the application. The server
//! must answer with a protocol error and must keep running. A panic here would
//! end the connection instead of the response.

use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;
type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;

/// One scripted step that holds the turn open until the test cancels it.
fn config(root: &std::path::Path) -> Config {
    let script = root.join("script.json");
    let steps = vec![spore_models::scripted::Step {
        reply: spore_models::Reply {
            text: "delayed answer".into(),
            ..Default::default()
        },
        delay_ms: 30_000,
        ..Default::default()
    }];
    std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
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
    let line = tokio::time::timeout(std::time::Duration::from_secs(10), lines.next_line())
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
    let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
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

#[tokio::test]
async fn commands_that_need_the_idle_application_refuse_during_a_turn() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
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

    let initialized = response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert!(initialized.get("error").is_none(), "{initialized}");

    let settings = response(
        &mut write,
        &mut lines,
        "settings",
        "get_settings",
        Value::Null,
    )
    .await;
    let revision = settings["result"]["revision"].as_u64().unwrap_or(0);

    let accepted = response(
        &mut write,
        &mut lines,
        "prompt",
        "prompt",
        json!({"text":"hold the turn"}),
    )
    .await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");

    // A side question runs on its own agent, so it is accepted at once instead
    // of being held behind the running turn.
    let btw = response(
        &mut write,
        &mut lines,
        "c-btw",
        "btw",
        json!({"text":"side question"}),
    )
    .await;
    assert_eq!(btw["result"]["accepted"], true, "{btw}");
    assert_eq!(btw["result"]["detached"], true, "{btw}");
    assert!(btw["result"]["deferred"].is_null(), "{btw}");

    // Monitoring reads do not need the application owned by the running turn.
    for (id, method, key) in [
        ("monitor-usage", "usage", "accounts"),
        ("monitor-jobs", "list_jobs", "jobs"),
        ("monitor-settings", "get_settings", "entries"),
        ("monitor-models", "list_models", "models"),
        ("monitor-accounts", "list_accounts", "accounts"),
    ] {
        let params = if matches!(method, "list_jobs" | "list_accounts") {
            json!({})
        } else {
            Value::Null
        };
        let value = response(&mut write, &mut lines, id, method, params).await;
        assert!(value["error"].is_null(), "{method}: {value}");
        assert!(value["result"][key].is_array(), "{method}: {value}");
    }

    // A settings save is durable at once and reaches the agent before the next
    // interaction, so the running turn is neither blocked nor changed.
    let applied = response(
        &mut write,
        &mut lines,
        "c-apply-settings",
        "apply_settings",
        json!({"revision": revision, "changes": {"mode": "ask"}}),
    )
    .await;
    assert_eq!(applied["result"]["deferred"], true, "{applied}");
    let state = response(&mut write, &mut lines, "c-state", "state", Value::Null).await;
    assert_eq!(
        state["result"]["mode"], "act",
        "the running turn keeps its mode: {state}"
    );

    // Escape from an account picker sends login_cancel, not turn cancellation.
    let closed = response(
        &mut write,
        &mut lines,
        "close-picker",
        "login_cancel",
        Value::Null,
    )
    .await;
    assert_eq!(closed["result"]["requested"], false, "{closed}");
    let quiet = tokio::time::timeout(std::time::Duration::from_millis(200), async {
        loop {
            let event = next(&mut lines).await;
            assert_ne!(event["params"]["event"], "turn_finished", "{event}");
        }
    })
    .await;
    assert!(quiet.is_err(), "both scripted turns must remain active");

    // Every row needs the application that the running turn owns.
    let cases: Vec<(&str, &str, Value)> = vec![
        ("c-compact", "compact", Value::Null),
        ("c-new-session", "new_session", Value::Null),
        ("c-request", "request", json!({"text":"document request"})),
        ("c-set-mode", "set_mode", json!({"mode":"ask"})),
        (
            "c-set-delegation",
            "set_delegation",
            json!({"enabled":false}),
        ),
        ("c-list-sessions", "list_sessions", Value::Null),
    ];
    for (id, method, params) in cases {
        let value = response(&mut write, &mut lines, id, method, params).await;
        assert_eq!(value["error"]["code"], -32000, "{method}: {value}");
        assert!(value.get("result").is_none(), "{method}: {value}");
        let message = value["error"]["message"].as_str().unwrap_or_default();
        assert!(!message.is_empty(), "{method}: {value}");
    }

    // A refusal must not take the server down.
    let state = response(&mut write, &mut lines, "state", "state", Value::Null).await;
    assert!(
        state["result"]["active_turn"].as_str().is_some(),
        "the turn must still be active: {state}"
    );

    let cancelled = response(&mut write, &mut lines, "cancel", "cancel", Value::Null).await;
    assert_eq!(cancelled["result"]["requested"], true, "{cancelled}");
    let events = events_until_finished(&mut lines).await;
    let finished = events
        .iter()
        .find(|event| event["params"]["event"] == "turn_finished")
        .expect("turn_finished");
    assert_eq!(
        finished["params"]["data"]["status"], "cancelled",
        "{finished}"
    );

    let final_state = response(&mut write, &mut lines, "final", "state", Value::Null).await;
    assert_eq!(
        final_state["result"]["active_turn"],
        Value::Null,
        "{final_state}"
    );

    drop(write);
    server.abort();
}
