use serde_json::{Value, json};
use spore_agent::{AgentEvent, SessionStore};
use spore_harness::{application::Application, config::Config, pages, sessions::Session};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn workspace(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    std::fs::create_dir_all(&path).unwrap();
    path.canonicalize().unwrap()
}

fn state_dir(root: &Path) -> PathBuf {
    let path = root.join("state");
    std::fs::create_dir(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

fn config(workspace: PathBuf, state: PathBuf, script: PathBuf) -> Config {
    Config {
        workspace,
        state_dir: state,
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        ..Default::default()
    }
}

fn write_session(state: &Path, id: &str, workspace: &Path, records: &[Value]) {
    let path = state.join(format!("{id}.jsonl"));
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":workspace,"page_context_version":1}))
        .unwrap();
    for record in records {
        session.append(record.clone()).unwrap();
    }
}

fn user_message(text: &str) -> Value {
    json!({"type":"message","message":{"role":"user","text":text}})
}

fn assistant_message(text: &str) -> Value {
    json!({"type":"message","message":{"role":"assistant","text":text}})
}

fn reply(text: &str, input_tokens: u64, output_tokens: u64) -> Value {
    json!({
        "text": text,
        "tool_calls": [],
        "usage": {
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
            "cache_read_tokens": 0,
            "cache_write_tokens": 0
        },
        "stop_reason": "end_turn"
    })
}

async fn drain(rx: &mut mpsc::Receiver<AgentEvent>) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    while let Some(event) = rx.recv().await {
        events.push(event);
    }
    events
}

#[tokio::test]
async fn btw_saves_a_detached_page_without_entering_model_history() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        json!([
            {"reply": reply("normal answer", 11, 3)},
            {"reply": reply("side answer", 7, 2)},
            {"reply": reply("follow-up answer", 13, 4)}
        ])
        .to_string(),
    )
    .unwrap();
    write_session(
        &state,
        "btw-session",
        &work,
        &[
            user_message("earlier question"),
            assistant_message("earlier answer"),
        ],
    );

    let mut app = Application::open(
        config(work, state, script),
        std::env::current_exe().unwrap(),
        Some("btw-session"),
    )
    .await
    .unwrap();

    let (tx, mut rx) = mpsc::channel(64);
    let normal = app
        .prompt("normal question", tx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(normal, "normal answer");
    let normal_events = drain(&mut rx).await;
    assert!(matches!(
        normal_events.last(),
        Some(AgentEvent::Finished {
            status,
            prompt_id: Some(_),
            ..
        }) if status == "completed"
    ));

    let (tx, mut rx) = mpsc::channel(64);
    let side = app
        .btw("  side question  ", tx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(side, "side answer");
    let events = drain(&mut rx).await;

    let records = app.display_records();
    let position = records
        .iter()
        .position(|record| record["type"] == "btw_message")
        .unwrap();
    let btw = &records[position];
    assert_eq!(btw["prompt"], "side question");
    assert_eq!(btw["reply"], "side answer");
    assert!(btw.get("message").is_none());
    let pending_position = records
        .iter()
        .position(|record| record["type"] == "btw_pending")
        .unwrap();
    assert!(
        pending_position < position,
        "the page exists before completion"
    );
    let prompt_id = (pending_position + 1) as u64;

    assert!(records.iter().any(|record| {
        record["type"] == "usage"
            && record["source"] == "btw"
            && record["usage"]["output_tokens"] == 2
    }));

    let pages = pages::index(records);
    let page = pages
        .iter()
        .find(|page| page.prompt_id == prompt_id)
        .unwrap();
    assert!(page.detached);
    assert_eq!(page.archived, Some(false));

    let saved = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::BtwSaved {
                prompt_id,
                index,
                total,
            } => Some((*prompt_id, *index, *total)),
            _ => None,
        })
        .unwrap();
    assert_eq!(saved, (prompt_id, page.index, pages.len()));

    let finished = events
        .iter()
        .filter(|event| matches!(event, AgentEvent::Finished { .. }))
        .collect::<Vec<_>>();
    assert_eq!(finished.len(), 1);
    assert!(matches!(
        finished[0],
        AgentEvent::Finished {
            text,
            status,
            prompt_id: Some(id),
            elapsed_ms: None,
        } if text == "side answer" && status == "completed" && *id == prompt_id
    ));

    let history = pages::restore(records).unwrap();
    assert!(
        history
            .iter()
            .all(|message| !message.text.contains("side question")
                && !message.text.contains("side answer"))
    );
    let snapshot = app.snapshot();
    assert!(
        snapshot["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|message| {
                let text = message["text"].as_str().unwrap_or_default();
                !text.contains("side question") && !text.contains("side answer")
            })
    );

    // A detached page never becomes part of the next normal model request.
    let (tx, mut rx) = mpsc::channel(64);
    let follow_up = app
        .prompt("follow up", tx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(follow_up, "follow-up answer");
    let follow_up_events = drain(&mut rx).await;
    assert!(matches!(
        follow_up_events.last(),
        Some(AgentEvent::Finished {
            status,
            prompt_id: Some(_),
            ..
        }) if status == "completed"
    ));
    let history = pages::restore(app.display_records()).unwrap();
    assert!(
        history
            .iter()
            .any(|message| message.text == "normal answer")
    );
    assert!(
        history
            .iter()
            .any(|message| message.text == "follow-up answer")
    );
    assert!(
        history
            .iter()
            .all(|message| !message.text.contains("side question")
                && !message.text.contains("side answer"))
    );

    app.shutdown().await.unwrap();
}
