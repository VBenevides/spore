//! Long active interactions must remain valid at checkpoint and replay boundaries.
use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::{
    Agent, AgentEvent, ContextPass, SessionStore, Tool, Turn, checkpoint_transition,
};
use spore_harness::{
    config::ContextPruneConfig, context::ContextManager, pages, sessions::Session,
};
use spore_models::{
    Message, Reply, Request, ToolCall, ToolDefinition, Usage,
    scripted::{ScriptedProvider, Step},
};
use spore_policy::{ExecutionEnvironment, ExecutionError, Mode, ToolPolicy, fake::FakeEnvironment};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn tool_reply(id: &str) -> Reply {
    Reply {
        tool_calls: vec![ToolCall {
            id: id.into(),
            name: "fixture".into(),
            arguments: json!({}),
        }],
        ..Default::default()
    }
}

fn interaction(prompt: &str, count: usize) -> Vec<Message> {
    let mut messages = vec![Message::user(prompt)];
    for index in 0..count {
        let id = format!("{prompt}-{index}");
        messages.push(Message::assistant(&tool_reply(&id)));
        messages.push(Message::tool(id, "result ".repeat(256), false));
    }
    messages.push(Message::assistant_text(
        "Current progress must stay verbatim.",
    ));
    messages
}

fn summaries() -> Arc<ScriptedProvider> {
    Arc::new(ScriptedProvider::new(vec![Step {
        reply: Reply {
            text: "Older work summarized.".into(),
            ..Default::default()
        },
        ..Default::default()
    }]))
}

#[tokio::test]
async fn all_compaction_paths_keep_a_long_current_interaction_complete() {
    for mode in ["manual", "automatic", "forced", "speculative"] {
        for has_older in [false, true] {
            let provider = summaries();
            let manager = ContextManager::new(provider.clone())
                .with_context_prune(&ContextPruneConfig {
                    enabled: false,
                    ..Default::default()
                })
                .with_compact_reserve_tokens(0)
                .with_compact_threshold_percent(100)
                .with_compact_after_tokens(0)
                .with_compact_parallel_prepare(false)
                .with_compact_keep_recent_tokens(64);
            let retained = interaction("current task", 6);
            let mut messages = if has_older {
                interaction("old task", 1)
            } else {
                vec![]
            };
            let split = messages.len();
            messages.extend(retained.clone());
            let request = Request {
                system: "fixture".into(),
                messages,
                tools: vec![],
                max_output_tokens: 100,
            };
            let original = request.clone();
            let records = request
                .messages
                .iter()
                .map(|message| json!({"type":"message", "message":message}))
                .collect::<Vec<_>>();
            let result = match mode {
                "forced" => manager
                    .recover(request, CancellationToken::new())
                    .await
                    .0
                    .unwrap()
                    .unwrap_or_else(|| original.clone()),
                "automatic" => {
                    manager.observe(&Usage {
                        input_tokens: 120_000,
                        ..Default::default()
                    });
                    manager
                        .prepare(request, CancellationToken::new())
                        .await
                        .0
                        .unwrap()
                }
                "speculative" => {
                    manager.observe(&Usage {
                        input_tokens: 22_000,
                        ..Default::default()
                    });
                    let prepared = manager
                        .speculate(&request, CancellationToken::new())
                        .await
                        .0
                        .unwrap();
                    assert_eq!(
                        prepared,
                        has_older.then_some(split),
                        "{mode}, older={has_older}"
                    );
                    manager.compact_next();
                    manager
                        .prepare(request, CancellationToken::new())
                        .await
                        .0
                        .unwrap()
                }
                _ => {
                    manager.compact_next();
                    manager
                        .prepare(request, CancellationToken::new())
                        .await
                        .0
                        .unwrap()
                }
            };
            assert!(
                result.messages.ends_with(&retained),
                "{mode}, older={has_older}"
            );
            let checkpoint = checkpoint_transition(&records, &original.messages, &result.messages)
                .unwrap_or_else(|error| panic!("{mode}, older={has_older}: {error}"));
            if has_older {
                let checkpoint = checkpoint.unwrap();
                assert_eq!(checkpoint.through, 1);
                assert_eq!(checkpoint.active_from, split as u64 + 1);
                assert_eq!(result.messages.len(), retained.len() + 1);
                assert_eq!(provider.requests().len(), 1);
                assert_eq!(
                    provider.requests()[0].messages[..split],
                    original.messages[..split]
                );
            } else {
                assert!(checkpoint.is_none());
                assert_eq!(result.messages, original.messages);
                assert!(provider.requests().is_empty());
            }
        }
    }
}

struct FixtureTool;
#[async_trait]
impl Tool for FixtureTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "fixture".into(),
            description: "Read-only fixture output".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn read_only(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        Ok("result ".repeat(256))
    }
}

#[tokio::test]
async fn long_tool_turn_completes_and_reopens_without_partial_checkpoints() {
    for has_older in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("session.jsonl");
        let mut store = Session::create_new(&path).unwrap();
        store
            .append(json!({"type":"session", "page_context_version":1}))
            .unwrap();
        let mut history = if has_older {
            interaction("old task", 1)
        } else {
            vec![]
        };
        for message in &history {
            store
                .append(json!({"type":"message", "message":message}))
                .unwrap();
        }
        let provider = Arc::new(ScriptedProvider::new(
            (0..3)
                .map(|index| Step {
                    reply: tool_reply(&format!("current-{index}")),
                    ..Default::default()
                })
                .chain([Step {
                    reply: Reply {
                        text: "All work complete.".into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }])
                .collect(),
        ));
        let summaries = summaries();
        let manager = Arc::new(
            ContextManager::new(summaries.clone())
                .with_context_prune(&ContextPruneConfig {
                    enabled: false,
                    ..Default::default()
                })
                .with_compact_keep_recent_tokens(64)
                .with_compact_after_tokens(1),
        );
        let agent = Agent::new(
            provider.clone(),
            vec![Arc::new(FixtureTool)],
            Arc::new(FakeEnvironment::default()),
            ToolPolicy::new(Mode::Act, ["fixture"]),
        )
        .unwrap()
        .with_context(manager);
        let (tx, mut rx) = mpsc::channel(256);
        let result = agent
            .run(
                Turn {
                    system: "fixture",
                    prompt: "current task",
                    history: &mut history,
                    store: &mut store,
                },
                tx,
                CancellationToken::new(),
            )
            .await;
        assert_eq!(
            result.unwrap_or_else(|error| panic!("older={has_older}: {error}")),
            "All work complete."
        );
        assert_eq!(provider.requests().len(), 4);
        assert_eq!(summaries.requests().len(), usize::from(has_older));
        assert_eq!(
            store
                .records()
                .iter()
                .filter(|record| record["type"] == "context_checkpoint")
                .count(),
            usize::from(has_older)
        );
        let current_start = history
            .iter()
            .position(|message| message.role == "user" && message.text == "current task")
            .unwrap();
        assert_eq!(history.len() - current_start, 8);
        for index in 0..3 {
            assert_eq!(
                history[current_start + 2 + 2 * index],
                Message::tool(format!("current-{index}"), "result ".repeat(256), false)
            );
        }
        assert_eq!(pages::restore(store.records()).unwrap(), history);
        let mut finished = false;
        while let Ok(event) = rx.try_recv() {
            if let AgentEvent::Finished { status, text, .. } = event {
                assert_eq!(status, "completed");
                assert_eq!(text, "All work complete.");
                finished = true;
            }
        }
        assert!(finished);
        drop(store);
        let reopened = Session::open(&path).unwrap();
        assert_eq!(reopened.history().unwrap(), history);
        assert_eq!(
            pages::index(reopened.records()).last().unwrap().archived,
            Some(false)
        );
    }
}
