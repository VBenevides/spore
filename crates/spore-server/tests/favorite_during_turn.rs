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

/// Wait until the running turn has saved its prompt, and return the session
/// identity and the prompt identity.
async fn saved_prompt(write: &mut Writer, lines: &mut Lines) -> (String, u64) {
    for attempt in 0..50 {
        let state = request(
            write,
            lines,
            &format!("state-{attempt}"),
            "state",
            Value::Null,
        )
        .await;
        let result = &state["result"];
        if let (Some(session), Some(prompt)) = (
            result["session"].as_str(),
            result["page"]["prompt_id"].as_u64(),
        ) {
            return (session.to_owned(), prompt);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the running turn never saved its prompt");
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
}

#[tokio::test]
async fn favorite_is_saved_while_a_turn_runs() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, task) = running_server(root.path()).await;
    let (session, prompt_id) = saved_prompt(&mut write, &mut lines).await;
    let state_dir = root.path().join("state");

    let saved = request(
        &mut write,
        &mut lines,
        "favorite",
        "set_favorite",
        json!({"session":session,"prompt_id":prompt_id,"favorite":true}),
    )
    .await;
    // The reply arrives while the turn still waits on the provider.
    assert!(saved["error"].is_null(), "{saved}");
    assert_eq!(saved["result"]["page"]["favorite"], true, "{saved}");
    let live = spore_harness::sessions::read_live_records(&state_dir, &session).unwrap();
    assert!(
        live.iter()
            .any(|record| record["type"] == "page_favorite" && record["prompt_id"] == prompt_id),
        "the favorite is durable before the turn ends"
    );

    // Saving the same value again adds no record.
    let again = request(
        &mut write,
        &mut lines,
        "again",
        "set_favorite",
        json!({"session":session,"prompt_id":prompt_id,"favorite":true}),
    )
    .await;
    assert!(again["error"].is_null(), "{again}");
    let after = spore_harness::sessions::read_live_records(&state_dir, &session).unwrap();
    assert_eq!(after.len(), live.len());

    // A second favorite change is not refused as pending.
    let cleared = request(
        &mut write,
        &mut lines,
        "clear",
        "set_favorite",
        json!({"session":session,"prompt_id":prompt_id,"favorite":false}),
    )
    .await;
    assert!(cleared["error"].is_null(), "{cleared}");
    assert_eq!(cleared["result"]["page"]["favorite"], false, "{cleared}");

    cancel_turn(&mut write, &mut lines).await;

    // The journal chain stays valid, so reading it back succeeds, and the turn
    // appended its own records after the favorites.
    let records = spore_harness::sessions::read_live_records(&state_dir, &session).unwrap();
    let favorites = records
        .iter()
        .filter(|record| record["type"] == "page_favorite")
        .count();
    assert_eq!(favorites, 2, "{records:?}");
    assert!(
        records
            .iter()
            .any(|record| record["type"] == "interaction_timing"),
        "the turn still writes its timing record: {records:?}"
    );
    drop(write);
    task.abort();
}

#[tokio::test]
async fn favorite_during_a_turn_rejects_an_unknown_prompt_and_a_stale_session() {
    let root = tempfile::tempdir().unwrap();
    let (mut write, mut lines, task) = running_server(root.path()).await;
    let (session, prompt_id) = saved_prompt(&mut write, &mut lines).await;

    let unknown = request(
        &mut write,
        &mut lines,
        "unknown",
        "set_favorite",
        json!({"session":session,"prompt_id":prompt_id + 100,"favorite":true}),
    )
    .await;
    assert!(unknown["error"].is_object(), "{unknown}");
    let stale = request(
        &mut write,
        &mut lines,
        "stale",
        "set_favorite",
        json!({"session":"another","prompt_id":prompt_id,"favorite":true}),
    )
    .await;
    assert!(stale["error"].is_object(), "{stale}");
    cancel_turn(&mut write, &mut lines).await;
    drop(write);
    task.abort();
}
