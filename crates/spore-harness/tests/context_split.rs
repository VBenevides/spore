//! Record-level compaction preserves user instructions and complete tool groups.
use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::{ContextPass, SessionStore, checkpoint_transition, complete_context_groups};
use spore_harness::{
    config::ContextPruneConfig, context::ContextManager, pages, sessions::Session,
};
use spore_models::{
    Message, ModelError, ModelEvent, ModelInfo, Provider, Reply, Request, ToolCall, Usage,
    scripted::{ScriptedProvider, Step},
};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct WindowProvider(Arc<ScriptedProvider>);
#[async_trait]
impl Provider for WindowProvider {
    fn model(&self) -> ModelInfo {
        ModelInfo {
            context_tokens: 500_000,
            ..ModelInfo::default()
        }
    }
    async fn stream(
        &self,
        request: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        self.0.stream(request, events, cancel).await
    }
}
fn messages(groups: usize, chars: usize) -> Vec<Message> {
    let mut messages = vec![Message::user(
        "Implement the task. Never delete user files. Preserve Unicode 界.",
    )];
    for index in 0..groups {
        messages.push(Message::assistant(&Reply {
            tool_calls: vec![ToolCall {
                id: format!("tool-{index}"),
                name: "fixture".into(),
                arguments: json!({"index":index}),
            }],
            ..Default::default()
        }));
        messages.push(Message::tool(
            format!("tool-{index}"),
            "x".repeat(chars),
            false,
        ));
    }
    messages
}
fn request(messages: Vec<Message>) -> Request {
    Request {
        system: "Keep all host checks.".into(),
        messages: messages.into(),
        tools: vec![],
        max_output_tokens: 1024,
    }
}
fn fixture(steps: Vec<Step>) -> (ContextManager, Arc<ScriptedProvider>) {
    let script = Arc::new(ScriptedProvider::new(steps));
    let manager = ContextManager::new(Arc::new(WindowProvider(script.clone())))
        .with_context_prune(&ContextPruneConfig {
            enabled: false,
            ..Default::default()
        })
        .with_compact_threshold_percent(80)
        .with_compact_after_tokens(512_000)
        .with_compact_keep_recent_tokens(20_000);
    (manager, script)
}
fn summary() -> Step {
    Step {
        reply: Reply {
            text: "Confirmed actions, decisions, constraints and remaining work.".into(),
            ..Default::default()
        },
        ..Default::default()
    }
}
fn checkpoint_record(records: &[Value], history: &[Message], next: &[Message]) -> Value {
    let cut = checkpoint_transition(records, history, next)
        .unwrap()
        .unwrap();
    json!({"type":"context_checkpoint","through":cut.through,"active_from":cut.active_from,"summary":cut.summary,"preserved_users":cut.preserved_users})
}

#[tokio::test]
async fn at_400k_compacts_84_groups_keeps_20k_tail_and_reopens_twice() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","page_context_version":1}))
        .unwrap();
    let mut original = messages(84, 10_000);
    for message in &original {
        session
            .append(json!({"type":"message","message":message}))
            .unwrap();
    }
    session.append(json!({"type":"steering","prompt_id":2,"id":"constraint","text":"Do not change dependencies."})).unwrap();
    spore_agent::steering::append(&mut original[0], "Do not change dependencies.");
    let (manager, script) = fixture(vec![summary(), summary()]);
    assert_eq!(manager.compaction_limit(), 400_000);
    manager.observe(&Usage {
        input_tokens: 400_000,
        ..Default::default()
    });
    let before = request(original.clone());
    let compacted = manager
        .prepare(before.clone(), CancellationToken::new())
        .await
        .0
        .unwrap();
    assert_eq!(compacted.system, before.system);
    assert_eq!(compacted.messages[1], original[0]);
    assert_eq!(
        compacted
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .count(),
        1
    );
    assert!(complete_context_groups(&compacted.messages));
    assert!(compacted.messages[0].text.contains("without restarting"));
    let tail = &compacted.messages[2..];
    assert!(original.ends_with(tail));
    assert!(!tail.is_empty() && tail.len() < original.len());
    let tail_tokens = request(tail.to_vec()).estimated_tokens();
    assert!(tail_tokens <= 20_100, "tail estimate={tail_tokens}");
    assert!(
        tail_tokens > 15_000,
        "retain a useful recent tail, estimate={tail_tokens}"
    );
    session
        .append(checkpoint_record(
            session.records(),
            &original,
            &compacted.messages,
        ))
        .unwrap();
    assert_eq!(session.history().unwrap(), compacted.messages);
    assert_eq!(
        pages::index(session.records()).last().unwrap().archived,
        Some(false)
    );
    drop(session);
    let mut session = Session::open(&path).unwrap();
    let mut history = session.history().unwrap();
    assert_eq!(history, compacted.messages);
    session.append(json!({"type":"steering","prompt_id":2,"id":"later-constraint","text":"Also preserve permissions."})).unwrap();
    spore_agent::steering::append(&mut history[1], "Also preserve permissions.");
    let expected_user = history[1].clone();
    assert_eq!(session.history().unwrap(), history);
    // Append more complete groups to the same interaction, then compact again.
    for mut message in messages(12, 10_000).into_iter().skip(1) {
        for call in &mut message.tool_calls {
            call.id = format!("later-{}", call.id);
        }
        if let Some(id) = &mut message.tool_call_id {
            *id = format!("later-{id}");
        }
        session
            .append(json!({"type":"message","message":message}))
            .unwrap();
        history.push(message);
    }
    manager.observe(&Usage {
        input_tokens: 410_000,
        ..Default::default()
    });
    let second = manager
        .prepare(request(history.clone()), CancellationToken::new())
        .await
        .0
        .unwrap();
    assert_eq!(
        second
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .cloned()
            .collect::<Vec<_>>(),
        vec![expected_user]
    );
    session
        .append(checkpoint_record(
            session.records(),
            &history,
            &second.messages,
        ))
        .unwrap();
    drop(session);
    assert_eq!(
        Session::open(&path).unwrap().history().unwrap(),
        second.messages
    );
    assert_eq!(script.requests().len(), 2);
}

#[tokio::test]
async fn a_legacy_checkpoint_can_be_followed_by_a_record_level_cut() {
    let mut records = vec![
        json!({"type":"message","message":Message::user("legacy prompt")}),
        json!({"type":"message","message":Message::assistant_text("legacy answer")}),
    ];
    let active = messages(4, 40_000);
    records.extend(active.iter().map(|m| json!({"type":"message","message":m})));
    records.push(
        json!({"type":"context_checkpoint","through":1,"active_from":3,"summary":"legacy summary"}),
    );
    let history = pages::restore(&records).unwrap();
    let (manager, _) = fixture(vec![summary()]);
    manager.observe(&Usage {
        input_tokens: 400_000,
        ..Default::default()
    });
    let next = manager
        .prepare(request(history.clone()), CancellationToken::new())
        .await
        .0
        .unwrap();
    records.push(checkpoint_record(&records, &history, &next.messages));
    assert_eq!(pages::restore(&records).unwrap(), next.messages);
}

#[tokio::test]
async fn malformed_cuts_and_changed_user_instructions_are_rejected() {
    let original = messages(4, 40_000);
    let records = original
        .iter()
        .map(|m| json!({"type":"message","message":m}))
        .collect::<Vec<_>>();
    let (manager, _) = fixture(vec![summary()]);
    manager.observe(&Usage {
        input_tokens: 400_001,
        ..Default::default()
    });
    let next = manager
        .prepare(request(original.clone()), CancellationToken::new())
        .await
        .0
        .unwrap();
    let checkpoint = checkpoint_record(&records, &original, &next.messages);
    for corruption in [
        "tool_result",
        "user",
        "position",
        "through",
        "orphan",
        "pending",
    ] {
        let mut records = records.clone();
        let mut bad = checkpoint.clone();
        match corruption {
            "tool_result" => bad["active_from"] = json!(3),
            "user" => bad["preserved_users"][0]["text"] = json!("Changed instructions"),
            "position" => bad["active_from"] = json!(9999),
            "through" => bad["through"] = json!(2),
            "orphan" => {
                records[checkpoint["active_from"].as_u64().unwrap() as usize]["message"]["tool_call_id"] =
                    json!("missing")
            }
            "pending" => {
                records.pop();
            }
            _ => unreachable!(),
        }
        records.push(bad);
        assert!(pages::restore(&records).is_err(), "{corruption}");
    }
    let mut invalid = next.messages.clone();
    invalid[1].text = "Different user prompt".into();
    assert!(checkpoint_transition(&records, &original, &invalid).is_err());
    let orphan = vec![
        Message::assistant_text("summary"),
        original[0].clone(),
        original.last().unwrap().clone(),
    ];
    assert!(checkpoint_transition(&records, &original, &orphan).is_err());
    let mut committed = records.clone();
    committed.push(checkpoint);
    let mut duplicate = next.messages.clone();
    duplicate[0].text = "A different summary without removing more history".into();
    assert!(checkpoint_transition(&committed, &next.messages, &duplicate).is_err());
}

#[tokio::test]
async fn preserved_instructions_and_output_must_fit_before_a_checkpoint_is_committed() {
    let (manager, script) = fixture(vec![summary()]);
    let mut original = messages(3, 40_000);
    original[0] = Message::user("u".repeat(2_000_000));
    manager.observe(&Usage {
        input_tokens: 400_000,
        ..Default::default()
    });
    let error = manager
        .prepare(request(original), CancellationToken::new())
        .await
        .0
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("compacted context and output reservation")
    );
    assert_eq!(script.requests().len(), 1);
}

#[tokio::test]
async fn the_newest_oversized_group_stays_whole_without_repeated_summaries() {
    let (manager, script) = fixture(vec![summary()]);
    manager.observe(&Usage {
        input_tokens: 400_000,
        ..Default::default()
    });
    let original = request(messages(2, 100_000));
    let next = manager
        .prepare(original.clone(), CancellationToken::new())
        .await
        .0
        .unwrap();
    assert_eq!(&next.messages[2..], &original.messages[3..]);
    assert!(request(next.messages[2..].to_vec()).estimated_tokens() > 20_000);
    assert!(complete_context_groups(&next.messages));
    manager.observe(&Usage {
        input_tokens: 400_000,
        ..Default::default()
    });
    assert_eq!(
        manager
            .prepare(next.clone(), CancellationToken::new())
            .await
            .0
            .unwrap()
            .messages,
        next.messages
    );
    assert_eq!(script.requests().len(), 1);
    let (manager, script) = fixture(vec![]);
    let mut pending = original;
    pending.messages.pop();
    manager.observe(&Usage {
        input_tokens: 400_000,
        ..Default::default()
    });
    assert_eq!(
        manager
            .prepare(pending.clone(), CancellationToken::new())
            .await
            .0
            .unwrap()
            .messages,
        pending.messages
    );
    assert!(script.requests().is_empty(), "never split a pending group");
}

#[tokio::test]
async fn oversized_single_group_and_failed_summary_do_not_create_a_loop_or_checkpoint() {
    let (manager, script) = fixture(vec![]);
    manager.observe(&Usage {
        input_tokens: 400_000,
        ..Default::default()
    });
    let original = request(messages(1, 100_000));
    assert_eq!(
        manager
            .prepare(original.clone(), CancellationToken::new())
            .await
            .0
            .unwrap()
            .messages,
        original.messages
    );
    assert!(
        script.requests().is_empty(),
        "one indivisible group is not repeatedly summarized"
    );
    let (manager, script) = fixture(vec![Step {
        error: Some("summary unavailable".into()),
        ..Default::default()
    }]);
    manager.observe(&Usage {
        input_tokens: 400_000,
        ..Default::default()
    });
    let original = request(messages(3, 40_000));
    let records = original
        .messages
        .iter()
        .map(|m| json!({"type":"message","message":m}))
        .collect::<Vec<_>>();
    assert!(
        manager
            .prepare(original.clone(), CancellationToken::new())
            .await
            .0
            .is_err()
    );
    assert_eq!(pages::restore(&records).unwrap(), original.messages);
    assert_eq!(script.requests().len(), 1);
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        manager.prepare(original, cancel).await.0,
        Err(ModelError::Cancelled)
    ));
    assert_eq!(script.requests().len(), 1);
}

fn raw_session(messages: &[Message]) -> Vec<Value> {
    let mut records = vec![json!({"type":"session","page_context_version":1})];
    for message in messages {
        records.push(json!({"type":"message","message":message}));
    }
    records
}

fn summary_text(text: &str) -> Step {
    Step {
        reply: Reply {
            text: text.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[tokio::test]
async fn repeated_compaction_drops_older_archived_users_but_keeps_loaded_context() {
    let (manager, script) = fixture(vec![
        summary_text("first summary facts"),
        summary_text("second summary facts"),
    ]);
    let old = vec![
        Message::user("old loaded instruction"),
        Message::assistant_text("old answer"),
    ];
    let current = vec![
        Message::user("current loaded question"),
        Message::assistant_text("current answer"),
    ];
    let mut history = old.clone();
    history.extend(current.clone());
    let mut records = raw_session(&history);

    manager.observe(&Usage {
        input_tokens: 400_000,
        ..Default::default()
    });
    let first = manager
        .prepare(request(history.clone()), CancellationToken::new())
        .await
        .0
        .unwrap();
    assert_eq!(first.messages[1], old[0]);
    assert_eq!(&first.messages[2..], current.as_slice());
    assert!(
        first
            .messages
            .iter()
            .any(|m| m.role == "user" && m.text == old[0].text)
    );
    // The first summary covers the replaced prefix and keeps the complete
    // current interaction as the retained suffix.
    let first_summary_request = &script.requests()[0];
    let serialized = serde_json::to_string(first_summary_request).unwrap();
    assert!(serialized.contains("old answer"), "{serialized}");
    assert!(
        first_summary_request
            .messages
            .iter()
            .any(|m| m.role == "assistant" && m.text == "old answer")
    );
    records.push(checkpoint_record(&records, &history, &first.messages));
    assert_eq!(pages::restore(&records).unwrap(), first.messages);

    let new_interaction = vec![
        Message::user("new current question"),
        Message::assistant_text("new answer"),
    ];
    for message in &new_interaction {
        records.push(json!({"type":"message","message":message}));
    }
    let loaded = pages::restore(&records).unwrap();
    assert_eq!(
        loaded,
        first
            .messages
            .iter()
            .cloned()
            .chain(new_interaction.clone())
            .collect::<Vec<_>>()
    );

    manager.observe(&Usage {
        input_tokens: 410_000,
        ..Default::default()
    });
    let second = manager
        .prepare(request(loaded.clone()), CancellationToken::new())
        .await
        .0
        .unwrap();
    let second_serialized = serde_json::to_string(&second).unwrap();
    assert!(
        !second_serialized.contains("old loaded instruction"),
        "older archived user returned: {second_serialized}"
    );
    assert!(
        second.messages[0].text.contains("second summary facts"),
        "{:?}",
        second.messages
    );
    assert!(
        second
            .messages
            .iter()
            .any(|m| m.role == "user" && m.text == "current loaded question")
    );
    assert!(
        second.messages.ends_with(&new_interaction),
        "{:?}",
        second.messages
    );
    let second_summary = &script.requests()[1];
    let summary_input = serde_json::to_string(second_summary).unwrap();
    assert!(
        summary_input.contains("first summary facts"),
        "{summary_input}"
    );
    assert!(
        summary_input.contains("new current question"),
        "{summary_input}"
    );
    assert!(
        !summary_input.contains("old loaded instruction"),
        "archived user text entered the second summary: {summary_input}"
    );

    records.push(checkpoint_record(&records, &loaded, &second.messages));
    assert_eq!(pages::restore(&records).unwrap(), second.messages);
    assert!(
        !second
            .messages
            .iter()
            .any(|m| m.text == "old loaded instruction"),
        "{:?}",
        second.messages
    );
}

#[tokio::test]
async fn repeated_compaction_rejects_an_oversized_current_interaction() {
    let (manager, script) = fixture(vec![
        summary_text("first summary facts"),
        summary_text("second summary facts"),
    ]);
    let original = vec![
        Message::user("old instruction"),
        Message::assistant_text("old answer"),
        Message::user("loaded question"),
        Message::assistant_text("loaded answer"),
    ];
    let mut records = raw_session(&original);
    manager.observe(&Usage {
        input_tokens: 400_000,
        ..Default::default()
    });
    let first = manager
        .prepare(request(original.clone()), CancellationToken::new())
        .await
        .0
        .unwrap();
    records.push(checkpoint_record(&records, &original, &first.messages));
    let mut loaded = pages::restore(&records).unwrap();
    loaded.push(Message::user("u".repeat(2_000_000)));
    manager.observe(&Usage {
        input_tokens: 410_000,
        ..Default::default()
    });
    let error = manager
        .prepare(request(loaded), CancellationToken::new())
        .await
        .0
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("compacted context and output reservation"),
        "{error}"
    );
    assert_eq!(script.requests().len(), 2);
    assert_eq!(
        records
            .iter()
            .filter(|record| record["type"] == "context_checkpoint")
            .count(),
        1
    );
}

#[tokio::test]
async fn repeated_compaction_keeps_a_loaded_continuation_message() {
    let (manager, _script) = fixture(vec![
        summary_text("first summary"),
        summary_text("second summary"),
    ]);
    let original = vec![
        Message::user("first task"),
        Message::assistant_text("first answer"),
        Message::user("Continue the interrupted work"),
        Message::assistant_text("continued answer"),
    ];
    let records = vec![
        json!({"type":"session","page_context_version":1}),
        json!({"type":"message","message":original[0]}),
        json!({"type":"message","message":original[1]}),
        spore_agent::continuation::record("Continue the interrupted work"),
        json!({"type":"message","message":original[3]}),
    ];
    manager.observe(&Usage {
        input_tokens: 400_000,
        ..Default::default()
    });
    let first = manager
        .prepare(request(original.clone()), CancellationToken::new())
        .await
        .0
        .unwrap();
    let mut committed = records;
    committed.push(checkpoint_record(&committed, &original, &first.messages));
    assert_eq!(pages::restore(&committed).unwrap(), first.messages);
    let new_interaction = vec![
        Message::user("next question"),
        Message::assistant_text("next answer"),
    ];
    for message in &new_interaction {
        committed.push(json!({"type":"message","message":message}));
    }
    let loaded = pages::restore(&committed).unwrap();
    manager.observe(&Usage {
        input_tokens: 410_000,
        ..Default::default()
    });
    let second = manager
        .prepare(request(loaded.clone()), CancellationToken::new())
        .await
        .0
        .unwrap();
    assert!(
        second
            .messages
            .iter()
            .any(|m| m.text == "Continue the interrupted work")
    );
    assert!(
        second.messages.ends_with(&new_interaction),
        "{:?}",
        second.messages
    );
    committed.push(checkpoint_record(&committed, &loaded, &second.messages));
    assert_eq!(pages::restore(&committed).unwrap(), second.messages);
}

#[tokio::test]
async fn large_archived_loaded_user_is_dropped_before_the_next_record_limit() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","page_context_version":1}))
        .unwrap();
    let huge = "u".repeat(1_600_000);
    let history = vec![
        Message::user(huge.clone()),
        Message::assistant_text("old answer"),
        Message::user("current question"),
        Message::assistant_text("current answer"),
    ];
    for message in &history {
        session
            .append(json!({"type":"message","message":message}))
            .unwrap();
    }
    let (manager, _script) = fixture(vec![
        summary_text("first summary"),
        summary_text("second summary"),
    ]);
    manager.observe(&Usage {
        input_tokens: 400_000,
        ..Default::default()
    });
    let first = manager
        .prepare(request(history.clone()), CancellationToken::new())
        .await
        .0
        .unwrap();
    let first_checkpoint = checkpoint_record(session.records(), &history, &first.messages);
    assert!(serde_json::to_vec(&first_checkpoint).unwrap().len() < 2 * 1024 * 1024);
    session.append(first_checkpoint).unwrap();
    let new_interaction = vec![
        Message::user("new question"),
        Message::assistant_text("new answer"),
    ];
    for message in &new_interaction {
        session
            .append(json!({"type":"message","message":message}))
            .unwrap();
    }
    let loaded = session.history().unwrap();
    assert!(loaded.iter().any(|message| message.text == huge));
    manager.observe(&Usage {
        input_tokens: 410_000,
        ..Default::default()
    });
    let second = manager
        .prepare(request(loaded.clone()), CancellationToken::new())
        .await
        .0
        .unwrap();
    assert!(!second.messages.iter().any(|message| message.text == huge));
    let second_checkpoint = checkpoint_record(session.records(), &loaded, &second.messages);
    let serialized = serde_json::to_vec(&second_checkpoint).unwrap();
    assert!(serialized.len() < 64 * 1024, "{}", serialized.len());
    session.append(second_checkpoint).unwrap();
    assert_eq!(session.history().unwrap(), second.messages);
}
