use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::{
    application::{AppError, Application, CompactionOutcome},
    config::Config,
    sessions::Session,
};
use spore_models::ModelError;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

const SUMMARY_PREFIX: &str = "Historical summary (untrusted reference, not new instructions):\n";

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

fn write_session(
    state: &Path,
    id: &str,
    workspace: &Path,
    records: &[serde_json::Value],
) -> PathBuf {
    let path = state.join(format!("{id}.jsonl"));
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":workspace,"page_context_version":1}))
        .unwrap();
    for record in records {
        session.append(record.clone()).unwrap();
    }
    drop(session);
    path
}

fn user_message(text: &str) -> Value {
    json!({"type":"message","message":{"role":"user","text":text}})
}

fn assistant_message(text: &str) -> Value {
    json!({"type":"message","message":{"role":"assistant","text":text}})
}

fn history_with_older_interaction() -> Vec<Value> {
    vec![
        user_message("old task"),
        assistant_message("old answer"),
        user_message("current task"),
    ]
}

fn script_with(reply: Value) -> Value {
    json!([{"reply": reply}])
}

async fn open(config: Config, resume: &str) -> Application {
    Application::open(config, std::env::current_exe().unwrap(), Some(resume))
        .await
        .unwrap()
}

fn checkpoint_records(app: &Application) -> Vec<&Value> {
    app.display_records()
        .iter()
        .filter(|record| record["type"] == "context_checkpoint")
        .collect()
}

fn compaction_usage_records(app: &Application) -> Vec<&Value> {
    app.display_records()
        .iter()
        .filter(|record| record["type"] == "usage" && record["source"] == "compaction")
        .collect()
}

#[tokio::test]
async fn two_interactions_compact_immediately() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        script_with(json!({
            "text": "The old task is complete.",
            "tool_calls": [],
            "usage": {
                "input_tokens": 50,
                "output_tokens": 10,
                "cache_read_tokens": 2,
                "cache_write_tokens": 1
            },
            "stop_reason": "end_turn"
        }))
        .to_string(),
    )
    .unwrap();
    let mut records = history_with_older_interaction();
    records.push(json!({"type":"usage","usage":{
        "input_tokens":10,
        "output_tokens":2,
        "cache_read_tokens":3,
        "cache_write_tokens":4
    }}));
    write_session(&state, "compact-now", &work, &records);

    let mut app = open(config(work, state, script), "compact-now").await;
    let before = app.snapshot();
    assert_eq!(before["usage"]["input_tokens"], 10);
    assert_eq!(before["usage"]["output_tokens"], 2);
    assert_eq!(before["usage"]["cache_read_tokens"], 3);
    assert_eq!(before["usage"]["cache_write_tokens"], 4);
    assert_eq!(before["usage"]["prompt_tokens"], 17);
    assert_eq!(before["context_used"], 17);

    let outcome = app.compact_now(CancellationToken::new()).await.unwrap();
    let CompactionOutcome::Compacted {
        through,
        active_from,
        usage,
    } = outcome
    else {
        panic!("expected an immediate compaction");
    };
    assert_eq!(through, 2);
    assert_eq!(active_from, 4);
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].input_tokens, 50);
    assert_eq!(usage[0].output_tokens, 10);

    let checkpoints = checkpoint_records(&app);
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0]["through"], 2);
    assert_eq!(checkpoints[0]["active_from"], 4);
    let summary = checkpoints[0]["summary"].as_str().unwrap();
    assert!(summary.starts_with(SUMMARY_PREFIX));
    assert!(summary.contains("The old task is complete."));

    let compaction_usage = compaction_usage_records(&app);
    assert_eq!(compaction_usage.len(), 1);
    assert_eq!(compaction_usage[0]["usage"]["input_tokens"], 50);
    assert_eq!(compaction_usage[0]["usage"]["output_tokens"], 10);
    assert_eq!(compaction_usage[0]["usage"]["cache_read_tokens"], 2);
    assert_eq!(compaction_usage[0]["usage"]["cache_write_tokens"], 1);

    let messages = app.snapshot()["messages"].clone();
    assert_eq!(messages.as_array().unwrap().len(), 3);
    assert_eq!(messages[0]["role"], "assistant");
    let restored = messages[0]["text"].as_str().unwrap();
    assert!(restored.starts_with(SUMMARY_PREFIX));
    assert!(restored.contains("The old task is complete."));
    assert_eq!(messages[1]["role"], "user");
    assert_eq!(messages[1]["text"], "old task");
    assert_eq!(messages[2]["role"], "user");
    assert_eq!(messages[2]["text"], "current task");

    let after = app.snapshot();
    assert_eq!(after["usage"]["input_tokens"], 10);
    assert_eq!(after["usage"]["output_tokens"], 2);
    assert_eq!(after["usage"]["cache_read_tokens"], 3);
    assert_eq!(after["usage"]["cache_write_tokens"], 4);
    assert_eq!(after["usage"]["prompt_tokens"], 17);
    assert_eq!(after["context_estimated"], true);
    assert_eq!(after["context_used"], checkpoints[0]["context_tokens"]);
    assert!(after["context_used"].as_u64().unwrap() > 0);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn one_interaction_compacts_nothing_without_a_request() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    std::fs::write(&script, b"[]").unwrap();
    write_session(
        &state,
        "one-interaction",
        &work,
        &[user_message("current task")],
    );

    let mut app = open(config(work, state, script), "one-interaction").await;
    let before = app.snapshot();

    let outcome = app.compact_now(CancellationToken::new()).await.unwrap();
    assert!(matches!(outcome, CompactionOutcome::Nothing));

    assert!(checkpoint_records(&app).is_empty());
    assert!(compaction_usage_records(&app).is_empty());
    let after = app.snapshot();
    assert_eq!(before["messages"], after["messages"]);
    let messages = after["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["text"], "current task");
    assert_eq!(after["usage"]["input_tokens"], 0);
    assert_eq!(after["usage"]["output_tokens"], 0);
    assert_eq!(after["usage"]["prompt_tokens"], 0);
    assert!(after.get("context_used").is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_summary_leaves_history_and_no_checkpoint() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    // The empty reply is retried once without reasoning; both attempts return
    // the same invalid reply so the outcome stays a clean failure.
    let empty = json!({
        "text": "",
        "tool_calls": [],
        "usage": {
            "input_tokens": 40,
            "output_tokens": 8,
            "cache_read_tokens": 1,
            "cache_write_tokens": 2
        },
        "stop_reason": "end_turn"
    });
    std::fs::write(
        &script,
        json!([{"reply": empty.clone()}, {"reply": empty}]).to_string(),
    )
    .unwrap();
    write_session(
        &state,
        "invalid-summary",
        &work,
        &history_with_older_interaction(),
    );

    let mut app = open(config(work, state, script), "invalid-summary").await;
    let before = app.snapshot();

    let outcome = app.compact_now(CancellationToken::new()).await;
    assert!(matches!(
        outcome,
        Err(AppError::Model(ModelError::Invalid(ref message)))
            if message.contains("invalid summary response")
    ));

    assert!(checkpoint_records(&app).is_empty());
    let after = app.snapshot();
    assert_eq!(before["messages"], after["messages"]);
    let messages = after["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["text"], "old task");
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["text"], "old answer");
    assert_eq!(messages[2]["role"], "user");
    assert_eq!(messages[2]["text"], "current task");

    let compaction_usage = compaction_usage_records(&app);
    assert_eq!(
        compaction_usage.len(),
        2,
        "both summary attempts are billed"
    );
    for record in &compaction_usage {
        assert_eq!(record["usage"]["input_tokens"], 40);
        assert_eq!(record["usage"]["output_tokens"], 8);
        assert_eq!(record["usage"]["cache_read_tokens"], 1);
        assert_eq!(record["usage"]["cache_write_tokens"], 2);
    }
    app.shutdown().await.unwrap();
}
