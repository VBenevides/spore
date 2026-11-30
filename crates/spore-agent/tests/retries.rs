use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::{Agent, AgentEvent, SessionStore, Tool, Turn};
use spore_models::{
    Message, ModelError, ModelEvent, ModelInfo, Provider, Reply, Request, ToolCall, ToolDefinition,
};
use spore_policy::{ExecutionEnvironment, ExecutionError, Mode, ToolPolicy, fake::FakeEnvironment};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Memory(Vec<Value>);
impl SessionStore for Memory {
    fn append(&mut self, value: Value) -> Result<(), std::io::Error> {
        self.0.push(value);
        Ok(())
    }
    fn records(&self) -> &[Value] {
        &self.0
    }
}
struct Attempts {
    outcomes: Mutex<VecDeque<Result<Reply, ModelError>>>,
    requests: Mutex<Vec<Request>>,
    partial: bool,
}
#[async_trait]
impl Provider for Attempts {
    fn model(&self) -> ModelInfo {
        ModelInfo::default()
    }
    async fn stream(
        &self,
        request: Request,
        events: mpsc::Sender<ModelEvent>,
        _cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        self.requests.lock().unwrap().push(request);
        let outcome = self
            .outcomes
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected model attempt");
        if outcome.is_err() && self.partial {
            events
                .send(ModelEvent::ReasoningDelta("failed reasoning 🦀".into()))
                .await
                .unwrap();
            events
                .send(ModelEvent::TextDelta("failed answer 🦀".into()))
                .await
                .unwrap();
        }
        outcome
    }
}
fn fixture(outcomes: Vec<Result<Reply, ModelError>>, partial: bool) -> (Agent, Arc<Attempts>) {
    let provider = Arc::new(Attempts {
        outcomes: Mutex::new(outcomes.into()),
        requests: Mutex::new(vec![]),
        partial,
    });
    let agent = Agent::new(
        provider.clone(),
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, Vec::<String>::new()),
    )
    .unwrap();
    (agent, provider)
}
fn success() -> Result<Reply, ModelError> {
    Ok(Reply {
        text: "recovered".into(),
        ..Default::default()
    })
}
fn failure() -> Result<Reply, ModelError> {
    Err(ModelError::Provider(
        "Provider returned an error in payload".into(),
    ))
}

#[tokio::test]
async fn recovers_on_the_third_attempt_without_duplicating_history_or_persisting_failed_output() {
    let (agent, provider) = fixture(vec![failure(), failure(), success()], true);
    let (tx, mut rx) = mpsc::channel(128);
    let mut history = vec![Message::user("earlier constraint")];
    let mut store = Memory::default();
    let answer = agent
        .run(
            Turn {
                system: "constraint",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(answer, "recovered");
    {
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        for request in &requests[1..] {
            assert_eq!(
                serde_json::to_value(request).unwrap(),
                serde_json::to_value(&requests[0]).unwrap()
            );
        }
    }
    assert_eq!(history.len(), 3);
    assert!(
        !serde_json::to_string(&store.0)
            .unwrap()
            .contains("failed answer")
    );
    let mut discarded = 0;
    let mut terminals = 0;
    while let Some(event) = rx.recv().await {
        match event {
            AgentEvent::ResponseDiscarded {
                text_bytes,
                reasoning_bytes,
            } => {
                discarded += 1;
                assert_eq!(text_bytes, "failed answer 🦀".len());
                assert_eq!(reasoning_bytes, "failed reasoning 🦀".len());
            }
            AgentEvent::Finished { status, .. } => {
                assert_eq!(status, "completed");
                terminals += 1;
            }
            _ => {}
        }
    }
    assert_eq!(discarded, 2);
    assert_eq!(terminals, 1);
}

#[tokio::test]
async fn authentication_quota_validation_and_context_errors_do_not_retry() {
    for error in [
        ModelError::ProviderRejected {
            status: 401,
            message: "fixture".into(),
            retry_after: None,
        },
        ModelError::ProviderRejected {
            status: 403,
            message: "fixture".into(),
            retry_after: None,
        },
        ModelError::ProviderRejected {
            status: 400,
            message: "fixture".into(),
            retry_after: None,
        },
        ModelError::ProviderRejected {
            status: 404,
            message: "fixture".into(),
            retry_after: None,
        },
        ModelError::ProviderRejected {
            status: 402,
            message: "fixture".into(),
            retry_after: None,
        },
        ModelError::ProviderRejected {
            status: 429,
            message: "fixture".into(),
            retry_after: None,
        },
        ModelError::ProviderRejected {
            status: 503,
            message: "fixture".into(),
            retry_after: Some(Duration::from_secs(120)),
        },
        ModelError::Quota,
        ModelError::Invalid("fixture".into()),
        ModelError::ContextLimit,
    ] {
        let (agent, provider) = fixture(vec![Err(error)], false);
        let (tx, _rx) = mpsc::channel(32);
        assert!(
            agent
                .run(
                    Turn {
                        system: "",
                        prompt: "work",
                        history: &mut vec![],
                        store: &mut Memory::default()
                    },
                    tx,
                    CancellationToken::new()
                )
                .await
                .is_err()
        );
        assert_eq!(provider.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn cancellation_interrupts_retry_backoff() {
    let (agent, provider) = fixture(vec![failure()], false);
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let (tx, mut rx) = mpsc::channel(32);
    let task = tokio::spawn(async move {
        agent
            .run(
                Turn {
                    system: "",
                    prompt: "work",
                    history: &mut vec![],
                    store: &mut Memory::default(),
                },
                tx,
                task_cancel,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(event) = rx.recv().await {
            if matches!(
                event,
                AgentEvent::RequestActivity {
                    activity: spore_models::RequestActivity::Retrying
                }
            ) {
                cancel.cancel();
                break;
            }
        }
    })
    .await
    .unwrap();
    assert!(task.await.unwrap().is_err());
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

struct WriteTool(Arc<AtomicUsize>);
#[async_trait]
impl Tool for WriteTool {
    fn read_only(&self) -> bool {
        false
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "write".into(),
            description: "fixture".into(),
            parameters: json!({"type":"object"}),
        }
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("written".into())
    }
}

#[tokio::test]
async fn completed_write_tools_are_not_replayed_when_the_next_model_request_fails() {
    let first = Ok(Reply {
        tool_calls: vec![ToolCall {
            id: "one".into(),
            name: "write".into(),
            arguments: json!({"path":"fixture"}),
        }],
        ..Default::default()
    });
    let (agent, provider) = fixture(vec![first, failure(), success()], false);
    let writes = Arc::new(AtomicUsize::new(0));
    agent.set_tool("write", Some(Arc::new(WriteTool(writes.clone()))));
    agent.set_policy(ToolPolicy::new(Mode::Act, ["write"]));
    let (tx, _rx) = mpsc::channel(128);
    let mut store = Memory::default();
    agent
        .run(
            Turn {
                system: "",
                prompt: "work",
                history: &mut vec![],
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    assert_eq!(
        store
            .0
            .iter()
            .filter(|r| r["type"] == "tool_outcome")
            .count(),
        1
    );
    assert_eq!(provider.requests.lock().unwrap().len(), 3);
}
