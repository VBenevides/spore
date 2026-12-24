//! A prompt cancelled inside the grace window is withdrawn before the next turn.

use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;
type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;

fn config(root: &std::path::Path) -> Config {
    let script = root.join("script.json");
    let steps = vec![
        spore_models::scripted::Step {
            reply: spore_models::Reply {
                text: "old answer".into(),
                ..Default::default()
            },
            delay_ms: 30_000,
            ..Default::default()
        },
        spore_models::scripted::Step {
            reply: spore_models::Reply {
                text: "fresh answer".into(),
                ..Default::default()
            },
            delay_ms: 30_000,
            ..Default::default()
        },
    ];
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

async fn next(lines: &mut Lines) -> Value {
    let line = tokio::time::timeout(std::time::Duration::from_secs(10), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn next_event(lines: &mut Lines, name: &str) -> Value {
    loop {
        let event = next(lines).await;
        if event["params"]["event"] == name {
            return event;
        }
    }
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

#[tokio::test]
async fn a_quick_cancel_withdraws_the_prompt_before_the_next_turn() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    std::fs::create_dir_all(&config.workspace).unwrap();
    let app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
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

    let initialized = response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert!(initialized.get("error").is_none(), "{initialized}");

    let accepted = response(
        &mut write,
        &mut lines,
        "first",
        "prompt",
        json!({"text":"forget this prompt"}),
    )
    .await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    let saved = next_event(&mut lines, "page_state").await;
    let prompt_id = saved["params"]["data"]["page"]["prompt_id"]
        .as_u64()
        .expect("prompt id");
    assert_eq!(prompt_id, 2, "{saved}");

    let cancelled = response(&mut write, &mut lines, "cancel", "cancel", Value::Null).await;
    assert_eq!(cancelled["result"]["requested"], true, "{cancelled}");

    let finished = next_event(&mut lines, "turn_finished").await;
    assert_eq!(
        finished["params"]["data"]["status"], "cancelled",
        "{finished}"
    );
    let withdrawn = next_event(&mut lines, "prompt_withdrawn").await;
    assert_eq!(
        withdrawn["params"]["data"]["prompt_id"], prompt_id,
        "{withdrawn}"
    );
    let _state = next_event(&mut lines, "state").await;

    let state = response(&mut write, &mut lines, "state", "state", Value::Null).await;
    let session = state["result"]["session"].as_str().unwrap().to_owned();
    assert!(
        !state["result"]["messages"]
            .to_string()
            .contains("forget this prompt"),
        "{state}"
    );
    assert_eq!(state["result"]["page_count"], 0, "{state}");

    let records = spore_harness::sessions::read_live_records(&config.state_dir, &session).unwrap();
    assert!(
        records
            .iter()
            .any(|record| record["type"] == "prompt_withdrawn"),
        "{records:?}"
    );
    assert!(
        spore_harness::pages::restore(&records).unwrap().is_empty(),
        "the withdrawn prompt still reaches context"
    );

    let accepted = response(
        &mut write,
        &mut lines,
        "second",
        "prompt",
        json!({"text":"fresh prompt"}),
    )
    .await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    let _saved = next_event(&mut lines, "page_state").await;
    let records = spore_harness::sessions::read_live_records(&config.state_dir, &session).unwrap();
    let restored = spore_harness::pages::restore(&records).unwrap();
    assert_eq!(restored.len(), 1, "{restored:?}");
    assert_eq!(restored[0].text, "fresh prompt");

    drop(write);
    server.abort();
}
