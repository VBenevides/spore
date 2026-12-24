//! Offline Rust Pi loop, projection, retry, and host-boundary integration tests.
use async_trait::async_trait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use spore_agent::{
    Agent, AgentEvent, SessionStore, Tool, Turn,
    native::{Composition, Source},
};
use spore_models::{
    Message, ModelError, ModelEvent, ModelInfo, Provider, Reply, Request, ToolCall, ToolDefinition,
};
use spore_policy::{ExecutionEnvironment, ExecutionError, Mode, ToolPolicy, fake::FakeEnvironment};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn composition() -> Composition {
    Composition {
        agent_loop: Some(Source::Pi),
        ..Default::default()
    }
}
#[derive(Default)]
struct Memory(Vec<Value>);
impl SessionStore for Memory {
    fn records(&self) -> &[Value] {
        &self.0
    }
    fn append(&mut self, value: Value) -> std::io::Result<()> {
        self.0.push(value);
        Ok(())
    }
}
struct Echo(Arc<AtomicUsize>);
#[async_trait]
impl Tool for Echo {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "read".into(),
            description: "Return supplied arguments".into(),
            parameters: json!({"type":"object","properties":{},"additionalProperties":true}),
        }
    }
    fn read_only(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        args: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(args.to_string())
    }
}
struct Recording {
    requests: Mutex<Vec<Request>>,
    calls: Vec<ToolCall>,
}
#[async_trait]
impl Provider for Recording {
    fn model(&self) -> ModelInfo {
        ModelInfo::default()
    }
    async fn stream(
        &self,
        request: Request,
        _: mpsc::Sender<ModelEvent>,
        _: CancellationToken,
    ) -> Result<Reply, ModelError> {
        let mut requests = self.requests.lock().unwrap();
        requests.push(request);
        if requests.len() == 1 && !self.calls.is_empty() {
            Ok(Reply {
                tool_calls: self.calls.clone(),
                ..Default::default()
            })
        } else {
            Ok(Reply {
                text: "done".into(),
                ..Default::default()
            })
        }
    }
}
async fn run(calls: Vec<ToolCall>) -> (Vec<Message>, usize, Vec<Request>) {
    let provider = Arc::new(Recording {
        requests: Mutex::new(vec![]),
        calls,
    });
    let count = Arc::new(AtomicUsize::new(0));
    let agent = Agent::new(
        provider.clone(),
        vec![Arc::new(Echo(count.clone()))],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["read"]),
    )
    .unwrap()
    .with_native_composition(composition());
    let (tx, mut rx) = mpsc::channel(256);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let mut history = vec![];
    let result = agent
        .run(
            Turn {
                system: "offline system",
                prompt: "offline prompt",
                history: &mut history,
                store: &mut Memory::default(),
            },
            tx,
            CancellationToken::new(),
        )
        .await;
    drain.await.unwrap();
    assert_eq!(result.unwrap(), "done");
    let requests = provider.requests.lock().unwrap().clone();
    (history, count.load(Ordering::Relaxed), requests)
}
#[derive(Clone)]
struct SessionProvider {
    requests: Arc<Mutex<Vec<(Request, bool)>>>,
    replies: Arc<Mutex<std::collections::VecDeque<Result<Reply, ModelError>>>>,
    reasoning: bool,
}
impl SessionProvider {
    fn new(replies: Vec<Result<Reply, ModelError>>) -> Self {
        Self {
            requests: Default::default(),
            replies: Arc::new(Mutex::new(replies.into())),
            reasoning: true,
        }
    }
}
#[async_trait]
impl Provider for SessionProvider {
    fn model(&self) -> ModelInfo {
        ModelInfo {
            id: "offline-session".into(),
            context_tokens: 100_000,
            ..Default::default()
        }
    }
    fn without_reasoning(&self) -> Option<Arc<dyn Provider>> {
        Some(Arc::new(Self {
            reasoning: false,
            ..self.clone()
        }))
    }
    async fn stream(
        &self,
        request: Request,
        _: mpsc::Sender<ModelEvent>,
        _: CancellationToken,
    ) -> Result<Reply, ModelError> {
        self.requests
            .lock()
            .unwrap()
            .push((request, self.reasoning));
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected provider request")
    }
}
async fn session_turn(
    provider: SessionProvider,
    selected: Composition,
    history: &mut Vec<Message>,
    store: &mut Memory,
    cancel: CancellationToken,
) -> Result<String, spore_agent::AgentError> {
    let agent = Agent::new(
        Arc::new(provider),
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, std::iter::empty::<String>()),
    )
    .unwrap()
    .with_native_composition(selected);
    let (tx, mut rx) = mpsc::channel(256);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let result = agent
        .run(
            Turn {
                system: "selected system",
                prompt: "current prompt",
                history,
                store,
            },
            tx,
            cancel,
        )
        .await;
    drain.await.unwrap();
    result
}
fn completed(text: &str) -> Result<Reply, ModelError> {
    Ok(Reply {
        text: text.into(),
        ..Default::default()
    })
}
fn session_composition(context: Source) -> Composition {
    Composition {
        context: Some(context),
        ..composition()
    }
}
#[tokio::test]
async fn rewrite_sessions_preserve_response_items_and_images_across_turns() {
    for context in [Source::Spore, Source::Pi] {
        let data =
            json!([{"type":"reasoning","id":"reasoning-id","encrypted_content":"opaque-fixture"}]);
        let provider = SessionProvider::new(vec![
            Ok(Reply {
                text: "first".into(),
                provider_data: Some(data.clone()),
                ..Default::default()
            }),
            completed("second"),
        ]);
        let image = spore_models::ImagePart::new("image/png", b"\x89PNG\r\n\x1a\n", None).unwrap();
        let mut history = vec![Message::user("image history").with_image(image.clone())];
        let mut store = Memory::default();
        for expected in ["first", "second"] {
            assert_eq!(
                session_turn(
                    provider.clone(),
                    session_composition(context),
                    &mut history,
                    &mut store,
                    CancellationToken::new()
                )
                .await
                .unwrap(),
                expected
            );
        }
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].0.messages[0].images[0].digest(), image.digest());
        assert!(
            requests[1]
                .0
                .messages
                .iter()
                .any(|message| message.provider_data.as_ref() == Some(&data))
        );
        assert!(store.0.iter().any(
            |record| record["type"] == "message" && record["message"]["provider_data"] == data
        ));
    }
}

#[tokio::test]
async fn invalid_images_fail_before_a_rewrite_provider_request() {
    let mut image = spore_models::ImagePart::new("image/png", b"\x89PNG\r\n\x1a\n", None).unwrap();
    image.data = "invalid".into();
    let provider = SessionProvider::new(vec![]);
    let result = session_turn(
        provider.clone(),
        session_composition(Source::Pi),
        &mut vec![Message::user("bad image").with_image(image)],
        &mut Memory::default(),
        CancellationToken::new(),
    )
    .await;
    assert!(result.is_err());
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn agent_session_owns_retry_budget_and_persists_context_edits() {
    let provider = SessionProvider::new(vec![
        Err(ModelError::Provider(
            "do not log provider-controlled data".into(),
        )),
        completed("recovered"),
    ]);
    let mut store = Memory::default();
    let mut history = vec![];
    let result = session_turn(
        provider.clone(),
        session_composition(Source::Pi),
        &mut history,
        &mut store,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(result, "recovered");
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(history.iter().filter(|m| m.role == "assistant").count(), 1);
    assert!(
        store
            .0
            .iter()
            .any(|r| r["type"] == "pi_runtime" && r["event"]["type"] == "auto_retry_start")
    );
    assert!(store.0.iter().any(|r| r["type"] == "pi_runtime"
        && r["event"]["type"] == "auto_retry_end"
        && r["event"]["success"] == true));
    let sdk_records: Vec<_> = store
        .0
        .iter()
        .filter(|r| matches!(r["type"].as_str(), Some("pi_session" | "pi_runtime")))
        .collect();
    assert!(
        !serde_json::to_string(&sdk_records)
            .unwrap()
            .contains("provider-controlled data")
    );
}
#[tokio::test]
async fn agent_session_retry_exhaustion_is_not_multiplied_by_host_retries() {
    let provider = SessionProvider::new(
        (0..3)
            .map(|_| Err(ModelError::Provider("temporary failure".into())))
            .collect(),
    );
    let result = session_turn(
        provider.clone(),
        session_composition(Source::Pi),
        &mut vec![],
        &mut Memory::default(),
        CancellationToken::new(),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(provider.requests.lock().unwrap().len(), 3);
}
#[tokio::test]
async fn agent_session_strict_tool_json_failure_never_enters_sdk_retry() {
    let provider = SessionProvider::new(vec![Err(ModelError::IncompleteToolCall(None))]);
    let mut store = Memory::default();
    let result = session_turn(
        provider.clone(),
        session_composition(Source::Pi),
        &mut vec![],
        &mut store,
        CancellationToken::new(),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert!(
        !store
            .0
            .iter()
            .any(|r| r["type"] == "pi_runtime" && r["event"]["type"] == "auto_retry_start")
    );
}
#[tokio::test]
async fn agent_session_compacts_its_projection_and_restores_it_after_host_restart() {
    let provider = SessionProvider::new(vec![
        Err(ModelError::ContextLimit),
        completed("SDK SUMMARY MARKER"),
        completed("after compaction"),
        completed("after restart"),
    ]);
    let mut history: Vec<_> = (0..6)
        .flat_map(|n| {
            [
                Message::user(format!("old {n}: {}", "x".repeat(8000))),
                Message::assistant_text(format!("answer {n}: {}", "y".repeat(8000))),
            ]
        })
        .collect();
    let original = history.clone();
    let mut store = Memory::default();
    assert_eq!(
        session_turn(
            provider.clone(),
            session_composition(Source::Pi),
            &mut history,
            &mut store,
            CancellationToken::new()
        )
        .await
        .unwrap(),
        "after compaction"
    );
    assert_eq!(
        &history[..original.len()],
        original.as_slice(),
        "SDK compaction must not rewrite host authorization history"
    );
    {
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[1].0.tools.is_empty());
        assert!(
            !requests[1].1,
            "SDK summaries request reasoning off, without lowering main reasoning"
        );
        assert!(requests[0].1 && requests[2].1);
        assert!(
            requests[2]
                .0
                .messages
                .iter()
                .any(|m| m.text.contains("SDK SUMMARY MARKER"))
        );
    }
    assert!(
        store
            .0
            .iter()
            .filter(|r| r["type"] == "pi_session")
            .flat_map(|r| r["data"]["entries"].as_array().unwrap())
            .any(|e| e["type"] == "compaction")
    );
    let checkpoints_before = store
        .0
        .iter()
        .filter(|r| r["type"] == "pi_session" && r["data"].get("header").is_some())
        .count();
    assert_eq!(
        session_turn(
            provider.clone(),
            session_composition(Source::Pi),
            &mut history,
            &mut store,
            CancellationToken::new()
        )
        .await
        .unwrap(),
        "after restart"
    );
    assert_eq!(
        store
            .0
            .iter()
            .filter(|r| r["type"] == "pi_session" && r["data"].get("header").is_some())
            .count(),
        checkpoints_before,
        "restore SDK entries rather than rebuilding a fresh session"
    );
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(
        requests[3]
            .0
            .messages
            .iter()
            .any(|m| m.text.contains("SDK SUMMARY MARKER"))
    );
    assert_eq!(requests[3].0.system, "selected system");
}
#[tokio::test]
async fn agent_session_cancellation_stops_retry_backoff_without_another_request() {
    let provider =
        SessionProvider::new(vec![Err(ModelError::Provider("temporary failure".into()))]);
    let agent = Agent::new(
        Arc::new(provider.clone()),
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, std::iter::empty::<String>()),
    )
    .unwrap()
    .with_native_composition(session_composition(Source::Pi));
    let cancel = CancellationToken::new();
    let observer = cancel.clone();
    let (tx, mut rx) = mpsc::channel(256);
    let drain = tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            if matches!(event,spore_agent::AgentEvent::Notice {message} if message.contains("auto_retry_start"))
            {
                observer.cancel();
            }
        }
    });
    let mut history = vec![];
    let mut store = Memory::default();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        agent.run(
            Turn {
                system: "selected system",
                prompt: "current prompt",
                history: &mut history,
                store: &mut store,
            },
            tx,
            cancel,
        ),
    )
    .await
    .unwrap();
    drain.await.unwrap();
    assert!(result.is_err());
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn sdk_metadata_formatter_context_and_empty_loop() {
    let runtime = composition().runtime().unwrap();
    let cancel = CancellationToken::new();
    let metadata = runtime
        .call(
            json!({"action":"describe","tools":["read","bash","edit","write"]}),
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(metadata["version"], "1.10.0");
    assert_eq!(metadata["tools"].as_array().unwrap().len(), 4);
    assert_eq!(metadata["source_sha256"].as_str().unwrap().len(), 64);
    assert!(metadata["sections"]["preamble"].is_string(), "{metadata}");
    let formatted = runtime
        .call(json!({"action":"format","text":"zero\nfalse\n"}), &cancel)
        .await
        .unwrap();
    assert_eq!(formatted["text"], "zero\nfalse\n");
    assert_eq!(formatted["truncated"], false);
    let messages = vec![Message::user("small")];
    assert!(!spore_agent::native::pi::should_compact(
        &messages, 100000, 1000
    ));
    assert!(spore_agent::native::pi::Compaction::prepare(&messages, 1000, 1000).is_none());
    let (history, count, requests) = run(vec![]).await;
    assert_eq!(count, 0);
    assert_eq!(requests.len(), 1);
    assert_eq!(history.last().unwrap().text, "done");
}
#[tokio::test]
async fn sdk_loop_executes_host_tools_once_and_retains_falsy_arguments() {
    let calls = [
        (
            "one",
            json!({"zero":0,"false":false,"empty":"","missing":null}),
        ),
        ("two", json!({"unicode":"🦀"})),
    ]
    .into_iter()
    .map(|(id, arguments)| ToolCall {
        id: id.into(),
        name: "read".into(),
        arguments,
    })
    .collect();
    let (history, count, requests) = run(calls).await;
    assert_eq!(count, 2);
    assert_eq!(requests.len(), 2);
    let results: Vec<_> = history.iter().filter(|m| m.role == "tool").collect();
    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|m| !m.is_error));
    assert!(results[0].text.contains("\"false\":false"));
    assert!(
        requests[1]
            .messages
            .iter()
            .any(|m| m.tool_call_id.as_deref() == Some("two"))
    );
}
#[tokio::test]
async fn rust_pi_unknown_tool_never_executes_in_host() {
    let (_, count, requests) = run(vec![ToolCall {
        id: "bad".into(),
        name: "missing".into(),
        arguments: json!({}),
    }])
    .await;
    assert_eq!(count, 0);
    assert!(
        requests[1]
            .messages
            .iter()
            .any(|m| m.role == "tool" && m.is_error)
    );
}

#[tokio::test]
async fn failed_or_partial_inline_summaries_never_commit_a_projection() {
    for reply in [
        Reply::default(),
        Reply {
            text: "partial".into(),
            truncated: true,
            ..Default::default()
        },
        Reply {
            text: "partial".into(),
            stop_reason: "length".into(),
            ..Default::default()
        },
        Reply {
            text: " ".into(),
            ..Default::default()
        },
        Reply {
            text: "tool".into(),
            tool_calls: vec![ToolCall {
                id: "summary_tool".into(),
                name: "read".into(),
                arguments: json!({}),
            }],
            ..Default::default()
        },
    ] {
        let retries = usize::from(reply.tool_calls.is_empty());
        let mut replies = vec![Err(ModelError::ContextLimit), Ok(reply.clone())];
        for _ in 0..retries {
            replies.push(Ok(reply.clone()));
        }
        let provider = SessionProvider::new(replies);
        let mut history: Vec<_> = (0..6)
            .flat_map(|_| {
                [
                    Message::user("x".repeat(8000)),
                    Message::assistant_text("y".repeat(8000)),
                ]
            })
            .collect();
        let original = history.clone();
        let mut store = Memory::default();
        assert!(
            session_turn(
                provider.clone(),
                session_composition(Source::Pi),
                &mut history,
                &mut store,
                CancellationToken::new()
            )
            .await
            .is_err()
        );
        assert_eq!(&history[..original.len()], original.as_slice());
        assert_eq!(provider.requests.lock().unwrap().len(), 2 + retries);
        assert!(!store.0.iter().any(|r| r["type"] == "pi_session"));
    }
}

#[tokio::test]
async fn duplicate_empty_or_reused_tool_ids_never_execute() {
    for (ids, reused) in [
        (vec!["one", "one"], false),
        (vec![""], false),
        (vec!["used"], true),
    ] {
        let provider = Arc::new(Recording {
            requests: Mutex::new(vec![]),
            calls: ids
                .into_iter()
                .map(|id| ToolCall {
                    id: id.into(),
                    name: "read".into(),
                    arguments: json!({}),
                })
                .collect(),
        });
        let count = Arc::new(AtomicUsize::new(0));
        let agent = Agent::new(
            provider,
            vec![Arc::new(Echo(count.clone()))],
            Arc::new(FakeEnvironment::default()),
            ToolPolicy::new(Mode::Act, ["read"]),
        )
        .unwrap()
        .with_native_composition(composition());
        let mut history = if reused {
            vec![
                Message::user("previous"),
                Message::assistant(&Reply {
                    tool_calls: vec![ToolCall {
                        id: "used".into(),
                        name: "read".into(),
                        arguments: json!({}),
                    }],
                    ..Default::default()
                }),
                Message::tool("used", "done", false),
            ]
        } else {
            vec![]
        };
        let (tx, mut rx) = mpsc::channel(256);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let result = agent
            .run(
                Turn {
                    system: "system",
                    prompt: "test",
                    history: &mut history,
                    store: &mut Memory::default(),
                },
                tx,
                CancellationToken::new(),
            )
            .await;
        drain.await.unwrap();
        assert!(result.is_err());
        assert_eq!(count.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test]
async fn invalid_slim_projections_fall_back_to_saved_history_with_a_notice() {
    for messages in [
        json!("not-an-array"),
        serde_json::to_value(vec![Message::assistant(&Reply {
            tool_calls: vec![ToolCall {
                id: "missing".into(),
                name: "read".into(),
                arguments: json!({}),
            }],
            ..Default::default()
        })])
        .unwrap(),
    ] {
        let provider = SessionProvider::new(vec![completed("answer")]);
        let agent = Agent::new(
            Arc::new(provider.clone()),
            vec![],
            Arc::new(FakeEnvironment::default()),
            ToolPolicy::new(Mode::Act, std::iter::empty::<String>()),
        )
        .unwrap()
        .with_native_composition(session_composition(Source::Pi));
        let system = "selected system";
        let identity = agent.compaction_identity(system);
        let mut raw = vec![Message::user("old"), Message::assistant_text("old answer")];
        raw.push(Message::user("current prompt"));
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&raw).unwrap()));
        let mut store = Memory(vec![json!({
            "type": "pi_session",
            "identity": identity,
            "history_count": raw.len(),
            "history_sha256": hash,
            "data": {
                "header": {"type":"session","implementation":"rust-pi-v1"},
                "entries": [{"type":"compaction","messages":messages}]
            }
        })]);
        let mut history = vec![Message::user("old"), Message::assistant_text("old answer")];
        let (tx, mut rx) = mpsc::channel(256);
        let drain = tokio::spawn(async move {
            let mut notice = false;
            while let Some(event) = rx.recv().await {
                if matches!(event, AgentEvent::Notice { ref message } if message.contains("Invalid Spore context projection"))
                {
                    notice = true;
                }
                if matches!(event, AgentEvent::Finished { .. }) {
                    assert!(notice, "invalid projection must emit a notice");
                }
            }
        });
        let result = agent
            .run(
                Turn {
                    system,
                    prompt: "current prompt",
                    history: &mut history,
                    store: &mut store,
                },
                tx,
                CancellationToken::new(),
            )
            .await;
        drain.await.unwrap();
        assert_eq!(result.unwrap(), "answer");
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0]
                .0
                .messages
                .iter()
                .any(|message| message.text == "old answer")
        );
        assert_eq!(
            store
                .0
                .iter()
                .filter(|record| record["type"] == "pi_session")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn incomplete_raw_history_fails_before_a_slim_projection_attempt() {
    let provider = SessionProvider::new(vec![]);
    let agent = Agent::new(
        Arc::new(provider.clone()),
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, std::iter::empty::<String>()),
    )
    .unwrap()
    .with_native_composition(session_composition(Source::Pi));
    let mut history = vec![Message::tool("orphan", "result", false)];
    let mut store = Memory::default();
    let (tx, mut rx) = mpsc::channel(256);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let error = agent
        .run(
            Turn {
                system: "selected system",
                prompt: "current prompt",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    drain.await.unwrap();
    assert!(error.to_string().contains("Invalid Spore context history."));
    assert!(provider.requests.lock().unwrap().is_empty());
}
