use serde_json::json;
use spore_agent::AgentEvent;
use spore_harness::{
    application::{AppError, Application},
    config::{BARE_SLASH_PROMPT, Config, NO_MODEL_SELECTED},
    settings,
};
use std::path::Path;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn workspace(root: &Path) -> std::path::PathBuf {
    let path = root.join("work");
    std::fs::create_dir_all(&path).unwrap();
    path
}

async fn open(root: &Path) -> Application {
    Application::open(
        Config {
            workspace: workspace(root),
            state_dir: root.join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap()
}

fn events(events: &mut mpsc::Receiver<AgentEvent>) -> Vec<AgentEvent> {
    let mut collected = Vec::new();
    while let Ok(event) = events.try_recv() {
        collected.push(event);
    }
    collected
}

#[test]
fn fresh_config_has_no_provider_or_model_selection() {
    let config = Config::default();
    assert!(config.provider.is_none());
    assert!(config.model.is_none());
    assert!(!config.has_selection());
    assert_eq!(config.selected_provider(), None);
    // The effective fallback remains internal only; it is not a selection.
    assert_eq!(config.model_id(), "gpt-6.1-sol");
}

#[test]
fn settings_provider_and_model_defaults_are_unselected() {
    assert_eq!(
        spore_protocol::settings::default_value("provider"),
        json!(null)
    );
    assert_eq!(
        spore_protocol::settings::default_value("model"),
        json!(null)
    );
}

#[tokio::test]
async fn prompt_without_a_selection_releases_the_turn_with_the_exact_guidance() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let (tx, mut rx) = mpsc::channel(8);
    let error = app
        .prompt("hello", tx, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::Config(ref message) if message == NO_MODEL_SELECTED));
    let events = events(&mut rx);
    assert!(matches!(events.first(), Some(AgentEvent::Started)));
    let Some(AgentEvent::Finished {
        text,
        status,
        prompt_id,
        elapsed_ms,
    }) = events.last()
    else {
        panic!("missing failure event: {events:?}");
    };
    assert_eq!(text.as_str(), NO_MODEL_SELECTED);
    assert_eq!(status, "failed");
    assert_eq!(*prompt_id, None);
    assert_eq!(*elapsed_ms, None);
    assert_eq!(events.len(), 2);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn btw_without_a_selection_fails_with_the_same_guidance() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let (tx, mut rx) = mpsc::channel(8);
    let error = app
        .btw("side", tx, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::Config(ref message) if message == NO_MODEL_SELECTED));
    let events = events(&mut rx);
    assert!(matches!(events.first(), Some(AgentEvent::Started)));
    assert!(matches!(
        events.last(),
        Some(AgentEvent::Finished { text, status, .. })
            if text.as_str() == NO_MODEL_SELECTED && status == "failed"
    ));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn request_without_a_selection_fails_with_the_same_guidance() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let (tx, mut rx) = mpsc::channel(8);
    let error = app
        .request("Add an export command", tx, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::Config(ref message) if message == NO_MODEL_SELECTED));
    let events = events(&mut rx);
    assert!(matches!(events.first(), Some(AgentEvent::Started)));
    assert!(matches!(
        events.last(),
        Some(AgentEvent::Finished { text, status, .. })
            if text.as_str() == NO_MODEL_SELECTED && status == "failed"
    ));
    let requests = root.path().join("state").join("requests");
    assert!(
        !requests.exists()
            || std::fs::read_dir(&requests)
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(false)
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn compact_without_a_selection_fails_with_the_same_guidance() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let error = app.compact_now(CancellationToken::new()).await.unwrap_err();
    assert!(matches!(error, AppError::Config(ref message) if message == NO_MODEL_SELECTED));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn scripted_provider_runs_without_a_selected_provider() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path());
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        serde_json::to_vec(&json!([{
            "reply": {
                "text": "scripted answer",
                "tool_calls": [],
                "usage": {
                    "input_tokens": 3,
                    "output_tokens": 2,
                    "cache_read_tokens": 0,
                    "cache_write_tokens": 0
                },
                "stop_reason": "end_turn"
            }
        }]))
        .unwrap(),
    )
    .unwrap();
    let config = Config {
        workspace: work,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        ..Default::default()
    };
    assert!(config.provider.is_none());
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let (tx, _rx) = mpsc::channel(32);
    let answer = app
        .prompt("hello", tx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(answer, "scripted answer");
    assert_eq!(app.snapshot()["provider"], serde_json::Value::Null);
    assert_eq!(app.snapshot()["model"], serde_json::Value::Null);
    app.shutdown().await.unwrap();
}

#[test]
fn unselected_inventory_values_do_not_report_codex() {
    let snapshot = settings::inventory(&Config::default());
    for key in ["provider", "model"] {
        let entry = snapshot
            .entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap();
        assert_eq!(entry.value, "");
        assert_eq!(entry.default, serde_json::Value::Null);
    }
}

/// A lone slash names no command. It must fail admission before any provider
/// request, like a missing model does, and never become a billed turn.
#[tokio::test]
async fn a_bare_slash_prompt_is_blocked_before_the_model_runs() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path());
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        serde_json::to_vec(&json!([{
            "reply": {
                "text": "must not be requested",
                "tool_calls": [],
                "usage": {
                    "input_tokens": 1,
                    "output_tokens": 1,
                    "cache_read_tokens": 0,
                    "cache_write_tokens": 0
                },
                "stop_reason": "end_turn"
            }
        }]))
        .unwrap(),
    )
    .unwrap();
    let config = Config {
        workspace: work,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        ..Default::default()
    };
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    for text in ["/", "  /  ", "/\n"] {
        let (tx, mut rx) = mpsc::channel(8);
        let error = app
            .prompt(text, tx, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(error, AppError::Config(ref message) if message == BARE_SLASH_PROMPT));
        let events = events(&mut rx);
        assert_eq!(events.len(), 2, "{events:?}");
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Finished { text, status, .. })
                if text.as_str() == BARE_SLASH_PROMPT && status == "failed"
        ));
    }
    assert!(
        app.display_records()
            .iter()
            .all(|record| record["type"] != "message"),
        "no turn was journaled"
    );
    app.shutdown().await.unwrap();
}
