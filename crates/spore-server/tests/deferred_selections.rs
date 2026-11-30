use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use spore_models::auth::Credential;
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

async fn cancel_turn(write: &mut Writer, lines: &mut Lines) {
    let cancelled = request(write, lines, "cancel", "cancel", Value::Null).await;
    assert_eq!(cancelled["result"]["requested"], true, "{cancelled}");
    loop {
        let event = next(lines).await;
        if event["params"]["event"] == "turn_finished" {
            break;
        }
    }
    let state = request(write, lines, "idle", "state", Value::Null).await;
    assert!(state["result"]["active_turn"].is_null(), "{state}");
}

#[tokio::test]
async fn account_selection_waits_for_the_next_primary_interaction() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, task) = running_server(root.path()).await;
    let store = spore_harness::state::credential_store(&root.path().join("state"));
    let first = store
        .add_account("openai-api", Credential::api_key("first-test-key"), None)
        .unwrap();
    let second = store
        .add_account("openai-api", Credential::api_key("second-test-key"), None)
        .unwrap();
    store.select("openai-api", Some(&first.id)).unwrap();
    let selected = request(
        &mut write,
        &mut lines,
        "select",
        "select_account",
        json!({"provider":"openai-api","account_id":second.id}),
    )
    .await;
    assert_eq!(selected["result"]["deferred"], true, "{selected}");
    assert_eq!(
        store.selected_id("openai-api").unwrap().as_deref(),
        Some(first.id.as_str())
    );
    cancel_turn(&mut write, &mut lines).await;
    assert_eq!(
        store.selected_id("openai-api").unwrap().as_deref(),
        Some(first.id.as_str())
    );
    let next = request(
        &mut write,
        &mut lines,
        "next",
        "prompt",
        json!({"text":"next interaction"}),
    )
    .await;
    assert_eq!(next["result"]["accepted"], true, "{next}");
    assert_eq!(
        store.selected_id("openai-api").unwrap().as_deref(),
        Some(second.id.as_str())
    );
    drop(write);
    task.abort();
}

#[tokio::test]
async fn deferred_model_failure_is_observable_and_does_not_start_an_interaction() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, task) = running_server(root.path()).await;
    let selected = request(
        &mut write,
        &mut lines,
        "select",
        "select_model",
        json!({"provider":"scripted","model":"invalid"}),
    )
    .await;
    assert_eq!(selected["result"]["deferred"], true, "{selected}");
    cancel_turn(&mut write, &mut lines).await;
    let next = request(
        &mut write,
        &mut lines,
        "next",
        "prompt",
        json!({"text":"next interaction"}),
    )
    .await;
    assert!(
        next["error"]["message"]
            .as_str()
            .unwrap()
            .contains("pending selection failed"),
        "{next}"
    );
    let state = request(&mut write, &mut lines, "after", "state", Value::Null).await;
    assert!(state["result"]["active_turn"].is_null(), "{state}");
    assert!(state["result"]["model"].is_null(), "{state}");
    drop(write);
    task.abort();
}

#[tokio::test]
async fn the_pending_selection_queue_is_bounded() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, task) = running_server(root.path()).await;
    for index in 0..32 {
        let selected = request(
            &mut write,
            &mut lines,
            &format!("select-{index}"),
            "select_model",
            json!({"provider":"scripted","model":"invalid"}),
        )
        .await;
        assert_eq!(selected["result"]["deferred"], true, "{selected}");
    }
    let full = request(
        &mut write,
        &mut lines,
        "full",
        "select_model",
        json!({"provider":"scripted","model":"invalid"}),
    )
    .await;
    assert!(
        full["error"]["message"]
            .as_str()
            .unwrap()
            .contains("queue is full"),
        "{full}"
    );
    cancel_turn(&mut write, &mut lines).await;
    drop(write);
    task.abort();
}
