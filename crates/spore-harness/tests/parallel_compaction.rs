use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::{Agent, AgentEvent, SessionStore, Tool, Turn};
use spore_harness::{config::ContextPruneConfig, context::ContextManager};
use spore_models::{
    Message, ModelError, ModelEvent, ModelInfo, Provider, Reply, Request, ToolCall, ToolDefinition,
    Usage,
};
use spore_policy::{ExecutionEnvironment, ExecutionError, Mode, ToolPolicy, fake::FakeEnvironment};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

fn model() -> ModelInfo {
    ModelInfo {
        context_tokens: 100_000,
        output_tokens: 4_096,
        ..Default::default()
    }
}

#[derive(Default)]
struct SummaryGate {
    requests: Mutex<Vec<Request>>,
    started: Notify,
    release: Notify,
    completed: AtomicBool,
}

#[async_trait]
impl Provider for SummaryGate {
    fn model(&self) -> ModelInfo {
        model()
    }
    async fn stream(
        &self,
        request: Request,
        _: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        self.requests.lock().unwrap().push(request);
        self.started.notify_one();
        tokio::select! {
            _ = self.release.notified() => {}
            _ = cancel.cancelled() => return Err(ModelError::Cancelled),
        }
        self.completed.store(true, Ordering::SeqCst);
        Ok(Reply {
            text: "Historical summary.".into(),
            usage: Usage {
                input_tokens: 40,
                output_tokens: 20,
                ..Default::default()
            },
            ..Default::default()
        })
    }
}

struct MainGate {
    summary: Arc<SummaryGate>,
    requests: Mutex<Vec<Request>>,
    calls: AtomicUsize,
    second_request: Notify,
    summary_was_pending: AtomicBool,
}

impl MainGate {
    fn new(summary: Arc<SummaryGate>) -> Self {
        Self {
            summary,
            requests: Mutex::new(vec![]),
            calls: AtomicUsize::new(0),
            second_request: Notify::new(),
            summary_was_pending: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl Provider for MainGate {
    fn model(&self) -> ModelInfo {
        model()
    }
    async fn stream(
        &self,
        request: Request,
        _: mpsc::Sender<ModelEvent>,
        _: CancellationToken,
    ) -> Result<Reply, ModelError> {
        self.requests.lock().unwrap().push(request);
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        match call {
            1 => {
                tokio::time::timeout(Duration::from_secs(2), self.summary.started.notified())
                    .await
                    .expect("compaction did not start while the interaction was active");
                assert!(
                    !self.summary.completed.load(Ordering::SeqCst),
                    "the summary must remain pending while the interaction continues"
                );
                Ok(Reply {
                    tool_calls: vec![ToolCall {
                        id: "call-1".into(),
                        name: "fixture".into(),
                        arguments: json!({}),
                    }],
                    usage: Usage {
                        input_tokens: 100,
                        output_tokens: 20,
                        ..Default::default()
                    },
                    ..Default::default()
                })
            }
            2 => {
                self.summary_was_pending.store(
                    !self.summary.completed.load(Ordering::SeqCst),
                    Ordering::SeqCst,
                );
                self.second_request.notify_one();
                Ok(Reply {
                    text: "final answer".into(),
                    usage: Usage {
                        input_tokens: 200,
                        output_tokens: 10,
                        ..Default::default()
                    },
                    ..Default::default()
                })
            }
            other => panic!("unexpected main provider call {other}"),
        }
    }
}

struct FixtureTool;

#[async_trait]
impl Tool for FixtureTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "fixture".into(),
            description: "Fixture tool".into(),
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
        Ok("tool result".into())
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

fn seeded() -> (Vec<Message>, Memory) {
    let history = vec![
        Message::user("old task"),
        Message::assistant_text("old answer"),
    ];
    let records = history
        .iter()
        .map(|message| json!({"type":"message","message":message}))
        .collect();
    (history, Memory(records))
}

#[tokio::test]
async fn automatic_compaction_runs_while_the_current_interaction_continues() {
    let summary = Arc::new(SummaryGate::default());
    let main = Arc::new(MainGate::new(summary.clone()));
    let manager = Arc::new(
        ContextManager::new(summary.clone())
            .with_context_prune(&ContextPruneConfig {
                enabled: false,
                ..Default::default()
            })
            .with_compact_after_tokens(1_000)
            .with_compact_keep_recent_tokens(64),
    );
    let agent = Agent::new(
        main.clone(),
        vec![Arc::new(FixtureTool)],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["fixture"]),
    )
    .unwrap()
    .with_context(manager);
    let (mut history, mut store) = seeded();
    let (tx, mut rx) = mpsc::channel(256);
    let cancel = CancellationToken::new();
    let release = summary.clone();
    let wait_for_main = main.clone();
    let controller_cancel = cancel.clone();
    let controller = tokio::spawn(async move {
        if tokio::time::timeout(
            Duration::from_secs(2),
            wait_for_main.second_request.notified(),
        )
        .await
        .is_err()
        {
            controller_cancel.cancel();
            panic!("the main iteration did not continue while compaction was pending");
        }
        assert!(
            !release.completed.load(Ordering::SeqCst),
            "compaction finished before the interaction's final response"
        );
        release.release.notify_one();
    });
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        agent.run(
            Turn {
                // Over the trigger by estimate; the measured reply is under it,
                // so no mid-turn compaction replaces the background one.
                system: &"fixture ".repeat(600),
                prompt: "current task",
                history: &mut history,
                store: &mut store,
            },
            tx,
            cancel,
        ),
    )
    .await
    .expect("turn timed out while waiting for parallel compaction");
    controller.await.expect("controller failed");
    assert_eq!(result.unwrap(), "final answer");
    assert!(
        main.summary_was_pending.load(Ordering::SeqCst),
        "the second model request must run before the summary completes"
    );

    let main_requests = main.requests.lock().unwrap();
    assert_eq!(main_requests.len(), 2);
    for request in main_requests.iter() {
        assert!(
            request
                .messages
                .iter()
                .any(|message| message.text == "old answer"),
            "the summary must not be committed during the interaction"
        );
    }
    assert!(
        main_requests[1]
            .messages
            .iter()
            .any(|message| message.text == "tool result")
    );
    drop(main_requests);

    let summary_requests = summary.requests.lock().unwrap();
    assert_eq!(summary_requests.len(), 1);
    assert!(
        summary_requests[0]
            .messages
            .iter()
            .all(|message| message.text != "current task" && message.text != "tool result")
    );
    assert!(
        summary_requests[0]
            .messages
            .iter()
            .any(|message| message.text == "old answer")
    );
    drop(summary_requests);

    assert_eq!(history.len(), 6);
    assert_eq!(history[0].role, "assistant");
    assert!(history[0].text.contains("Historical summary."));
    assert_eq!(history[1].text, "old task");
    assert_eq!(history[2].text, "current task");
    assert_eq!(history[3].tool_calls[0].id, "call-1");
    assert_eq!(history[4].role, "tool");
    assert_eq!(history[4].tool_call_id.as_deref(), Some("call-1"));
    assert_eq!(history[4].text, "tool result");
    assert_eq!(history[5].text, "final answer");
    assert_eq!(
        store
            .records()
            .iter()
            .filter(|record| record["type"] == "context_checkpoint")
            .count(),
        1
    );
    assert_eq!(
        store
            .records()
            .iter()
            .filter(|record| record["type"] == "usage" && record["source"] == "compaction")
            .count(),
        1
    );
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::CompactionReport {
            input_tokens: 40,
            output_tokens: 20,
            ..
        }
    )));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, AgentEvent::ContextCommitted { .. }))
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::Finished { status, .. } if status == "completed"
    )));
}

#[tokio::test]
async fn a_failed_background_summary_keeps_the_completed_interaction() {
    use spore_models::scripted::{ScriptedProvider, Step};
    let completion = Arc::new(ScriptedProvider::new(vec![Step {
        reply: Reply {
            text: "final answer".into(),
            ..Default::default()
        },
        ..Default::default()
    }]));
    let summaries = Arc::new(ScriptedProvider::new(vec![Step {
        error: Some("summary unavailable".into()),
        ..Default::default()
    }]));
    let manager = Arc::new(ContextManager::new(summaries.clone()).with_compact_after_tokens(1));
    let agent = Agent::new(
        completion.clone(),
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, Vec::<String>::new()),
    )
    .unwrap()
    .with_context(manager);
    let (mut history, mut store) = seeded();
    let (tx, mut rx) = mpsc::channel(128);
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
    assert_eq!(result.unwrap(), "final answer");
    assert_eq!(summaries.requests().len(), 1);
    assert_eq!(history.len(), 4);
    assert_eq!(history[0].text, "old task");
    assert_eq!(history[1].text, "old answer");
    assert_eq!(history[2].text, "current task");
    assert_eq!(history[3].text, "final answer");
    assert_eq!(
        store
            .records()
            .iter()
            .filter(|record| record["type"] == "context_checkpoint")
            .count(),
        0
    );
    let mut finished = false;
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::Finished { status, text, .. } = event {
            assert_eq!(status, "completed");
            assert_eq!(text, "final answer");
            finished = true;
        }
    }
    assert!(finished);
}

struct SharedGate {
    summary_requests: Mutex<Vec<Request>>,
    main_requests: Mutex<Vec<Request>>,
    summary_calls: AtomicUsize,
    main_calls: AtomicUsize,
    summary_started: Notify,
    release: Notify,
    summary_completed: AtomicBool,
    second_main: Notify,
    summary_was_pending: AtomicBool,
}

impl SharedGate {
    fn new() -> Self {
        Self {
            summary_requests: Mutex::new(vec![]),
            main_requests: Mutex::new(vec![]),
            summary_calls: AtomicUsize::new(0),
            main_calls: AtomicUsize::new(0),
            summary_started: Notify::new(),
            release: Notify::new(),
            summary_completed: AtomicBool::new(false),
            second_main: Notify::new(),
            summary_was_pending: AtomicBool::new(false),
        }
    }
    fn is_summary(request: &Request) -> bool {
        request
            .system
            .starts_with("You are a context summarization assistant.")
            || request.system.contains("Output only the summary.")
            || request
                .messages
                .last()
                .is_some_and(|message| message.text.contains("Output only the summary."))
    }
}

#[async_trait]
impl Provider for SharedGate {
    fn model(&self) -> ModelInfo {
        model()
    }
    async fn stream(
        &self,
        request: Request,
        _: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        if Self::is_summary(&request) {
            self.summary_requests.lock().unwrap().push(request);
            let call = self.summary_calls.fetch_add(1, Ordering::SeqCst) + 1;
            assert_eq!(call, 1, "only one background summary should run");
            self.summary_started.notify_one();
            tokio::select! {
                _ = self.release.notified() => {}
                _ = cancel.cancelled() => return Err(ModelError::Cancelled),
            }
            self.summary_completed.store(true, Ordering::SeqCst);
            return Ok(Reply {
                text: "Historical summary.".into(),
                usage: Usage {
                    input_tokens: 40,
                    output_tokens: 20,
                    ..Default::default()
                },
                ..Default::default()
            });
        }
        self.main_requests.lock().unwrap().push(request);
        let call = self.main_calls.fetch_add(1, Ordering::SeqCst) + 1;
        match call {
            1 => {
                tokio::time::timeout(Duration::from_secs(2), self.summary_started.notified())
                    .await
                    .expect("background compaction did not start");
                assert!(!self.summary_completed.load(Ordering::SeqCst));
                Ok(Reply {
                    tool_calls: vec![ToolCall {
                        id: "call-1".into(),
                        name: "fixture".into(),
                        arguments: json!({}),
                    }],
                    usage: Usage {
                        input_tokens: 100,
                        output_tokens: 20,
                        ..Default::default()
                    },
                    ..Default::default()
                })
            }
            2 => {
                self.summary_was_pending.store(
                    !self.summary_completed.load(Ordering::SeqCst),
                    Ordering::SeqCst,
                );
                self.second_main.notify_one();
                Ok(Reply {
                    text: "final answer".into(),
                    usage: Usage {
                        input_tokens: 200,
                        output_tokens: 10,
                        ..Default::default()
                    },
                    ..Default::default()
                })
            }
            other => panic!("unexpected main provider call {other}"),
        }
    }
}

#[tokio::test]
async fn every_loop_and_context_preset_compacts_in_background() {
    use spore_agent::native::{Composition, Source};
    use spore_harness::native;

    for loop_source in [Source::Spore, Source::Pi] {
        for context_source in [Source::Spore, Source::Pi] {
            let provider = Arc::new(SharedGate::new());
            let config = spore_harness::config::Config {
                compact_after_tokens: 1_000,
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
                    .with_context_prune(&ContextPruneConfig {
                        enabled: false,
                        ..Default::default()
                    })
                    .with_compact_after_tokens(1_000)
                    .with_compact_keep_recent_tokens(64),
            );
            let pass = native::context(&config, provider.clone(), regular).unwrap();
            let agent = Agent::new(
                provider.clone(),
                vec![Arc::new(FixtureTool)],
                Arc::new(FakeEnvironment::default()),
                ToolPolicy::new(Mode::Act, ["fixture"]),
            )
            .unwrap()
            .with_context(pass.clone())
            .with_native_composition(config.agent_backend.clone());
            let mut history = vec![
                Message::user("old task"),
                Message::assistant_text("old answer ".repeat(100)),
            ];
            let mut store = Memory(
                history
                    .iter()
                    .map(|message| json!({"type":"message","message":message}))
                    .collect(),
            );
            let (tx, mut rx) = mpsc::channel(512);
            let cancel = CancellationToken::new();
            let wait_for_main = provider.clone();
            let release = provider.clone();
            let controller_cancel = cancel.clone();
            let controller = tokio::spawn(async move {
                if tokio::time::timeout(
                    Duration::from_secs(3),
                    wait_for_main.second_main.notified(),
                )
                .await
                .is_err()
                {
                    controller_cancel.cancel();
                    panic!("{loop_source:?}/{context_source:?}: main iteration did not continue");
                }
                assert!(
                    !release.summary_completed.load(Ordering::SeqCst),
                    "{loop_source:?}/{context_source:?}: summary finished too early"
                );
                release.release.notify_one();
            });
            let result = tokio::time::timeout(
                Duration::from_secs(6),
                agent.run(
                    Turn {
                        // Over the trigger by estimate; the measured reply is under it,
                        // so no mid-turn compaction replaces the background one.
                        system: &"fixture ".repeat(600),
                        prompt: "current task",
                        history: &mut history,
                        store: &mut store,
                    },
                    tx,
                    cancel,
                ),
            )
            .await
            .unwrap_or_else(|_| panic!("{loop_source:?}/{context_source:?}: turn timed out"));
            controller.await.unwrap_or_else(|_| {
                panic!("{loop_source:?}/{context_source:?}: main iteration did not continue")
            });
            assert_eq!(result.unwrap(), "final answer");
            assert!(
                provider.summary_was_pending.load(Ordering::SeqCst),
                "{loop_source:?}/{context_source:?}: summary was already committed"
            );
            assert_eq!(provider.main_calls.load(Ordering::SeqCst), 2);
            assert_eq!(provider.summary_requests.lock().unwrap().len(), 1);
            assert!(
                provider.summary_requests.lock().unwrap()[0]
                    .messages
                    .iter()
                    .all(|message| message.text != "current task" && message.text != "tool result"),
                "{loop_source:?}/{context_source:?}: summary includes the current interaction"
            );
            for request in provider.main_requests.lock().unwrap().iter() {
                assert!(
                    !request
                        .messages
                        .iter()
                        .any(|message| message.text.contains("Historical summary.")),
                    "{loop_source:?}/{context_source:?}: summary leaked into the running turn"
                );
            }
            let effective = match (loop_source, context_source) {
                (Source::Spore, Source::Pi) => {
                    let view = spore_agent::ContextPass::model_view(
                        pass.as_ref(),
                        Request {
                            system: "fixture".into(),
                            messages: history.clone().into(),
                            tools: vec![],
                            max_output_tokens: 100,
                        },
                    )
                    .unwrap();
                    view.messages.to_vec()
                }
                (Source::Pi, Source::Pi) => {
                    let record = store
                        .records()
                        .iter()
                        .rev()
                        .find(|record| record["type"] == "pi_session")
                        .expect("pi session checkpoint");
                    let entry = record["data"]["entries"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .rev()
                        .find(|entry| entry["type"] == "compaction")
                        .expect("pi compaction entry");
                    serde_json::from_value::<Vec<Message>>(entry["messages"].clone()).unwrap()
                }
                _ => history.clone(),
            };
            assert!(
                effective[0].text.contains("Historical summary."),
                "{loop_source:?}/{context_source:?}: effective view did not start with the summary"
            );
            let current_start = effective
                .iter()
                .position(|message| message.text == "current task")
                .expect("current prompt in effective view");
            assert_eq!(
                effective.len() - current_start,
                4,
                "{loop_source:?}/{context_source:?}: current interaction must stay complete"
            );
            assert_eq!(effective[current_start + 1].tool_calls[0].id, "call-1");
            assert_eq!(effective[current_start + 2].text, "tool result");
            assert_eq!(effective[current_start + 3].text, "final answer");
            let compaction_usage = store
                .records()
                .iter()
                .filter(|record| record["type"] == "usage" && record["source"] == "compaction")
                .count();
            assert_eq!(
                compaction_usage, 1,
                "{loop_source:?}/{context_source:?}: summary usage must be recorded once"
            );
            let mut finished = false;
            let mut context_size = None;
            while let Ok(event) = rx.try_recv() {
                match event {
                    AgentEvent::Finished { status, text, .. } => {
                        assert_eq!(status, "completed");
                        assert_eq!(text, "final answer");
                        finished = true;
                    }
                    AgentEvent::ContextSize { tokens } => context_size = Some(tokens),
                    _ => {}
                }
            }
            assert!(
                finished,
                "{loop_source:?}/{context_source:?}: turn must finish"
            );
            if let Some(record) = store
                .records()
                .iter()
                .rev()
                .find(|record| record["type"] == "pi_session")
            {
                assert_eq!(
                    record["context_tokens"].as_u64(),
                    context_size,
                    "{loop_source:?}/{context_source:?}: context estimate must be reported"
                );
            }
        }
    }
}

struct SummarySuccess;

#[async_trait]
impl Provider for SummarySuccess {
    fn model(&self) -> ModelInfo {
        model()
    }
    async fn stream(
        &self,
        _: Request,
        _: mpsc::Sender<ModelEvent>,
        _: CancellationToken,
    ) -> Result<Reply, ModelError> {
        Ok(Reply {
            text: "Historical summary.".into(),
            usage: Usage {
                input_tokens: 40,
                output_tokens: 20,
                ..Default::default()
            },
            ..Default::default()
        })
    }
}

struct WaitingMain {
    requests: Mutex<Vec<Request>>,
}

#[async_trait]
impl Provider for WaitingMain {
    fn model(&self) -> ModelInfo {
        model()
    }
    async fn stream(
        &self,
        request: Request,
        _: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        self.requests.lock().unwrap().push(request);
        cancel.cancelled().await;
        Err(ModelError::Cancelled)
    }
}

#[tokio::test]
async fn cancelling_the_turn_keeps_completed_background_summary_usage() {
    let summary = Arc::new(SummarySuccess);
    let main = Arc::new(WaitingMain {
        requests: Mutex::new(vec![]),
    });
    let manager = Arc::new(
        ContextManager::new(summary)
            .with_context_prune(&ContextPruneConfig {
                enabled: false,
                ..Default::default()
            })
            .with_compact_after_tokens(1_000)
            .with_compact_keep_recent_tokens(64),
    );
    let agent = Agent::new(
        main.clone(),
        Vec::new(),
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, std::iter::empty::<&str>()),
    )
    .unwrap()
    .with_context(manager);
    let (mut history, mut store) = seeded();
    let (tx, mut rx) = mpsc::channel(256);
    let cancel = CancellationToken::new();
    let controller_cancel = cancel.clone();
    let controller = tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(event) = rx.recv().await {
                if let AgentEvent::CompactionReport { input_tokens, .. } = event {
                    assert_eq!(input_tokens, 40);
                    return;
                }
            }
            panic!("event stream ended before the summary completed");
        })
        .await
        .expect("the background summary never completed");
        controller_cancel.cancel();
    });
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        agent.run(
            Turn {
                // Over the trigger by estimate; the measured reply is under it,
                // so no mid-turn compaction replaces the background one.
                system: &"fixture ".repeat(600),
                prompt: "current task",
                history: &mut history,
                store: &mut store,
            },
            tx,
            cancel,
        ),
    )
    .await
    .expect("turn timed out during cancellation");
    controller.await.expect("controller failed");
    assert!(result.is_err(), "the cancelled turn must fail");
    assert_eq!(main.requests.lock().unwrap().len(), 1);
    assert_eq!(history[0].text, "old task");
    assert!(
        history
            .iter()
            .all(|message| !message.text.contains("Historical summary.")),
        "a cancelled turn must not commit the background summary"
    );
    assert_eq!(
        store
            .records()
            .iter()
            .filter(|record| record["type"] == "context_checkpoint")
            .count(),
        0
    );
    assert_eq!(
        store
            .records()
            .iter()
            .filter(|record| record["type"] == "usage" && record["source"] == "compaction")
            .count(),
        1,
        "completed summary usage must be recorded when the turn is cancelled"
    );
}
