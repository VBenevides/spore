use serde_json::{Value, json};
use spore_agent::native::{Composition, Source};
use spore_agent::{AgentError, SessionStore, complete_context_groups};
use spore_harness::{
    application::{AppError, Application, CompactionOutcome},
    config::Config,
    sessions::Session,
};
use spore_models::{Message, ModelError, Reply, ToolCall};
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

#[tokio::test]
async fn compaction_job_keeps_a_message_added_before_commit() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    let mut summary = script_with(json!({
        "text":"summary facts",
        "tool_calls":[],
        "usage":{"input_tokens":50,"output_tokens":10,"cache_read_tokens":0,"cache_write_tokens":0},
        "stop_reason":"end_turn"
    }))[0]
        .clone();
    summary["delay_ms"] = json!(400);
    std::fs::write(
        &script,
        json!([
            summary,
            {"reply":{
                "text":"third reply",
                "tool_calls":[],
                "usage":{"input_tokens":10,"output_tokens":5,"cache_read_tokens":0,"cache_write_tokens":0},
                "stop_reason":"end_turn"
            }}
        ])
        .to_string(),
    )
    .unwrap();
    write_session(
        &state,
        "compaction-job",
        &work,
        &history_with_older_interaction(),
    );

    let mut app = open(config(work, state, script), "compaction-job").await;
    let mut job = app.compaction_job().unwrap();
    let handle = tokio::spawn(async move { job.run(CancellationToken::new()).await });
    // Let the summary request take the delayed script step before the new
    // interaction starts.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let (tx, mut rx) = tokio::sync::mpsc::channel(128);
    app.prompt("new message", tx, CancellationToken::new())
        .await
        .unwrap();
    while rx.try_recv().is_ok() {}
    let report = handle.await.unwrap();
    let outcome = app.commit_compaction(report).unwrap();
    assert!(
        matches!(outcome, CompactionOutcome::Compacted { .. }),
        "{outcome:?}"
    );

    let messages = app.snapshot()["messages"].clone();
    let messages = messages.as_array().unwrap();
    let added = messages
        .iter()
        .position(|message| message["role"] == "user" && message["text"] == "new message")
        .unwrap_or_else(|| panic!("new message missing after compaction: {messages:?}"));
    assert!(added > 0, "summary must stay first: {messages:?}");
    assert!(
        messages[added + 1..]
            .iter()
            .any(|message| message["role"] == "assistant")
    );
    assert_eq!(checkpoint_records(&app).len(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn slim_manual_compaction_uses_the_active_view_not_journal_pages() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    let usage = |input: u64, output: u64| json!({"input_tokens":input,"output_tokens":output,"cache_read_tokens":0,"cache_write_tokens":0});
    std::fs::write(
        &script,
        json!([
            {"reply":{"text":"initial answer","tool_calls":[],"stop_reason":"end_turn","usage":usage(10,5)}},
            {"reply":{"text":"manual summary","tool_calls":[],"stop_reason":"end_turn","usage":usage(60,12)}},
            {"reply":{"text":"manual summary","tool_calls":[],"stop_reason":"end_turn","usage":usage(60,12)}},
            {"reply":{"text":"manual summary","tool_calls":[],"stop_reason":"end_turn","usage":usage(60,12)}},
            {"reply":{"text":"manual summary","tool_calls":[],"stop_reason":"end_turn","usage":usage(60,12)}},
            {"reply":{"text":"manual summary","tool_calls":[],"stop_reason":"end_turn","usage":usage(60,12)}}
        ])
        .to_string(),
    )
    .unwrap();
    let mut records = vec![];
    for n in 0..10 {
        records.push(user_message(&format!(
            "old page {n} {}",
            "word ".repeat(200)
        )));
        records.push(assistant_message(&format!(
            "old answer {n} {}",
            "word ".repeat(200)
        )));
    }
    write_session(&state, "slim-manual", &work, &records);
    let config = Config {
        agent_backend: Composition {
            preset: Source::Pi,
            ..Default::default()
        },
        compact_after_tokens: 10,
        compact_keep_recent_tokens: 100,
        ..config(work, state, script)
    };
    let mut app = open(config, "slim-manual").await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(128);
    app.prompt("new question", tx, CancellationToken::new())
        .await
        .unwrap();
    while rx.try_recv().is_ok() {}
    let before = app.display_records();
    let projections_before = before
        .iter()
        .filter(|record| record["type"] == "pi_session")
        .count();
    assert!(
        projections_before > 0,
        "the automatic pass must create the slim projection"
    );
    let pages_before = before
        .iter()
        .filter(|record| record["type"] == "message")
        .count();
    let usage_before = compaction_usage_records(&app).len();

    let outcome = app.compact_now(CancellationToken::new()).await.unwrap();
    let CompactionOutcome::Projected { usage } = outcome else {
        panic!("expected a slim projection compaction, got {outcome:?}");
    };
    assert!(!usage.is_empty());
    for entry in &usage {
        assert_eq!(entry.input_tokens, 60);
        assert_eq!(entry.output_tokens, 12);
    }

    let after = app.display_records();
    assert!(checkpoint_records(&app).is_empty());
    assert_eq!(
        after
            .iter()
            .filter(|record| record["type"] == "pi_session")
            .count(),
        projections_before + 1
    );
    assert_eq!(
        compaction_usage_records(&app).len(),
        usage_before + usage.len()
    );
    assert_eq!(
        after
            .iter()
            .filter(|record| record["type"] == "message")
            .count(),
        pages_before,
        "journal pages stay unchanged"
    );
    assert!(
        after.iter().any(|record| record["type"] == "message"
            && record["message"]["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("old page 0"))),
        "old pages remain in the journal"
    );
    let latest = after
        .iter()
        .rev()
        .find(|record| record["type"] == "pi_session")
        .unwrap();
    let messages = latest["data"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|entry| entry["type"] == "compaction")
        .unwrap()["messages"]
        .as_array()
        .unwrap();
    assert!(
        messages[0]["text"]
            .as_str()
            .unwrap()
            .contains("manual summary"),
        "{messages:?}"
    );
    assert!(
        !messages.iter().any(|message| message["text"]
            .as_str()
            .is_some_and(|text| text.contains("old page 0"))),
        "the active view excludes old pages: {messages:?}"
    );
    app.shutdown().await.unwrap();
}

fn slim_config(work: PathBuf, state: PathBuf, script: PathBuf) -> Config {
    Config {
        agent_backend: Composition {
            preset: Source::Pi,
            ..Default::default()
        },
        compact_after_tokens: 100_000,
        compact_keep_recent_tokens: 100_000,
        ..config(work, state, script)
    }
}

fn summary_step(text: &str, delay_ms: Option<u64>) -> Value {
    let mut step = json!({
        "reply": {
            "text": text,
            "tool_calls": [],
            "usage": {"input_tokens": 60, "output_tokens": 12, "cache_read_tokens": 0, "cache_write_tokens": 0},
            "stop_reason": "end_turn"
        }
    });
    if let Some(delay_ms) = delay_ms {
        step["delay_ms"] = json!(delay_ms);
    }
    step
}

#[tokio::test]
async fn slim_manual_compaction_compacts_older_short_interactions_below_keep_budget() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        json!([summary_step("manual summary", None)]).to_string(),
    )
    .unwrap();
    write_session(
        &state,
        "slim-short",
        &work,
        &[
            user_message("first question"),
            assistant_message("first answer"),
            user_message("second question"),
            assistant_message("second answer"),
        ],
    );
    let config = slim_config(work, state, script);
    let mut app = open(config.clone(), "slim-short").await;
    let outcome = app.compact_now(CancellationToken::new()).await.unwrap();
    let CompactionOutcome::Projected { usage } = outcome else {
        panic!("expected a slim projection compaction, got {outcome:?}");
    };
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].input_tokens, 60);
    assert_eq!(usage[0].output_tokens, 12);
    let records = app.display_records();
    assert!(checkpoint_records(&app).is_empty());
    let projections = records
        .iter()
        .filter(|record| record["type"] == "pi_session")
        .collect::<Vec<_>>();
    assert_eq!(projections.len(), 1);
    let messages = projections[0]["data"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["type"] == "compaction")
        .unwrap()["messages"]
        .as_array()
        .unwrap();
    assert!(
        messages[0]["text"]
            .as_str()
            .unwrap()
            .contains("manual summary")
    );
    assert!(
        messages
            .iter()
            .any(|message| message["text"] == "second question")
    );
    assert!(
        messages
            .iter()
            .any(|message| message["text"] == "second answer")
    );
    assert!(
        !messages
            .iter()
            .any(|message| message["text"] == "first question")
    );
    assert!(
        !messages
            .iter()
            .any(|message| message["text"] == "first answer")
    );
    let snapshot = app.snapshot();
    let estimate = snapshot["context_used"].as_u64().unwrap();
    assert!(estimate > 0);
    assert_eq!(snapshot["context_estimated"], true);
    assert_eq!(
        projections[0]["context_tokens"].as_u64().unwrap(),
        estimate,
        "the projection records the estimate"
    );
    app.shutdown().await.unwrap();
    drop(app);
    let mut reopened = open(config, "slim-short").await;
    let restored = reopened.snapshot();
    assert_eq!(restored["context_used"], json!(estimate));
    assert_eq!(restored["context_estimated"], true);
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn slim_manual_compaction_single_interaction_is_noop_without_a_request() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    std::fs::write(&script, b"[]").unwrap();
    write_session(
        &state,
        "slim-one",
        &work,
        &[
            user_message("only question"),
            assistant_message("only answer"),
        ],
    );
    let mut app = open(slim_config(work, state, script), "slim-one").await;
    let before = app.snapshot();
    let outcome = app.compact_now(CancellationToken::new()).await.unwrap();
    assert!(matches!(outcome, CompactionOutcome::Nothing));
    assert!(checkpoint_records(&app).is_empty());
    assert!(
        app.display_records()
            .iter()
            .all(|record| record["type"] != "pi_session")
    );
    assert_eq!(before["messages"], app.snapshot()["messages"]);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn slim_manual_compaction_keeps_tool_groups_in_the_latest_interaction() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        json!([summary_step("manual summary", None)]).to_string(),
    )
    .unwrap();
    let assistant = Message::assistant(&Reply {
        tool_calls: vec![ToolCall {
            id: "call-1".into(),
            name: "fixture".into(),
            arguments: json!({}),
        }],
        ..Default::default()
    });
    let tool = serde_json::to_value(Message::tool("call-1", "fixture result", false)).unwrap();
    write_session(
        &state,
        "slim-tools",
        &work,
        &[
            user_message("old question"),
            assistant_message("old answer"),
            user_message("current question"),
            json!({"type":"message","message":serde_json::to_value(assistant).unwrap()}),
            json!({"type":"tool_outcome","id":"call-1","message":tool}),
        ],
    );
    let mut app = open(slim_config(work, state, script), "slim-tools").await;
    let outcome = app.compact_now(CancellationToken::new()).await.unwrap();
    assert!(matches!(outcome, CompactionOutcome::Projected { .. }));
    let records = app.display_records();
    let latest = records
        .iter()
        .rev()
        .find(|record| record["type"] == "pi_session")
        .unwrap();
    let messages: Vec<Message> = serde_json::from_value(
        latest["data"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["type"] == "compaction")
            .unwrap()["messages"]
            .clone(),
    )
    .unwrap();
    assert!(complete_context_groups(&messages));
    assert!(
        messages
            .iter()
            .any(|message| message.tool_call_id.as_deref() == Some("call-1"))
    );
    assert!(
        messages
            .iter()
            .any(|message| !message.tool_calls.is_empty())
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn slim_manual_compaction_cancel_leaves_view_and_records_unchanged() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        json!([summary_step("manual summary", Some(1_000))]).to_string(),
    )
    .unwrap();
    write_session(
        &state,
        "slim-cancel",
        &work,
        &[
            user_message("first question"),
            assistant_message("first answer"),
            user_message("second question"),
            assistant_message("second answer"),
        ],
    );
    let mut app = open(slim_config(work, state, script), "slim-cancel").await;
    let before = app.snapshot();
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let stopper = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        trigger.cancel();
    });
    let outcome = app.compact_now(cancel).await;
    stopper.await.unwrap();
    assert!(
        matches!(outcome, Err(AppError::Model(ModelError::Cancelled))),
        "{outcome:?}"
    );
    assert!(
        app.display_records()
            .iter()
            .all(|record| record["type"] != "pi_session")
    );
    assert_eq!(before["messages"], app.snapshot()["messages"]);
    app.shutdown().await.unwrap();
}

fn wide_config(work: PathBuf, state: PathBuf, script: PathBuf) -> Config {
    Config {
        compact_reserve_tokens: 1_000_000,
        compact_threshold_percent: 100,
        compact_after_tokens: 1_000_000,
        ..config(work, state, script)
    }
}

fn slim_wide_config(work: PathBuf, state: PathBuf, script: PathBuf) -> Config {
    Config {
        agent_backend: Composition {
            preset: Source::Pi,
            ..Default::default()
        },
        ..wide_config(work, state, script)
    }
}

fn prompt_step(text: &str) -> Value {
    json!({
        "reply": {
            "text": text,
            "tool_calls": [],
            "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_tokens": 0, "cache_write_tokens": 0},
            "stop_reason": "end_turn"
        }
    })
}

#[tokio::test]
async fn regular_manual_commit_rejects_a_prompt_that_overflows_the_window() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        json!([
            summary_step("summary facts", Some(400)),
            prompt_step("prompt answer")
        ])
        .to_string(),
    )
    .unwrap();
    write_session(
        &state,
        "regular-overflow",
        &work,
        &history_with_older_interaction(),
    );
    let mut app = open(wide_config(work, state, script), "regular-overflow").await;
    let mut job = app.compaction_job().unwrap();
    let handle = tokio::spawn(async move { job.run(CancellationToken::new()).await });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(128);
    let huge = "x".repeat(112_000);
    app.prompt(&huge, tx, CancellationToken::new())
        .await
        .unwrap();
    while rx.try_recv().is_ok() {}
    let report = handle.await.unwrap();
    let outcome = app.commit_compaction(report);
    assert!(
        matches!(
            outcome,
            Err(AppError::Agent(AgentError::ContextRecovery { .. }))
        ),
        "{outcome:?}"
    );
    assert!(checkpoint_records(&app).is_empty());
    assert_eq!(compaction_usage_records(&app).len(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn slim_manual_commit_rejects_a_prompt_that_overflows_the_window() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        json!([
            summary_step("summary facts", Some(400)),
            prompt_step("prompt answer")
        ])
        .to_string(),
    )
    .unwrap();
    write_session(
        &state,
        "slim-overflow",
        &work,
        &[
            user_message("first question"),
            assistant_message("first answer"),
            user_message("second question"),
            assistant_message("second answer"),
        ],
    );
    let mut app = open(slim_wide_config(work, state, script), "slim-overflow").await;
    let mut job = app.compaction_job().unwrap();
    let handle = tokio::spawn(async move { job.run(CancellationToken::new()).await });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(128);
    let huge = "x".repeat(112_000);
    app.prompt(&huge, tx, CancellationToken::new())
        .await
        .unwrap();
    while rx.try_recv().is_ok() {}
    let report = handle.await.unwrap();
    let outcome = app.commit_compaction(report);
    assert!(
        matches!(
            outcome,
            Err(AppError::Agent(AgentError::ContextRecovery { .. }))
        ),
        "{outcome:?}"
    );
    assert!(
        app.display_records()
            .iter()
            .all(|record| record["type"] != "pi_session")
    );
    assert_eq!(compaction_usage_records(&app).len(), 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn slim_manual_summary_retries_empty_or_truncated_replies() {
    for (bad_text, bad_stop, bad_truncated) in
        [("", "end_turn", false), ("partial summary", "length", true)]
    {
        let root = tempfile::tempdir().unwrap();
        let work = workspace(root.path(), "work");
        let state = state_dir(root.path());
        let script = root.path().join("script.json");
        let bad = json!({
            "reply": {
                "text": bad_text,
                "tool_calls": [],
                "stop_reason": bad_stop,
                "truncated": bad_truncated,
                "usage": {"input_tokens": 10, "output_tokens": 2, "cache_read_tokens": 0, "cache_write_tokens": 0}
            }
        });
        std::fs::write(
            &script,
            json!([bad, summary_step("complete summary", None)]).to_string(),
        )
        .unwrap();
        write_session(
            &state,
            "slim-retry",
            &work,
            &[
                user_message("first question"),
                assistant_message("first answer"),
                user_message("second question"),
                assistant_message("second answer"),
            ],
        );
        let mut app = open(slim_config(work, state, script), "slim-retry").await;
        let outcome = app.compact_now(CancellationToken::new()).await.unwrap();
        let CompactionOutcome::Projected { usage } = outcome else {
            panic!("expected a slim projection compaction, got {outcome:?}");
        };
        assert_eq!(usage.len(), 2, "{bad_text:?}");
        assert_eq!(usage[0].input_tokens, 10);
        assert_eq!(usage[1].input_tokens, 60);
        assert_eq!(compaction_usage_records(&app).len(), 2);
        let records = app.display_records();
        let latest = records
            .iter()
            .rev()
            .find(|record| record["type"] == "pi_session")
            .unwrap();
        let messages = latest["data"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|entry| entry["type"] == "compaction")
            .unwrap()["messages"]
            .as_array()
            .unwrap();
        assert!(
            messages[0]["text"]
                .as_str()
                .unwrap()
                .contains("complete summary"),
            "{messages:?}"
        );
        app.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn slim_manual_summary_with_two_bad_replies_keeps_usage_and_no_projection() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    let bad = json!({
        "reply": {
            "text": "partial summary",
            "tool_calls": [],
            "stop_reason": "length",
            "truncated": true,
            "usage": {"input_tokens": 10, "output_tokens": 2, "cache_read_tokens": 0, "cache_write_tokens": 0}
        }
    });
    std::fs::write(&script, json!([bad.clone(), bad]).to_string()).unwrap();
    write_session(
        &state,
        "slim-bad",
        &work,
        &[
            user_message("first question"),
            assistant_message("first answer"),
            user_message("second question"),
            assistant_message("second answer"),
        ],
    );
    let mut app = open(slim_config(work, state, script), "slim-bad").await;
    let outcome = app.compact_now(CancellationToken::new()).await;
    assert!(
        matches!(
            outcome,
            Err(AppError::Model(ModelError::Invalid(ref message)))
                if message.contains("complete nonempty text summary")
        ),
        "{outcome:?}"
    );
    assert_eq!(compaction_usage_records(&app).len(), 2);
    assert!(
        app.display_records()
            .iter()
            .all(|record| record["type"] != "pi_session")
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn slim_manual_summary_cancel_during_retry_leaves_no_projection() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "work");
    let state = state_dir(root.path());
    let script = root.path().join("script.json");
    let bad = json!({
        "reply": {
            "text": "",
            "tool_calls": [],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 2, "cache_read_tokens": 0, "cache_write_tokens": 0}
        }
    });
    std::fs::write(
        &script,
        json!([bad, summary_step("complete summary", Some(1_000))]).to_string(),
    )
    .unwrap();
    write_session(
        &state,
        "slim-retry-cancel",
        &work,
        &[
            user_message("first question"),
            assistant_message("first answer"),
            user_message("second question"),
            assistant_message("second answer"),
        ],
    );
    let mut app = open(slim_config(work, state, script), "slim-retry-cancel").await;
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let stopper = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        trigger.cancel();
    });
    let outcome = app.compact_now(cancel).await;
    stopper.await.unwrap();
    assert!(
        matches!(outcome, Err(AppError::Model(ModelError::Cancelled))),
        "{outcome:?}"
    );
    assert_eq!(compaction_usage_records(&app).len(), 1);
    assert!(
        app.display_records()
            .iter()
            .all(|record| record["type"] != "pi_session")
    );
    app.shutdown().await.unwrap();
}
