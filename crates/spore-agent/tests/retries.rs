use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::{Agent, AgentEvent, SessionStore, Tool, Turn};
use spore_models::{
    Message, ModelError, ModelEvent, ModelInfo, Provider, Reply, Request, ToolArgumentDiagnostic,
    ToolCall, ToolDefinition,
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
        if matches!(&outcome, Err(ModelError::IncompleteToolCall(_))) {
            // A complete streamed call can precede another malformed call.
            // Neither call may execute until the whole response is accepted.
            events
                .send(ModelEvent::ToolCallReady(ToolCall {
                    id: "must-not-run".into(),
                    name: "write".into(),
                    arguments: json!({"path":"fixture"}),
                }))
                .await
                .unwrap();
        }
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
async fn credential_contention_and_empty_final_replies_recover_without_ending_the_turn() {
    for outcomes in [
        vec![
            Err(ModelError::CredentialStoreBusy),
            Err(ModelError::CredentialStoreBusy),
            success(),
        ],
        vec![
            Ok(Reply::default()),
            Ok(Reply {
                text: "  \n".into(),
                reasoning: "thinking only".into(),
                ..Default::default()
            }),
            success(),
        ],
    ] {
        let (agent, provider) = fixture(outcomes, false);
        let (tx, mut rx) = mpsc::channel(128);
        let mut history = vec![];
        let mut store = Memory::default();
        let answer = agent
            .run(
                Turn {
                    system: "",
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
        assert_eq!(provider.requests.lock().unwrap().len(), 3);
        assert_eq!(
            history.len(),
            2,
            "failed attempts must not become assistant replies"
        );
        let mut notices = 0;
        let mut terminals = 0;
        while let Some(event) = rx.recv().await {
            match event {
                AgentEvent::Notice { message } if message.starts_with("Retrying request (") => {
                    notices += 1
                }
                AgentEvent::Finished { status, text, .. } => {
                    assert_eq!(status, "completed");
                    assert_eq!(text, "recovered");
                    terminals += 1;
                }
                _ => {}
            }
        }
        assert_eq!(notices, 2);
        assert_eq!(terminals, 1);
    }
}

#[tokio::test]
async fn credential_contention_and_empty_replies_stop_only_after_the_configured_retry_budget() {
    for retries in [0, 2] {
        for busy in [false, true] {
            let outcomes = (0..=retries)
                .map(|_| {
                    if busy {
                        Err(ModelError::CredentialStoreBusy)
                    } else {
                        Ok(Reply::default())
                    }
                })
                .collect();
            let (agent, provider) = fixture(outcomes, false);
            let agent = agent.with_retries(retries).unwrap();
            let (tx, mut rx) = mpsc::channel(128);
            let mut store = Memory::default();
            let error = agent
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
                .unwrap_err();
            assert!(
                matches!(error, spore_agent::AgentError::Model(ModelError::RetryExhausted { attempts, .. }) if attempts == retries + 1)
            );
            assert_eq!(provider.requests.lock().unwrap().len(), retries + 1);
            let mut terminals = 0;
            while let Some(event) = rx.recv().await {
                if let AgentEvent::Finished { status, text, .. } = event {
                    assert_eq!(status, "failed");
                    assert!(text.contains("attempts"));
                    terminals += 1;
                }
            }
            assert_eq!(terminals, 1);
            assert!(
                !store.0.iter().any(|record| record["type"] == "message"
                    && record["message"]["role"] == "assistant")
            );
            if !busy {
                assert_eq!(
                    store
                        .0
                        .iter()
                        .filter(|record| record["type"] == "usage")
                        .count(),
                    retries + 1
                );
            }
        }
    }
}

#[tokio::test]
async fn cancellation_interrupts_credential_store_retries() {
    let (agent, provider) = fixture(vec![Err(ModelError::CredentialStoreBusy)], false);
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
    assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(
        |event| matches!(event, AgentEvent::Finished { status, .. } if status == "cancelled")
    ));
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

fn idle() -> Result<Reply, ModelError> {
    Err(ModelError::StreamIdleTimeout)
}

#[tokio::test]
async fn idle_recovery_continues_with_partial_text_and_preserves_it_once() {
    let (agent, provider) = fixture(vec![idle(), success()], true);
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
    assert_eq!(answer, "failed answer 🦀recovered");
    {
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let initial = &requests[0].messages;
        let resumed = &requests[1].messages;
        assert_eq!(
            serde_json::to_value(&resumed[..initial.len()]).unwrap(),
            serde_json::to_value(initial).unwrap()
        );
        assert_eq!(resumed[initial.len()].role, "assistant");
        assert_eq!(resumed[initial.len()].text, "failed answer 🦀");
        assert!(
            resumed
                .last()
                .unwrap()
                .text
                .contains("Do not repeat completed actions")
        );
    }
    assert_eq!(history.last().unwrap().text, answer);
    assert_eq!(
        store
            .0
            .iter()
            .filter(|r| r["type"] == "message" && r["message"]["role"] == "assistant")
            .count(),
        1
    );
    let mut notices = 0;
    while let Some(event) = rx.recv().await {
        match event {
            AgentEvent::ResponseDiscarded { .. } => panic!("idle output must remain visible"),
            AgentEvent::Notice { message } if message.contains("recovery 1/2") => notices += 1,
            _ => {}
        }
    }
    assert_eq!(notices, 1);
}

#[tokio::test]
async fn idle_and_generic_errors_share_one_retry_budget() {
    let (agent, provider) = fixture(vec![idle(), failure(), idle()], true);
    let (tx, _rx) = mpsc::channel(128);
    let mut store = Memory::default();
    let error = agent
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
        .unwrap_err();
    assert!(error.to_string().contains("stopped after 3 attempts"));
    assert_eq!(provider.requests.lock().unwrap().len(), 3);
    let partials: Vec<_> = store
        .0
        .iter()
        .filter(|r| r["type"] == "message" && r["message"]["role"] == "assistant")
        .collect();
    assert_eq!(partials.len(), 1);
    assert_eq!(
        partials[0]["message"]["text"],
        "failed answer 🦀failed answer 🦀"
    );
}

#[tokio::test]
async fn idle_recovery_without_output_adds_only_a_continuation() {
    let (agent, provider) = fixture(vec![idle(), success()], false);
    let (tx, _rx) = mpsc::channel(128);
    agent
        .run(
            Turn {
                system: "",
                prompt: "work",
                history: &mut vec![],
                store: &mut Memory::default(),
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests[1].messages.len(), requests[0].messages.len() + 1);
    assert_eq!(requests[1].messages.last().unwrap().role, "user");
}

#[tokio::test]
async fn zero_retry_budget_stops_on_idle_without_continuing() {
    let (agent, provider) = fixture(vec![idle()], true);
    let agent = agent.with_retries(0).unwrap();
    let (tx, _rx) = mpsc::channel(128);
    let error = agent
        .run(
            Turn {
                system: "",
                prompt: "work",
                history: &mut vec![],
                store: &mut Memory::default(),
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("stopped after 1 attempts"));
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn idle_continuation_keeps_completed_tool_outcomes_without_reexecuting() {
    let first = Ok(Reply {
        tool_calls: vec![ToolCall {
            id: "one".into(),
            name: "write".into(),
            arguments: json!({}),
        }],
        ..Default::default()
    });
    let (agent, provider) = fixture(vec![first, idle(), success()], false);
    let writes = Arc::new(AtomicUsize::new(0));
    agent.set_tool("write", Some(Arc::new(WriteTool(writes.clone()))));
    agent.set_policy(ToolPolicy::new(Mode::Act, ["write"]));
    let (tx, _rx) = mpsc::channel(128);
    agent
        .run(
            Turn {
                system: "",
                prompt: "work",
                history: &mut vec![],
                store: &mut Memory::default(),
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(
        requests[2]
            .messages
            .iter()
            .any(|m| m.tool_call_id.as_deref() == Some("one") && m.text == "written")
    );
}

#[tokio::test]
async fn repeated_idle_recovery_and_ordinary_retries_keep_only_confirmed_prefixes() {
    for (second, expected, discarded) in [
        (idle(), "failed answer 🦀failed answer 🦀recovered", 0),
        (failure(), "failed answer 🦀recovered", 1),
    ] {
        let (agent, provider) = fixture(vec![idle(), second, success()], true);
        let (tx, mut rx) = mpsc::channel(128);
        let mut history = vec![];
        let mut store = Memory::default();
        let answer = agent
            .run(
                Turn {
                    system: "",
                    prompt: "work",
                    history: &mut history,
                    store: &mut store,
                },
                tx,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(answer, expected);
        assert_eq!(history.last().unwrap().text, expected);
        assert_eq!(provider.requests.lock().unwrap().len(), 3);
        let mut discards = 0;
        while let Some(event) = rx.recv().await {
            if let AgentEvent::ResponseDiscarded { text_bytes, .. } = event {
                discards += 1;
                assert_eq!(text_bytes, "failed answer 🦀".len());
            }
        }
        assert_eq!(discards, discarded);
    }
}

#[tokio::test]
async fn idle_prefix_is_kept_in_native_response_replay_items() {
    let native = json!([{"type":"message","role":"assistant","content":[{"type":"output_text","text":"recovered"}]}]);
    for data in [
        native.clone(),
        json!({"provider":"open_ai","model":"fixture","items":native.clone()}),
    ] {
        let reply = Ok(Reply {
            text: "recovered".into(),
            provider_data: Some(data),
            ..Default::default()
        });
        let (agent, _) = fixture(vec![idle(), reply], true);
        let (tx, _rx) = mpsc::channel(128);
        let mut history = vec![];
        agent
            .run(
                Turn {
                    system: "",
                    prompt: "work",
                    history: &mut history,
                    store: &mut Memory::default(),
                },
                tx,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let data = history.last().unwrap().provider_data.as_ref().unwrap();
        let items = data
            .as_array()
            .unwrap_or_else(|| data["items"].as_array().unwrap());
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["content"][0]["text"], "failed answer 🦀");
        assert_eq!(items[1], native[0]);
    }
}

#[tokio::test]
async fn cancelling_idle_recovery_preserves_partial_text_without_another_request() {
    let (agent, provider) = fixture(vec![idle()], true);
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let (tx, mut rx) = mpsc::channel(128);
    let task = tokio::spawn(async move {
        let mut store = Memory::default();
        let result = agent
            .run(
                Turn {
                    system: "",
                    prompt: "work",
                    history: &mut vec![],
                    store: &mut store,
                },
                tx,
                task_cancel,
            )
            .await;
        (result, store)
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(event) = rx.recv().await {
            if matches!(event, AgentEvent::Notice { message } if message.contains("recovery 1/2")) {
                cancel.cancel();
                return;
            }
        }
        panic!("missing idle recovery notice");
    })
    .await
    .unwrap();
    let (result, store) = task.await.unwrap();
    assert!(result.is_err());
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    let partials: Vec<_> = store
        .0
        .iter()
        .filter(|r| r["type"] == "message" && r["message"]["role"] == "assistant")
        .collect();
    assert_eq!(partials.len(), 1);
    assert_eq!(partials[0]["message"]["text"], "failed answer 🦀");
}

#[tokio::test]
async fn empty_replies_and_final_failures_leave_diagnostic_records() {
    let (agent, _) = fixture(
        vec![
            Ok(Reply {
                stop_reason: "refusal".into(),
                ..Default::default()
            }),
            Ok(Reply::default()),
            Ok(Reply::default()),
        ],
        false,
    );
    let (tx, _rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    let result = agent
        .run(
            Turn {
                system: "",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await;
    assert!(result.is_err());
    let kinds: Vec<_> = store
        .0
        .iter()
        .filter_map(|record| record["type"].as_str())
        .collect();
    let position = |name: &str| kinds.iter().position(|kind| *kind == name).unwrap();
    assert!(position("turn_failure") < position("interaction_timing"));
    let empties: Vec<_> = store
        .0
        .iter()
        .filter(|record| record["type"] == "empty_reply")
        .collect();
    assert_eq!(empties.len(), 3);
    assert_eq!(empties[0]["stop_reason"], "refusal");
    let failures: Vec<_> = store
        .0
        .iter()
        .filter(|record| record["type"] == "provider_failure")
        .collect();
    assert_eq!(failures.len(), 3);
    assert_eq!(failures[0]["attempt"], 1);
    assert_eq!(failures[0]["will_retry"], true);
    assert_eq!(failures[0]["error"]["kind"], "empty_reply");
    assert_eq!(failures[2]["will_retry"], false);
    let terminal = store
        .0
        .iter()
        .find(|record| record["type"] == "turn_failure")
        .unwrap();
    assert_eq!(terminal["error"]["kind"], "retry_exhausted");
    assert_eq!(terminal["error"]["attempts"], 3);
    assert_eq!(terminal["error"]["source"]["kind"], "empty_reply");
}

#[tokio::test]
async fn malformed_tool_arguments_get_correction_feedback_without_replaying_completed_tools() {
    let write = |id: &str| {
        Ok(Reply {
            tool_calls: vec![ToolCall {
                id: id.into(),
                name: "write".into(),
                arguments: json!({"path":"fixture"}),
            }],
            ..Default::default()
        })
    };
    let (agent, provider) = fixture(
        vec![
            write("before"),
            Err(ModelError::IncompleteToolCall(None)),
            write("repaired"),
            success(),
        ],
        true,
    );
    let writes = Arc::new(AtomicUsize::new(0));
    agent.set_tool("write", Some(Arc::new(WriteTool(writes.clone()))));
    agent.set_policy(ToolPolicy::new(Mode::Act, ["write"]));
    let (tx, _rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    let answer = agent
        .run(
            Turn {
                system: "",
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
    assert_eq!(writes.load(Ordering::SeqCst), 2);
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let correction = requests[2].messages.last().unwrap();
    assert_eq!(correction.role, "user");
    assert!(
        correction
            .text
            .contains("Reissue the needed calls with complete, valid JSON")
    );
    assert!(
        requests[2]
            .messages
            .iter()
            .any(|message| message.tool_call_id.as_deref() == Some("before"))
    );
    assert!(
        !serde_json::to_string(&requests[2])
            .unwrap()
            .contains("failed answer")
    );
    assert!(
        !serde_json::to_string(&history)
            .unwrap()
            .contains("Reissue the needed calls")
    );
    assert!(
        !serde_json::to_string(&store.0)
            .unwrap()
            .contains("failed answer")
    );
}

#[tokio::test]
async fn malformed_tool_recovery_keeps_the_retry_budget_and_one_correction() {
    for retries in [0, 2] {
        let (agent, provider) = fixture(
            (0..=retries)
                .map(|_| {
                    Err(ModelError::IncompleteToolCall(Some(
                        ToolArgumentDiagnostic {
                            argument_bytes: 17,
                            json_eof: true,
                            chat_fragments: 2,
                            ..Default::default()
                        },
                    )))
                })
                .collect(),
            false,
        );
        let agent = agent.with_retries(retries).unwrap();
        let (tx, _rx) = mpsc::channel(128);
        let mut store = Memory::default();
        let error = agent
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
            .unwrap_err();
        assert!(error.to_string().contains("incomplete JSON tool arguments"));
        let diagnostic = store
            .0
            .iter()
            .find(|record| record["type"] == "turn_failure")
            .unwrap();
        let error = &diagnostic["error"];
        let source = error.get("source").unwrap_or(error);
        assert_eq!(source["kind"], "incomplete_tool_call");
        assert_eq!(source["tool_arguments"]["argument_bytes"], 17);
        assert_eq!(source["tool_arguments"]["chat_fragments"], 2);
        assert_eq!(source["tool_arguments"]["json_eof"], true);
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), retries + 1);
        for request in requests.iter().skip(1) {
            assert_eq!(
                request
                    .messages
                    .iter()
                    .filter(|message| message.text.contains("Reissue the needed calls"))
                    .count(),
                1
            );
        }
        assert!(
            !store
                .0
                .iter()
                .any(|record| record["type"] == "tool_outcome")
        );
    }
}

#[tokio::test]
async fn cancellation_interrupts_malformed_tool_recovery() {
    let (agent, provider) = fixture(vec![Err(ModelError::IncompleteToolCall(None))], false);
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let (tx, mut rx) = mpsc::channel(128);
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
                token,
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

#[tokio::test]
async fn rejected_requests_record_status_without_retrying() {
    let (agent, _) = fixture(
        vec![Err(ModelError::ProviderRejected {
            status: 400,
            message: "Claude subscription HTTP 400: invalid request".into(),
            retry_after: None,
        })],
        false,
    );
    let (tx, _rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    assert!(
        agent
            .run(
                Turn {
                    system: "",
                    prompt: "work",
                    history: &mut history,
                    store: &mut store,
                },
                tx,
                CancellationToken::new(),
            )
            .await
            .is_err()
    );
    let failure = store
        .0
        .iter()
        .find(|record| record["type"] == "provider_failure")
        .unwrap();
    assert_eq!(failure["will_retry"], false);
    assert_eq!(failure["error"]["kind"], "provider_rejected");
    assert_eq!(failure["error"]["http_status"], 400);
    assert!(
        failure["error"]["message"]
            .as_str()
            .unwrap()
            .contains("invalid request")
    );
}
