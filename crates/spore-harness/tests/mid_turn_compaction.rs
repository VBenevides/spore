//! A long interaction is compacted while it runs, and a context-limit recovery
//! is never reported as a user cancellation.
use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::{
    Agent, AgentError, SessionStore, Tool, Turn,
    native::{Composition, Source},
};
use spore_harness::{config::Config, context::ContextManager, native, pages, sessions::Session};
use spore_models::{
    Message, ModelError, ModelEvent, ModelInfo, Provider, Reply, Request, ToolCall, ToolDefinition,
};
use spore_policy::{ExecutionEnvironment, ExecutionError, Mode, ToolPolicy, fake::FakeEnvironment};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct Scripted {
    main: Mutex<VecDeque<Result<Reply, ModelError>>>,
    requests: Mutex<Vec<Request>>,
}
#[async_trait]
impl Provider for Scripted {
    fn model(&self) -> ModelInfo {
        ModelInfo {
            context_tokens: 100_000,
            output_tokens: 4_096,
            ..Default::default()
        }
    }
    async fn stream(
        &self,
        request: Request,
        _: mpsc::Sender<ModelEvent>,
        _: CancellationToken,
    ) -> Result<Reply, ModelError> {
        if request.tools.is_empty()
            || request
                .messages
                .last()
                .is_some_and(|message| message.text.contains("Output only the summary."))
        {
            return Ok(Reply {
                text: "A short offline summary.".into(),
                ..Default::default()
            });
        }
        self.requests.lock().unwrap().push(request);
        self.main.lock().unwrap().pop_front().expect("script")
    }
}
struct Big;
#[async_trait]
impl Tool for Big {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "read".into(),
            description: "Return a large result".into(),
            parameters: json!({"type":"object","properties":{}}),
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
        Ok("large output ".repeat(400))
    }
}
#[derive(Default)]
struct Memory(Vec<Value>);
impl SessionStore for Memory {
    fn records(&self) -> &[Value] {
        &self.0
    }
    fn append(&mut self, record: Value) -> std::io::Result<()> {
        self.0.push(record);
        Ok(())
    }
}
fn done() -> Result<Reply, ModelError> {
    Ok(Reply {
        text: "done".into(),
        ..Default::default()
    })
}
async fn run(
    loop_source: Source,
    context_source: Source,
    after: usize,
    main: Vec<Result<Reply, ModelError>>,
) -> (Result<String, AgentError>, bool, Vec<Request>, Memory) {
    let provider = Arc::new(Scripted {
        main: Mutex::new(main.into()),
        requests: Mutex::new(vec![]),
    });
    let config = Config {
        compact_after_tokens: after,
        compact_keep_recent_tokens: 64,
        agent_backend: Composition {
            agent_loop: Some(loop_source),
            context: Some(context_source),
            ..Default::default()
        },
        ..Default::default()
    };
    let regular = Arc::new(
        ContextManager::new(provider.clone())
            .with_compact_after_tokens(config.compact_after_tokens)
            .with_compact_keep_recent_tokens(config.compact_keep_recent_tokens),
    );
    let pass = native::context(&config, provider.clone(), regular).unwrap();
    let agent = Agent::new(
        provider.clone(),
        vec![Arc::new(Big)],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["read"]),
    )
    .unwrap()
    .with_context(pass)
    .with_native_composition(config.agent_backend);
    let (tx, mut rx) = mpsc::channel(256);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let mut history = vec![
        Message::user("old request ".repeat(200)),
        Message::assistant_text("old answer ".repeat(200)),
    ];
    let mut store = Memory::default();
    store
        .append(json!({"type":"session","page_context_version":1}))
        .unwrap();
    for message in &history {
        store
            .append(json!({"type":"message","message":message}))
            .unwrap();
    }
    let cancel = CancellationToken::new();
    let result = agent
        .run(
            Turn {
                system: "main",
                prompt: "next request",
                history: &mut history,
                store: &mut store,
            },
            tx,
            cancel.clone(),
        )
        .await;
    drain.await.unwrap();
    let requests = provider.requests.lock().unwrap().clone();
    (result, cancel.is_cancelled(), requests, store)
}

#[tokio::test]
async fn long_interaction_compacts_midway_and_continues() {
    for loop_source in [Source::Spore, Source::Pi] {
        for context_source in [Source::Spore, Source::Pi] {
            let label = format!("{loop_source:?}/{context_source:?}");
            let call = Ok(Reply {
                tool_calls: vec![ToolCall {
                    id: "call-1".into(),
                    name: "read".into(),
                    arguments: json!({}),
                }],
                ..Default::default()
            });
            let (result, _, requests, store) =
                run(loop_source, context_source, 1_800, vec![call, done()]).await;
            assert_eq!(result.expect(&label), "done", "{label}");
            assert_eq!(requests.len(), 2, "{label}");
            assert_eq!(
                requests[1].messages.last().unwrap().text,
                "Continue your task",
                "{label}"
            );
            assert!(
                store
                    .0
                    .iter()
                    .any(|record| record["type"] == "continuation"),
                "{label}"
            );
        }
    }
}

#[tokio::test]
async fn context_limit_with_pending_compaction_does_not_cancel_the_turn() {
    for loop_source in [Source::Spore, Source::Pi] {
        for context_source in [Source::Spore, Source::Pi] {
            let label = format!("{loop_source:?}/{context_source:?}");
            let (result, cancelled, _, _) = run(
                loop_source,
                context_source,
                512,
                vec![Err(ModelError::ContextLimit), done()],
            )
            .await;
            assert!(!cancelled, "{label}");
            assert_eq!(result.expect(&label), "done", "{label}");
        }
    }
}

#[tokio::test]
async fn failure_with_pending_compaction_reports_the_error() {
    for loop_source in [Source::Spore, Source::Pi] {
        for context_source in [Source::Spore, Source::Pi] {
            let label = format!("{loop_source:?}/{context_source:?}");
            let errors = (0..8)
                .map(|_| Err(ModelError::Invalid("offline failure".into())))
                .collect();
            let (result, cancelled, _, store) = run(loop_source, context_source, 512, errors).await;
            assert!(!cancelled, "{label}");
            assert!(result.is_err(), "{label}");
            assert!(
                store
                    .0
                    .iter()
                    .any(|record| record["type"] == "turn_failure"),
                "{label}"
            );
        }
    }
}

#[tokio::test]
async fn repeated_mid_turn_compactions_reload_from_disk() {
    for loop_source in [Source::Spore, Source::Pi] {
        for context_source in [Source::Spore, Source::Pi] {
            let label = format!("{loop_source:?}/{context_source:?}");
            let mut replies: Vec<_> = (0..5)
                .map(|index| {
                    Ok(Reply {
                        tool_calls: vec![ToolCall {
                            id: format!("call-{index}"),
                            name: "read".into(),
                            arguments: json!({}),
                        }],
                        ..Default::default()
                    })
                })
                .collect();
            replies.push(done());
            let (result, _, requests, store) =
                run(loop_source, context_source, 2_000, replies).await;
            let last = requests.last().unwrap();
            assert!(
                last.messages
                    .iter()
                    .any(|message| message.text.contains("next request")
                        || message.text.contains("A short offline summary.")),
                "{label}"
            );
            assert_eq!(result.expect(&label), "done", "{label}");
            let continued = store
                .0
                .iter()
                .filter(|record| record["type"] == "continuation")
                .count();
            assert!(continued >= 2, "{label}: {continued}");
            // Without compaction the last request would hold five results.
            let results = requests
                .last()
                .unwrap()
                .messages
                .iter()
                .filter(|message| message.role == "tool")
                .count();
            assert!(results < 3, "{label}: {results}");
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("session.jsonl");
            let mut session = Session::create_new(&path).unwrap();
            // `create_new` writes no records, so indices and prompt IDs match.
            for record in &store.0 {
                session.append(record.clone()).unwrap();
            }
            drop(session);
            let reopened = Session::open(&path).expect(&label);
            reopened.history().expect(&label);
            // The running prompt's page is never marked archived.
            assert_ne!(
                pages::index(reopened.records()).last().unwrap().archived,
                Some(true),
                "{label}"
            );
        }
    }
}
