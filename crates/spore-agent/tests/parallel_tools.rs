use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::*;
use spore_models::{scripted::*, *};
use spore_policy::{fake::FakeEnvironment, *};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Barrier, Notify, mpsc};
use tokio_util::sync::CancellationToken;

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

#[derive(Default)]
struct Activity {
    active: AtomicUsize,
    max_active: AtomicUsize,
    completed: Mutex<Vec<String>>,
}
impl Activity {
    fn enter(&self) {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(active, Ordering::SeqCst);
    }
    fn leave(&self, name: &str) {
        self.completed
            .lock()
            .expect("completion lock")
            .push(name.into());
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

fn definition(name: &str) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        description: "fixture".into(),
        parameters: json!({"type":"object"}),
    }
}

fn call(id: &str, name: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: json!({}),
    }
}

fn tool_step(calls: Vec<ToolCall>) -> Step {
    Step {
        reply: Reply {
            tool_calls: calls,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn final_step(text: &str) -> Step {
    Step {
        reply: Reply {
            text: text.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

struct OverlapTool {
    name: &'static str,
    parallel_safe: bool,
    activity: Arc<Activity>,
    barrier: Option<Arc<Barrier>>,
}
#[async_trait]
impl Tool for OverlapTool {
    fn definition(&self) -> ToolDefinition {
        definition(self.name)
    }
    fn read_only(&self) -> bool {
        true
    }
    fn parallel_safe(&self) -> bool {
        self.parallel_safe
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.activity.enter();
        let result = match &self.barrier {
            Some(barrier) => tokio::time::timeout(Duration::from_secs(2), barrier.wait())
                .await
                .map(|_| ())
                .map_err(|_| ExecutionError::Failed("parallel tools did not overlap".into())),
            None => {
                tokio::time::sleep(Duration::from_millis(40)).await;
                Ok(())
            }
        };
        self.activity.leave(self.name);
        result.map(|()| format!("{} done", self.name))
    }
}

/// A read-only tool that relies on the trait default for `parallel_safe`.
struct DefaultReadTool {
    name: &'static str,
    activity: Arc<Activity>,
}
#[async_trait]
impl Tool for DefaultReadTool {
    fn definition(&self) -> ToolDefinition {
        definition(self.name)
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
        self.activity.enter();
        tokio::time::sleep(Duration::from_millis(40)).await;
        self.activity.leave(self.name);
        Ok(format!("{} done", self.name))
    }
}

struct OrderedTool {
    name: &'static str,
    activity: Arc<Activity>,
    wait_for: Option<Arc<Notify>>,
    release: Option<Arc<Notify>>,
}
#[async_trait]
impl Tool for OrderedTool {
    fn definition(&self) -> ToolDefinition {
        definition(self.name)
    }
    fn read_only(&self) -> bool {
        true
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.activity.enter();
        let mut failure = None;
        if let Some(wait_for) = &self.wait_for
            && tokio::time::timeout(Duration::from_secs(2), wait_for.notified())
                .await
                .is_err()
        {
            failure = Some(ExecutionError::Failed(
                "parallel sibling did not finish".into(),
            ));
        }
        if failure.is_none()
            && let Some(release) = &self.release
        {
            release.notify_one();
        }
        self.activity.leave(self.name);
        match failure {
            Some(error) => Err(error),
            None => Ok(format!("{} done", self.name)),
        }
    }
}

struct GatedTool {
    name: &'static str,
    read_only: bool,
    parallel_safe: bool,
    started: Arc<AtomicUsize>,
    release: Option<Arc<Notify>>,
}
#[async_trait]
impl Tool for GatedTool {
    fn definition(&self) -> ToolDefinition {
        definition(self.name)
    }
    fn read_only(&self) -> bool {
        self.read_only
    }
    fn parallel_safe(&self) -> bool {
        self.parallel_safe
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.started.fetch_add(1, Ordering::SeqCst);
        if let Some(release) = &self.release {
            tokio::time::timeout(Duration::from_secs(2), release.notified())
                .await
                .map_err(|_| ExecutionError::Failed(format!("{} was not released", self.name)))?;
        }
        Ok(format!("{} done", self.name))
    }
}

/// Records actual execution boundaries, rather than ordered result events.
struct BatchTool {
    name: &'static str,
    read_only: bool,
    failure: Option<&'static str>,
    events: Arc<Mutex<Vec<String>>>,
    barrier: Option<Arc<Barrier>>,
}
#[async_trait]
impl Tool for BatchTool {
    fn definition(&self) -> ToolDefinition {
        definition(self.name)
    }
    fn read_only(&self) -> bool {
        self.read_only
    }
    fn parallel_safe(&self) -> bool {
        self.read_only
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.events
            .lock()
            .unwrap()
            .push(format!("{}:start", self.name));
        if let Some(barrier) = &self.barrier {
            tokio::time::timeout(Duration::from_secs(2), barrier.wait())
                .await
                .expect("following readers did not overlap");
        }
        self.events
            .lock()
            .unwrap()
            .push(format!("{}:end", self.name));
        match self.failure {
            Some("denied") => Err(ExecutionError::Denied("execution denied".into())),
            Some(_) => Err(ExecutionError::Failed("edit failed".into())),
            None => Ok("done".into()),
        }
    }
}

struct FailingTool {
    name: &'static str,
    fail: bool,
}
#[async_trait]
impl Tool for FailingTool {
    fn definition(&self) -> ToolDefinition {
        definition(self.name)
    }
    fn read_only(&self) -> bool {
        true
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        if self.fail {
            Err(ExecutionError::Denied("fixture read failed".into()))
        } else {
            Ok(format!("{} done", self.name))
        }
    }
}

struct SlowTool {
    name: &'static str,
    started: Arc<AtomicUsize>,
}
#[async_trait]
impl Tool for SlowTool {
    fn definition(&self) -> ToolDefinition {
        definition(self.name)
    }
    fn read_only(&self) -> bool {
        true
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.started.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(format!("{} done", self.name))
    }
}

async fn wait_started(started: &AtomicUsize, expected: usize) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while started.load(Ordering::SeqCst) < expected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("tool did not start in time");
}

fn ids(records: &[Value], kind: &str) -> Vec<String> {
    records
        .iter()
        .filter(|record| record["type"] == kind)
        .map(|record| record["id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

struct RecordingHook {
    events: Arc<Mutex<Vec<String>>>,
    deny: bool,
}
#[async_trait]
impl ToolHook for RecordingHook {
    async fn before_tool_call(&self, call: &ToolCall) -> Result<(), ExecutionError> {
        self.events
            .lock()
            .expect("hook events")
            .push(format!("before:{}", call.name));
        if self.deny {
            return Err(ExecutionError::Denied("hook denied".into()));
        }
        Ok(())
    }
    async fn after_tool_call(&self, call: &ToolCall, result: &str, is_error: bool) {
        self.events
            .lock()
            .expect("hook events")
            .push(format!("after:{}:{result}:{is_error}", call.name));
    }
}

struct EarlyTool {
    started: Arc<Notify>,
    executed: Arc<AtomicUsize>,
}
#[async_trait]
impl Tool for EarlyTool {
    fn definition(&self) -> ToolDefinition {
        definition("search")
    }
    fn read_only(&self) -> bool {
        true
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn early_start(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.executed.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        Ok("early result".into())
    }
}

struct EarlyProvider {
    call: ToolCall,
    started: Arc<Notify>,
    requests: AtomicUsize,
    truncated: bool,
}
#[async_trait]
impl Provider for EarlyProvider {
    fn model(&self) -> ModelInfo {
        ModelInfo::default()
    }
    async fn stream(
        &self,
        _: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        let request = self.requests.fetch_add(1, Ordering::SeqCst);
        if request > 0 {
            return Ok(Reply {
                text: "done".into(),
                ..Default::default()
            });
        }
        events
            .send(ModelEvent::FirstResponse)
            .await
            .map_err(|_| ModelError::Cancelled)?;
        events
            .send(ModelEvent::ToolCallReady(self.call.clone()))
            .await
            .map_err(|_| ModelError::Cancelled)?;
        tokio::select! {
            _ = cancel.cancelled() => return Err(ModelError::Cancelled),
            _ = self.started.notified() => {
                return Err(ModelError::Invalid("tool started before the final stop reason".into()));
            }
            _ = tokio::time::sleep(Duration::from_millis(30)) => {}
        }
        Ok(Reply {
            tool_calls: vec![self.call.clone()],
            truncated: self.truncated,
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn eligible_tool_waits_for_the_final_stop_reason_and_runs_once() {
    let started = Arc::new(Notify::new());
    let executed = Arc::new(AtomicUsize::new(0));
    let tool = Arc::new(EarlyTool {
        started: started.clone(),
        executed: executed.clone(),
    });
    let provider = Arc::new(EarlyProvider {
        call: call("early", "search"),
        started,
        requests: AtomicUsize::new(0),
        truncated: false,
    });
    let agent = Agent::new(
        provider,
        vec![tool],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["search"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    let result = agent
        .run(
            Turn {
                system: "fixture",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result, "done");
    assert_eq!(executed.load(Ordering::SeqCst), 1);
    let outcome = store
        .0
        .iter()
        .find(|record| record["type"] == "tool_outcome")
        .expect("tool outcome");
    assert_eq!(outcome["id"], "early");
    assert!(
        outcome["message"]["text"]
            .as_str()
            .unwrap()
            .contains("early result")
    );
}

#[tokio::test]
async fn truncated_stream_never_starts_a_ready_read_only_tool() {
    let started = Arc::new(Notify::new());
    let executed = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(EarlyProvider {
        call: call("truncated", "search"),
        started: started.clone(),
        requests: AtomicUsize::new(0),
        truncated: true,
    });
    let agent = Agent::new(
        provider,
        vec![Arc::new(EarlyTool {
            started,
            executed: executed.clone(),
        })],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["search"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    let result = agent
        .run(
            Turn {
                system: "fixture",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result, "done");
    assert_eq!(executed.load(Ordering::SeqCst), 0);
    assert!(!store.0.iter().any(|record| record["type"] == "tool_intent"));
    let outcome = store
        .0
        .iter()
        .find(|record| record["type"] == "tool_outcome")
        .unwrap();
    assert_eq!(outcome["message"]["is_error"], true);
    assert!(
        outcome["message"]["text"]
            .as_str()
            .unwrap()
            .contains("arguments may be truncated")
    );
}

#[tokio::test]
async fn parallel_safe_read_only_calls_overlap() {
    let activity = Arc::new(Activity::default());
    let barrier = Arc::new(Barrier::new(2));
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(OverlapTool {
            name: "read_a",
            parallel_safe: true,
            activity: activity.clone(),
            barrier: Some(barrier.clone()),
        }),
        Arc::new(OverlapTool {
            name: "read_b",
            parallel_safe: true,
            activity: activity.clone(),
            barrier: Some(barrier),
        }),
    ];
    let provider = Arc::new(ScriptedProvider::new(vec![
        tool_step(vec![call("a", "read_a"), call("b", "read_b")]),
        final_step("done"),
    ]));
    let agent = Agent::new(
        provider,
        tools,
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["read_a", "read_b"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    let result = agent
        .run(
            Turn {
                system: "fixture",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result, "done");
    assert_eq!(activity.max_active.load(Ordering::SeqCst), 2);
    let mut completed = activity.completed.lock().expect("completion lock").clone();
    completed.sort();
    assert_eq!(completed, ["read_a", "read_b"]);
    assert_eq!(ids(&store.0, "tool_outcome"), ["a", "b"]);
}

#[tokio::test]
async fn read_only_tools_stay_sequential_without_opt_in() {
    let activity = Arc::new(Activity::default());
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(DefaultReadTool {
            name: "read_a",
            activity: activity.clone(),
        }),
        Arc::new(DefaultReadTool {
            name: "read_b",
            activity: activity.clone(),
        }),
    ];
    let provider = Arc::new(ScriptedProvider::new(vec![
        tool_step(vec![call("a", "read_a"), call("b", "read_b")]),
        final_step("done"),
    ]));
    let agent = Agent::new(
        provider,
        tools,
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["read_a", "read_b"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    agent
        .run(
            Turn {
                system: "fixture",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(activity.max_active.load(Ordering::SeqCst), 1);
    assert_eq!(
        *activity.completed.lock().expect("completion lock"),
        ["read_a", "read_b"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn completion_order_does_not_change_journal_finalization_or_events() {
    let activity = Arc::new(Activity::default());
    let b_done = Arc::new(Notify::new());
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(OrderedTool {
            name: "read_a",
            activity: activity.clone(),
            wait_for: Some(b_done.clone()),
            release: None,
        }),
        Arc::new(OrderedTool {
            name: "read_b",
            activity: activity.clone(),
            wait_for: None,
            release: Some(b_done),
        }),
    ];
    let provider = Arc::new(ScriptedProvider::new(vec![
        tool_step(vec![call("a", "read_a"), call("b", "read_b")]),
        final_step("done"),
    ]));
    let agent = Agent::new(
        provider,
        tools,
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["read_a", "read_b"]),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    let result = agent
        .run(
            Turn {
                system: "fixture",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result, "done");
    // read_b finished first, but every durable and observable artifact keeps
    // assistant call order.
    assert_eq!(
        *activity.completed.lock().expect("completion lock"),
        vec!["read_b".to_owned(), "read_a".to_owned()]
    );
    assert_eq!(ids(&store.0, "tool_intent"), ["a", "b"]);
    assert_eq!(ids(&store.0, "tool_outcome"), ["a", "b"]);
    assert_eq!(
        history
            .iter()
            .filter(|message| message.role == "tool")
            .map(|message| message.tool_call_id.clone().unwrap_or_default())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    let mut started = vec![];
    let mut finished = vec![];
    let mut timing = vec![];
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::ToolStarted { id, .. } => started.push(id),
            AgentEvent::ToolFinished { id, .. } => finished.push(id),
            AgentEvent::ToolTiming { id, .. } => timing.push(id),
            _ => {}
        }
    }
    assert_eq!(started, ["a", "b"]);
    assert_eq!(finished, ["a", "b"]);
    assert_eq!(timing, ["a", "b"]);
}

struct DelayedOutcomeTool(u8);
#[async_trait]
impl Tool for DelayedOutcomeTool {
    fn definition(&self) -> ToolDefinition {
        definition("read")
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
        tokio::time::sleep(Duration::from_millis(20)).await;
        match self.0 {
            0 => Ok("read result".into()),
            1 => Err(ExecutionError::Failed("fixture failure".into())),
            _ => Err(ExecutionError::Cancelled),
        }
    }
}

#[tokio::test]
async fn delayed_native_success_failure_and_cancel_return_one_measured_outcome() {
    for outcome in 0..3 {
        let agent = Agent::new(
            Arc::new(ScriptedProvider::new(vec![
                tool_step(vec![call("delayed", "read")]),
                final_step("done"),
            ])),
            vec![Arc::new(DelayedOutcomeTool(outcome))],
            Arc::new(FakeEnvironment::default()),
            ToolPolicy::new(Mode::Act, ["read"]),
        )
        .unwrap();
        let (tx, mut rx) = mpsc::channel(128);
        let mut history = vec![];
        let mut store = Memory::default();
        agent
            .run(
                Turn {
                    system: "fixture",
                    prompt: "work",
                    history: &mut history,
                    store: &mut store,
                },
                tx,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let mut finishes = 0;
        let mut timings = 0;
        while let Ok(event) = rx.try_recv() {
            match event {
                AgentEvent::ToolFinished { id, is_error, .. } => {
                    assert_eq!(id, "delayed");
                    assert_eq!(is_error, outcome != 0);
                    finishes += 1;
                }
                AgentEvent::ToolTiming {
                    id,
                    name,
                    duration_ms,
                } => {
                    assert_eq!(id, "delayed");
                    assert_eq!(name, "read");
                    assert!(duration_ms >= 10, "native timer lost the controlled delay");
                    timings += 1;
                }
                _ => {}
            }
        }
        assert_eq!((finishes, timings), (1, 1));
    }
}

#[tokio::test]
async fn mutations_are_barriers_between_parallel_read_groups() {
    let read_a_started = Arc::new(AtomicUsize::new(0));
    let mutation_started = Arc::new(AtomicUsize::new(0));
    let read_b_started = Arc::new(AtomicUsize::new(0));
    let release_read_a = Arc::new(Notify::new());
    let release_mutation = Arc::new(Notify::new());
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(GatedTool {
            name: "read_a",
            read_only: true,
            parallel_safe: true,
            started: read_a_started.clone(),
            release: Some(release_read_a.clone()),
        }),
        // Deliberately claims parallel safety while mutating: read_only must
        // still make it a barrier.
        Arc::new(GatedTool {
            name: "mutate",
            read_only: false,
            parallel_safe: true,
            started: mutation_started.clone(),
            release: Some(release_mutation.clone()),
        }),
        Arc::new(GatedTool {
            name: "read_b",
            read_only: true,
            parallel_safe: true,
            started: read_b_started.clone(),
            release: None,
        }),
    ];
    let provider = Arc::new(ScriptedProvider::new(vec![
        tool_step(vec![
            call("a", "read_a"),
            call("m", "mutate"),
            call("b", "read_b"),
        ]),
        final_step("done"),
    ]));
    let agent = Agent::new(
        provider,
        tools,
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["read_a", "mutate", "read_b"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    let control = async {
        wait_started(&read_a_started, 1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            mutation_started.load(Ordering::SeqCst),
            0,
            "mutation started before the earlier read group finished"
        );
        release_read_a.notify_one();
        wait_started(&mutation_started, 1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            read_b_started.load(Ordering::SeqCst),
            0,
            "read started while the mutation barrier was active"
        );
        release_mutation.notify_one();
        wait_started(&read_b_started, 1).await;
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            agent.run(
                Turn {
                    system: "fixture",
                    prompt: "work",
                    history: &mut history,
                    store: &mut store,
                },
                tx,
                CancellationToken::new(),
            ),
            control
        )
    })
    .await
    .expect("mutation barrier test timed out");
    assert_eq!(result.unwrap(), "done");
    assert_eq!(ids(&store.0, "tool_intent"), ["a", "m", "b"]);
    assert_eq!(ids(&store.0, "tool_outcome"), ["a", "m", "b"]);
}

#[tokio::test]
async fn a_batched_check_waits_for_successful_failed_and_denied_edits() {
    for failure in [None, Some("failed"), Some("denied")] {
        let events = Arc::new(Mutex::new(vec![]));
        let tools: Vec<Arc<dyn Tool>> = vec![
            Arc::new(BatchTool {
                name: "edit",
                read_only: false,
                failure,
                events: events.clone(),
                barrier: None,
            }),
            Arc::new(BatchTool {
                name: "bash",
                read_only: false,
                failure: None,
                events: events.clone(),
                barrier: None,
            }),
        ];
        let provider = Arc::new(ScriptedProvider::new(vec![
            tool_step(vec![call("edit-1", "edit"), call("check-1", "bash")]),
            final_step("done"),
        ]));
        let agent = Agent::new(
            provider.clone(),
            tools,
            Arc::new(FakeEnvironment::default()),
            ToolPolicy::new(Mode::Act, ["edit", "bash"]),
        )
        .unwrap();
        let (tx, _rx) = mpsc::channel(128);
        let mut history = vec![];
        let mut store = Memory::default();
        agent
            .run(
                Turn {
                    system: "fixture",
                    prompt: "work",
                    history: &mut history,
                    store: &mut store,
                },
                tx,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            *events.lock().unwrap(),
            ["edit:start", "edit:end", "bash:start", "bash:end"]
        );
        let outcomes = store
            .0
            .iter()
            .filter(|record| record["type"] == "tool_outcome")
            .collect::<Vec<_>>();
        assert_eq!(outcomes.len(), 2);
        assert_eq!(outcomes[0]["message"]["is_error"], failure.is_some());
        assert_eq!(outcomes[1]["message"]["is_error"], false);
        provider.assert_finished().unwrap();
    }
}

#[tokio::test]
async fn a_preflight_denied_edit_does_not_run_the_batched_check() {
    let events = Arc::new(Mutex::new(vec![]));
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(BatchTool {
            name: "edit",
            read_only: false,
            failure: None,
            events: events.clone(),
            barrier: None,
        }),
        Arc::new(BatchTool {
            name: "bash",
            read_only: false,
            failure: None,
            events: events.clone(),
            barrier: None,
        }),
    ];
    let provider = Arc::new(ScriptedProvider::new(vec![tool_step(vec![
        call("edit-1", "edit"),
        call("check-1", "bash"),
    ])]));
    let hook_events = Arc::new(Mutex::new(vec![]));
    let agent = Agent::new(
        provider.clone(),
        tools,
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["edit", "bash"]),
    )
    .unwrap();
    agent.set_hooks(vec![Arc::new(RecordingHook {
        events: hook_events.clone(),
        deny: true,
    })]);
    let (tx, _rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    let error = agent
        .run(
            Turn {
                system: "fixture",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("hook denied"));
    assert!(events.lock().unwrap().is_empty());
    assert_eq!(*hook_events.lock().unwrap(), ["before:edit"]);
    assert!(ids(&store.0, "tool_intent").is_empty());
    provider.assert_finished().unwrap();
}

#[tokio::test]
async fn following_readers_overlap_only_after_the_mutation_ends() {
    let events = Arc::new(Mutex::new(vec![]));
    let barrier = Arc::new(Barrier::new(2));
    let tools: Vec<Arc<dyn Tool>> = ["edit", "read_a", "read_b"]
        .into_iter()
        .map(|name| {
            let read_only = name != "edit";
            Arc::new(BatchTool {
                name,
                read_only,
                failure: None,
                events: events.clone(),
                barrier: read_only.then(|| barrier.clone()),
            }) as Arc<dyn Tool>
        })
        .collect();
    let provider = Arc::new(ScriptedProvider::new(vec![
        tool_step(vec![
            call("m", "edit"),
            call("a", "read_a"),
            call("b", "read_b"),
        ]),
        final_step("done"),
    ]));
    let agent = Agent::new(
        provider.clone(),
        tools,
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["edit", "read_a", "read_b"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    agent
        .run(
            Turn {
                system: "fixture",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let events = events.lock().unwrap();
    assert_eq!(&events[..2], ["edit:start", "edit:end"]);
    assert!(events[2..4].iter().all(|event| event.ends_with(":start")));
    assert!(events[4..].iter().all(|event| event.ends_with(":end")));
    provider.assert_finished().unwrap();
}

#[tokio::test]
async fn a_tool_error_is_finalized_in_order_without_cancelling_siblings() {
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(FailingTool {
            name: "read_a",
            fail: true,
        }),
        Arc::new(FailingTool {
            name: "read_b",
            fail: false,
        }),
    ];
    let provider = Arc::new(ScriptedProvider::new(vec![
        tool_step(vec![call("a", "read_a"), call("b", "read_b")]),
        final_step("done"),
    ]));
    let agent = Agent::new(
        provider,
        tools,
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["read_a", "read_b"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    let result = agent
        .run(
            Turn {
                system: "fixture",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result, "done");
    let outcomes = store
        .0
        .iter()
        .filter(|record| record["type"] == "tool_outcome")
        .collect::<Vec<_>>();
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0]["id"], "a");
    assert_eq!(outcomes[0]["message"]["is_error"], true);
    assert!(
        outcomes[0]["message"]["text"]
            .as_str()
            .unwrap()
            .contains("fixture read failed")
    );
    assert_eq!(outcomes[1]["id"], "b");
    assert_eq!(outcomes[1]["message"]["is_error"], false);
}

#[tokio::test]
async fn cancellation_aborts_a_parallel_group_without_fake_outcomes() {
    let started = Arc::new(AtomicUsize::new(0));
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(SlowTool {
            name: "read_a",
            started: started.clone(),
        }),
        Arc::new(SlowTool {
            name: "read_b",
            started: started.clone(),
        }),
    ];
    let provider = Arc::new(ScriptedProvider::new(vec![tool_step(vec![
        call("a", "read_a"),
        call("b", "read_b"),
    ])]));
    let agent = Agent::new(
        provider,
        tools,
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["read_a", "read_b"]),
    )
    .unwrap();
    let cancel = CancellationToken::new();
    let (tx, mut rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    let control = {
        let cancel = cancel.clone();
        let started = started.clone();
        async move {
            wait_started(&started, 1).await;
            wait_started(&started, 2).await;
            cancel.cancel();
        }
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            agent.run(
                Turn {
                    system: "fixture",
                    prompt: "work",
                    history: &mut history,
                    store: &mut store,
                },
                tx,
                cancel.clone(),
            ),
            control
        )
    })
    .await
    .expect("cancellation did not stop the parallel group");
    let error = result.unwrap_err();
    assert!(error.to_string().contains("cancelled"), "{error}");
    assert!(
        !store
            .0
            .iter()
            .any(|record| record["type"] == "tool_outcome")
    );
    let mut statuses = vec![];
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::Finished { status, .. } = event {
            statuses.push(status);
        }
    }
    assert_eq!(statuses, ["cancelled"]);
}

#[tokio::test]
async fn hooks_wrap_tool_execution_in_registration_order() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let tool = Arc::new(FailingTool {
        name: "read_a",
        fail: false,
    });
    let provider = Arc::new(ScriptedProvider::new(vec![
        tool_step(vec![call("a", "read_a")]),
        final_step("done"),
    ]));
    let agent = Agent::new(
        provider,
        vec![tool],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["read_a"]),
    )
    .unwrap();
    agent.set_hooks(vec![Arc::new(RecordingHook {
        events: events.clone(),
        deny: false,
    })]);
    let (tx, _rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    agent
        .run(
            Turn {
                system: "fixture",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        events.lock().expect("hook events").as_slice(),
        ["before:read_a", "after:read_a:read_a done:false"]
    );
}

#[tokio::test]
async fn a_before_hook_can_fail_closed_before_intent_and_execution() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let tool = Arc::new(FailingTool {
        name: "read_a",
        fail: false,
    });
    let provider = Arc::new(ScriptedProvider::new(vec![tool_step(vec![call(
        "a", "read_a",
    )])]));
    let agent = Agent::new(
        provider,
        vec![tool],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["read_a"]),
    )
    .unwrap();
    agent.set_hooks(vec![Arc::new(RecordingHook { events, deny: true })]);
    let (tx, _rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    let error = agent
        .run(
            Turn {
                system: "fixture",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("hook denied"));
    assert!(ids(&store.0, "tool_intent").is_empty());
    assert_eq!(ids(&store.0, "tool_outcome"), ["a"]);
    let outcome = store
        .0
        .iter()
        .find(|record| record["type"] == "tool_outcome" && record["id"] == "a")
        .expect("not-executed outcome");
    assert_eq!(outcome["message"]["is_error"], true);
    assert!(
        outcome["message"]["text"]
            .as_str()
            .is_some_and(|text| text.contains("tool call not executed")),
        "{outcome}"
    );
}

/// Early tool that ignores cancellation until released by the test.
struct StubbornTool {
    started: Arc<Notify>,
    release: Arc<Notify>,
    executed: Arc<AtomicUsize>,
    name: &'static str,
    early: bool,
    cooperative: bool,
    dropped: Arc<AtomicUsize>,
}
struct DropCount(Arc<AtomicUsize>);
impl Drop for DropCount {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
#[async_trait]
impl Tool for StubbornTool {
    fn definition(&self) -> ToolDefinition {
        definition(self.name)
    }
    fn read_only(&self) -> bool {
        true
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn early_start(&self) -> bool {
        self.early
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        let _guard = DropCount(self.dropped.clone());
        self.executed.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        if self.cooperative {
            cancel.cancelled().await;
            return Err(ExecutionError::Failed("cancelled".into()));
        }
        self.release.notified().await;
        Ok(format!("{} result", self.name))
    }
}

struct MixedProvider {
    calls: Vec<ToolCall>,
    started: Arc<Notify>,
    requests: AtomicUsize,
}
#[async_trait]
impl Provider for MixedProvider {
    fn model(&self) -> ModelInfo {
        ModelInfo::default()
    }
    async fn stream(
        &self,
        _: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        if self.requests.fetch_add(1, Ordering::SeqCst) > 0 {
            return Ok(Reply {
                text: "done".into(),
                ..Default::default()
            });
        }
        events
            .send(ModelEvent::FirstResponse)
            .await
            .map_err(|_| ModelError::Cancelled)?;
        events
            .send(ModelEvent::ToolCallReady(self.calls[0].clone()))
            .await
            .map_err(|_| ModelError::Cancelled)?;
        tokio::select! {
            _ = cancel.cancelled() => return Err(ModelError::Cancelled),
            _ = self.started.notified() => return Err(ModelError::Invalid("tool started before final reply".into())),
            _ = tokio::time::sleep(Duration::from_millis(10)) => {}
        }
        Ok(Reply {
            tool_calls: self.calls.clone(),
            ..Default::default()
        })
    }
}

struct Adopted {
    agent: Agent,
    executed: Arc<AtomicUsize>,
    release: Arc<Notify>,
    dropped: Arc<AtomicUsize>,
    sibling_dropped: Arc<AtomicUsize>,
}
fn adopted_agent(mixed: bool) -> Adopted {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let executed = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));
    let sibling_dropped = Arc::new(AtomicUsize::new(0));
    let mut tools: Vec<Arc<dyn Tool>> = vec![Arc::new(StubbornTool {
        started: started.clone(),
        release: release.clone(),
        executed: executed.clone(),
        name: "search",
        early: true,
        cooperative: false,
        dropped: dropped.clone(),
    })];
    let mut calls = vec![call("early", "search")];
    let mut allowed = vec!["search"];
    if mixed {
        tools.push(Arc::new(StubbornTool {
            started: Arc::new(Notify::new()),
            release: release.clone(),
            executed: Arc::new(AtomicUsize::new(0)),
            name: "sibling",
            early: false,
            cooperative: true,
            dropped: sibling_dropped.clone(),
        }));
        calls.push(call("regular", "sibling"));
        allowed.push("sibling");
    }
    let provider = Arc::new(MixedProvider {
        calls,
        started,
        requests: AtomicUsize::new(0),
    });
    let agent = Agent::new(
        provider,
        tools,
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, allowed),
    )
    .unwrap();
    Adopted {
        agent,
        executed,
        release,
        dropped,
        sibling_dropped,
    }
}

async fn run_adopted(
    adopted: &Adopted,
    cancel: CancellationToken,
) -> (Result<String, AgentError>, Vec<Value>) {
    let (tx, _rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    let result = adopted
        .agent
        .run(
            Turn {
                system: "fixture",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            cancel,
        )
        .await;
    (result, store.0)
}

#[tokio::test]
async fn cancellation_releases_a_single_noncooperative_adopted_tool() {
    let adopted = adopted_agent(false);
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        trigger.cancel();
    });
    let (result, records) =
        tokio::time::timeout(Duration::from_secs(2), run_adopted(&adopted, cancel))
            .await
            .expect("cancellation must release the engine");
    assert!(matches!(result, Err(AgentError::Stopped(_))));
    assert_eq!(adopted.executed.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(adopted.dropped.load(Ordering::SeqCst), 1, "task aborted");
    assert!(records.iter().all(|r| r["type"] != "tool_outcome"));
}

#[tokio::test]
async fn cancellation_aborts_and_joins_siblings_of_an_adopted_tool() {
    let adopted = adopted_agent(true);
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        trigger.cancel();
    });
    let (result, records) =
        tokio::time::timeout(Duration::from_secs(2), run_adopted(&adopted, cancel))
            .await
            .expect("cancellation must release the mixed group");
    assert!(matches!(result, Err(AgentError::Stopped(_))));
    assert_eq!(adopted.dropped.load(Ordering::SeqCst), 1);
    assert_eq!(adopted.sibling_dropped.load(Ordering::SeqCst), 1, "joined");
    assert!(records.iter().all(|r| r["type"] != "tool_outcome"));
}

#[tokio::test]
async fn a_completion_racing_with_cancellation_keeps_its_real_result() {
    let adopted = adopted_agent(false);
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let release = adopted.release.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        release.notify_one();
        tokio::time::sleep(Duration::from_millis(100)).await;
        trigger.cancel();
    });
    let (result, records) =
        tokio::time::timeout(Duration::from_secs(2), run_adopted(&adopted, cancel))
            .await
            .expect("run finishes");
    assert_eq!(result.unwrap(), "done");
    let outcomes: Vec<_> = records
        .iter()
        .filter(|r| r["type"] == "tool_outcome")
        .collect();
    assert_eq!(outcomes.len(), 1);
    assert!(
        outcomes[0]["message"]["text"]
            .as_str()
            .unwrap()
            .contains("search result")
    );
    assert_eq!(adopted.executed.load(Ordering::SeqCst), 1);
}
