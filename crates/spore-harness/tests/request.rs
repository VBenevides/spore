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
        provider: Some(spore_models::http::Kind::Codex),
        model: Some("explicit-model".into()),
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
async fn request_writes_a_detached_document_without_growing_history() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    let document = "# Feature request: Add export command\n\n## Summary\n\nExport sessions as Markdown.\n\n## Acceptance criteria\n\n- A written file opens without editing.\n";
    std::fs::write(
        &script,
        json!([{"reply": reply(document, 9, 4)}]).to_string(),
    )
    .unwrap();
    write_session(
        &state,
        "request-session",
        &work,
        &[
            user_message("We need a way to export conversations"),
            assistant_message("Markdown export would be useful"),
        ],
    );

    let mut app = Application::open(
        config(work, state.clone(), script),
        std::env::current_exe().unwrap(),
        Some("request-session"),
    )
    .await
    .unwrap();

    let before = app.snapshot();
    let before_messages = app
        .display_records()
        .iter()
        .filter(|record| record["type"] == "message")
        .count();
    let (tx, mut rx) = mpsc::channel(64);
    let saved = app
        .request(
            "  Add an export command for conversations  ",
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let events = drain(&mut rx).await;

    let path = Path::new(&saved);
    assert!(path.is_file(), "{}", path.display());
    assert_eq!(
        path.parent(),
        Some(
            state
                .join(spore_harness::state::REQUESTS_DIRECTORY)
                .as_path()
        )
    );
    assert!(
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with("_FEAT_add-export-command.md")),
        "{}",
        path.display()
    );
    let written = std::fs::read_to_string(path).unwrap();
    assert_eq!(
        written,
        format!(
            "> Spore version: {}\n\n{document}",
            spore_harness::request::SPORE_VERSION
        )
    );
    assert!(
        written.contains(&format!(
            "Spore version: {}",
            spore_harness::request::SPORE_VERSION
        )),
        "{written}"
    );

    assert!(matches!(events.first(), Some(AgentEvent::Started)));
    let notice = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::Notice { message } => Some(message.clone()),
            _ => None,
        })
        .expect("saved notice");
    assert_eq!(notice, format!("Request saved to {}", path.display()));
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
            prompt_id: None,
            elapsed_ms: None,
        } if text == &notice && status == "completed"
    ));

    let after = app.snapshot();
    assert_eq!(after["history_entries"], before["history_entries"]);
    assert_eq!(after["page_count"], before["page_count"]);
    let after_messages = app
        .display_records()
        .iter()
        .filter(|record| record["type"] == "message")
        .count();
    assert_eq!(after_messages, before_messages);
    assert!(app.display_records().iter().any(|record| {
        record["type"] == "usage"
            && record["source"] == "request"
            && record["usage"]["output_tokens"] == 4
    }));

    let history = pages::restore(app.display_records()).unwrap();
    assert!(
        history
            .iter()
            .all(|message| !message.text.contains("Add an export command")
                && !message.text.contains("Export sessions as Markdown"))
    );
    assert!(
        history
            .iter()
            .any(|message| message.text == "We need a way to export conversations")
    );

    app.shutdown().await.unwrap();
}
