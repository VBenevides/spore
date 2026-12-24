use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::*;
use spore_models::{scripted::*, *};
use spore_policy::{
    fake::FakeEnvironment,
    guard::{Guard, GuardPolicy},
    *,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::mpsc;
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
struct CountTool(Arc<AtomicUsize>);
#[async_trait]
impl Tool for CountTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "count".into(),
            description: "fixture".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn read_only(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("done".into())
    }
}
struct EditTool;
#[async_trait]
impl Tool for EditTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "edit".into(),
            description: "fixture".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn read_only(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        Ok("edited".into())
    }
}
struct OnceGate {
    allowed: bool,
    requests: Arc<AtomicUsize>,
}
#[async_trait]
impl ApprovalGate for OnceGate {
    async fn request(
        &self,
        call: &ToolCall,
        _: &mpsc::Sender<AgentEvent>,
        _: &CancellationToken,
    ) -> Result<Value, ExecutionError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        if !self.allowed {
            return Err(ExecutionError::Denied("fixture denied".into()));
        }
        Ok(json!({"decision":"allow_once","tool_id":call.id}))
    }
}
#[tokio::test]
async fn approvals_are_opt_in_enabled_only_and_saved_before_intent() {
    for (enabled, allowed, expected_requests, expected_effects) in
        [(false, true, 0, 0), (true, false, 1, 0), (true, true, 1, 1)]
    {
        let count = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let agent = Agent::new(
            Arc::new(ScriptedProvider::new(vec![
                step(vec![call()]),
                step(vec![]),
            ])),
            vec![Arc::new(CountTool(count.clone()))],
            Arc::new(FakeEnvironment::default()),
            ToolPolicy::new(Mode::Act, if enabled { vec!["count"] } else { vec![] }),
        )
        .unwrap()
        .with_approvals(Arc::new(OnceGate {
            allowed,
            requests: requests.clone(),
        }));
        let (tx, _rx) = mpsc::channel(64);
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
            .await;
        assert_eq!(requests.load(Ordering::SeqCst), expected_requests);
        assert_eq!(count.load(Ordering::SeqCst), expected_effects);
        assert_eq!(result.is_ok(), expected_effects == 1);
        if expected_effects == 1 {
            let approval = store
                .0
                .iter()
                .position(|record| record["type"] == "tool_approval")
                .unwrap();
            let intent = store
                .0
                .iter()
                .position(|record| record["type"] == "tool_intent")
                .unwrap();
            assert!(approval < intent);
        }
    }
}

struct BashTool(Arc<AtomicUsize>);
#[async_trait]
impl Tool for BashTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "bash".into(),
            description: "fixture".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn read_only(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("status: ok".into())
    }
}
struct FailingBashTool;
#[async_trait]
impl Tool for FailingBashTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "bash".into(),
            description: "fixture".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn read_only(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        Err(ExecutionError::Failed("pytest failed".into()))
    }
}
struct TruncatedBashTool;
#[async_trait]
impl Tool for TruncatedBashTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "bash".into(),
            description: "fixture".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn read_only(&self) -> bool {
        false
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn early_start(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        Ok("status: ok\n[tool result truncated]".into())
    }
}
struct CancellingEditTool;
#[async_trait]
impl Tool for CancellingEditTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "edit".into(),
            description: "fixture".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn read_only(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        cancel.cancel();
        Err(ExecutionError::Cancelled)
    }
}
struct DenyEditGate;
#[async_trait]
impl ApprovalGate for DenyEditGate {
    async fn request(
        &self,
        call: &ToolCall,
        _: &mpsc::Sender<AgentEvent>,
        _: &CancellationToken,
    ) -> Result<Value, ExecutionError> {
        if call.name == "edit" {
            Err(ExecutionError::Denied("fixture edit denied".into()))
        } else {
            Ok(json!({"decision":"allow_once","tool_id":call.id}))
        }
    }
}
fn guarded_policy() -> ToolPolicy {
    let guard = Guard::new(GuardPolicy::default()).expect("guard");
    ToolPolicy::new(Mode::Act, ["bash"]).with_guard(PermissionMode::Guarded, Arc::new(guard))
}
#[tokio::test]
async fn guard_denied_download_returns_a_tool_error_and_continues() {
    let count = Arc::new(AtomicUsize::new(0));
    let guard = Guard::new(GuardPolicy::default()).unwrap();
    guard.set_approval_policy(spore_policy::approval_policy::Mode::Off);
    let policy =
        ToolPolicy::new(Mode::Act, ["bash"]).with_guard(PermissionMode::Guarded, Arc::new(guard));
    let provider = Arc::new(ScriptedProvider::new(vec![
        step(vec![ToolCall {
            id: "download-1".into(),
            name: "bash".into(),
            arguments: json!({"command": "curl https://example.com/package.tgz"}),
        }]),
        Step {
            reply: Reply {
                text: "finished without the download".into(),
                ..Default::default()
            },
            ..Default::default()
        },
    ]));
    let agent = Agent::new(
        provider.clone(),
        vec![Arc::new(BashTool(count.clone()))],
        Arc::new(FakeEnvironment::default()),
        policy,
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(64);
    let mut history = vec![];
    let mut store = Memory::default();
    let text = agent
        .run(
            Turn {
                system: "fixture",
                prompt: "start the servers",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .expect("a denied optional tool must not stop the turn");
    assert_eq!(text, "finished without the download");
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert_eq!(provider.requests().len(), 2);
    assert!(!store.0.iter().any(|record| record["type"] == "tool_intent"));
    let outcome = store
        .0
        .iter()
        .find(|record| record["type"] == "tool_outcome")
        .unwrap();
    assert_eq!(outcome["id"], "download-1");
    assert_eq!(outcome["message"]["tool_call_id"], "download-1");
    assert_eq!(outcome["message"]["is_error"], true);
    assert!(
        outcome["message"]["text"]
            .as_str()
            .unwrap()
            .contains("download tools are blocked while approvals are off")
    );
    assert!(provider.requests()[1].messages.iter().any(|message| {
        message.role == "tool" && message.text.contains("download tools are blocked")
    }));
}

#[tokio::test]
async fn guard_hard_deny_becomes_an_ask_without_dispatch() {
    let count = Arc::new(AtomicUsize::new(0));
    let agent = Agent::new(
        Arc::new(ScriptedProvider::new(vec![step(vec![ToolCall {
            id: "call-1".into(),
            name: "bash".into(),
            arguments: json!({"command": "rm -rf /"}),
        }])])),
        vec![Arc::new(BashTool(count.clone()))],
        Arc::new(FakeEnvironment::default()),
        guarded_policy(),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(64);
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
    assert!(error.to_string().contains("approval required"), "{error}");
    assert!(
        error
            .to_string()
            .contains("hard-denied command matched rule"),
        "{error}"
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert!(!store.0.iter().any(|record| record["type"] == "tool_intent"));
    assert_not_executed(&store, "call-1");
}
#[tokio::test]
async fn denied_approval_records_not_executed_outcome() {
    let count = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(AtomicUsize::new(0));
    let agent = Agent::new(
        Arc::new(ScriptedProvider::new(vec![step(vec![ToolCall {
            id: "call-1".into(),
            name: "bash".into(),
            arguments: json!({"command": "rm -rf /"}),
        }])])),
        vec![Arc::new(BashTool(count.clone()))],
        Arc::new(FakeEnvironment::default()),
        guarded_policy(),
    )
    .unwrap()
    .with_approvals(Arc::new(OnceGate {
        allowed: false,
        requests: requests.clone(),
    }));
    let (tx, _rx) = mpsc::channel(64);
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
    assert!(error.to_string().contains("denied"), "{error}");
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert!(!store.0.iter().any(|record| record["type"] == "tool_intent"));
    assert_not_executed(&store, "call-1");
}
#[tokio::test]
async fn guard_ask_without_a_gate_fails_closed() {
    let count = Arc::new(AtomicUsize::new(0));
    let agent = Agent::new(
        Arc::new(ScriptedProvider::new(vec![step(vec![ToolCall {
            id: "call-1".into(),
            name: "bash".into(),
            arguments: json!({"command": "python script.py"}),
        }])])),
        vec![Arc::new(BashTool(count.clone()))],
        Arc::new(FakeEnvironment::default()),
        guarded_policy(),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(64);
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
    assert!(error.to_string().contains("approval required:"), "{error}");
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert!(
        !store
            .0
            .iter()
            .any(|record| record["type"] == "tool_approval")
    );
    assert!(!store.0.iter().any(|record| record["type"] == "tool_intent"));
    assert_not_executed(&store, "call-1");
}

fn assert_not_executed(store: &Memory, id: &str) {
    let outcome = store
        .0
        .iter()
        .find(|record| {
            record["type"] == "tool_outcome"
                && record["id"] == id
                && record["message"]["tool_call_id"] == id
                && record["message"]["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("tool call not executed"))
        })
        .expect("synthetic not-executed outcome");
    assert_eq!(outcome["message"]["role"], "tool");
    assert_eq!(outcome["message"]["is_error"], true);
    assert!(
        !store
            .0
            .iter()
            .any(|record| record["type"] == "tool_intent" && record["id"] == id)
    );
}

fn step(calls: Vec<ToolCall>) -> Step {
    Step {
        reply: Reply {
            text: "answer".into(),
            tool_calls: calls,
            ..Default::default()
        },
        ..Default::default()
    }
}
fn call() -> ToolCall {
    ToolCall {
        id: "call-1".into(),
        name: "count".into(),
        arguments: json!({}),
    }
}
const COMPLETION_REMINDER: &str = "Host reminder: the directly affected checks have passed. Stop when the requested behavior is implemented. Report optional tests, changelogs, adjacent callbacks, or speculative verification as follow-ups instead of implementing them. Do not reopen settled decisions without new evidence.";
fn bash_step(id: &str, command: &str) -> Step {
    step(vec![ToolCall {
        id: id.into(),
        name: "bash".into(),
        arguments: json!({"command": command}),
    }])
}
fn count_step(id: &str) -> Step {
    step(vec![ToolCall {
        id: id.into(),
        name: "count".into(),
        arguments: json!({}),
    }])
}
fn edit_step(id: &str) -> Step {
    step(vec![ToolCall {
        id: id.into(),
        name: "edit".into(),
        arguments: json!({"path":"file"}),
    }])
}
fn reminder_requests(provider: &ScriptedProvider) -> Vec<usize> {
    provider
        .requests()
        .iter()
        .enumerate()
        .filter(|(_, request)| {
            request
                .messages
                .iter()
                .any(|message| message.role == "user" && message.text == COMPLETION_REMINDER)
        })
        .map(|(index, _)| index)
        .collect()
}

fn verification_events(rx: &mut mpsc::Receiver<AgentEvent>) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if matches!(event, AgentEvent::VerificationEvidence { .. }) {
            events.push(event);
        }
    }
    events
}

#[tokio::test]
async fn executes_once_and_persists_intent_before_outcome() {
    let count = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(ScriptedProvider::new(vec![
        step(vec![call()]),
        step(vec![]),
    ]));
    let agent = Agent::new(
        provider.clone(),
        vec![Arc::new(CountTool(count.clone()))],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["count"]),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    let mut history = vec![];
    let mut store = Memory::default();
    let result = agent
        .run(
            Turn {
                system: "test",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result, "answer");
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let intent = store
        .0
        .iter()
        .position(|r| r["type"] == "tool_intent")
        .unwrap();
    let outcome = store
        .0
        .iter()
        .position(|r| r["type"] == "tool_outcome")
        .unwrap();
    assert!(intent < outcome);
    assert_eq!(provider.requests()[1].messages.last().unwrap().role, "tool");
    let mut terminals = 0;
    while let Ok(event) = rx.try_recv() {
        if matches!(event, AgentEvent::Finished { .. }) {
            terminals += 1;
        }
    }
    assert_eq!(terminals, 1);
}

#[tokio::test]
async fn emits_native_request_and_tool_timings() {
    let count = Arc::new(AtomicUsize::new(0));
    let agent = Agent::new(
        Arc::new(ScriptedProvider::new(vec![
            step(vec![call()]),
            step(vec![]),
        ])),
        vec![Arc::new(CountTool(count))],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["count"]),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(128);
    let mut history = vec![];
    let mut store = Memory::default();
    agent
        .run(
            Turn {
                system: "test",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let mut started = 0;
    let mut first_responses = 0;
    let mut finished = 0;
    let mut tool_timings = 0;
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::RequestStarted { purpose, .. } => {
                assert_eq!(purpose, "main");
                started += 1;
            }
            AgentEvent::RequestFirstResponse { .. } => first_responses += 1,
            AgentEvent::RequestFinished {
                first_response_ms,
                outcome,
                elapsed_ms,
                ..
            } => {
                assert_eq!(outcome, "completed");
                assert!(first_response_ms.is_some());
                assert!(elapsed_ms >= first_response_ms.unwrap_or(0));
                finished += 1;
            }
            AgentEvent::ToolTiming {
                name, duration_ms, ..
            } => {
                assert_eq!(name, "count");
                assert!(duration_ms <= 60_000);
                tool_timings += 1;
            }
            _ => {}
        }
    }
    assert_eq!(
        (started, first_responses, finished, tool_timings),
        (2, 2, 2, 1)
    );
}

#[tokio::test]
async fn repeated_call_id_cannot_repeat_a_side_effect() {
    let count = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(ScriptedProvider::new(vec![
        step(vec![call()]),
        step(vec![call()]),
    ]));
    let agent = Agent::new(
        provider,
        vec![Arc::new(CountTool(count.clone()))],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["count"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(64);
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
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn ask_policy_prevents_dispatch() {
    let count = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(ScriptedProvider::new(vec![step(vec![call()])]));
    let agent = Agent::new(
        provider,
        vec![Arc::new(CountTool(count.clone()))],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Ask, ["count"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(64);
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
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_attached_image_enters_the_user_message_and_the_journal_once() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        Step {
            reply: Reply {
                text: "seen".into(),
                ..Default::default()
            },
            ..Default::default()
        },
        Step {
            reply: Reply {
                text: "again".into(),
                ..Default::default()
            },
            ..Default::default()
        },
    ]));
    let agent = Agent::new(
        provider.clone(),
        Default::default(),
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["read"]),
    )
    .unwrap();
    let image = ImagePart::new(
        "image/png",
        &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00],
        Some("shot.png"),
    )
    .unwrap();
    agent.attach_images(vec![image.clone()]);
    let (tx, _rx) = mpsc::channel(64);
    let mut history = vec![];
    let mut store = Memory::default();
    agent
        .run(
            Turn {
                system: "fixture",
                prompt: "look",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(history[0].images.len(), 1);
    assert_eq!(history[0].images[0].digest(), image.digest());
    let saved = store
        .0
        .iter()
        .find(|record| record["type"] == "message")
        .unwrap();
    assert_eq!(saved["message"]["images"][0]["media_type"], "image/png");
    // The provider received the typed part, not a rendered placeholder.
    let request = &provider.requests()[0];
    assert_eq!(request.messages[0].images.len(), 1);
    // A second turn starts without the previous attachment.
    let (tx, _rx) = mpsc::channel(64);
    agent
        .run(
            Turn {
                system: "fixture",
                prompt: "again",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(history[2].images.len(), 0);
}

#[tokio::test]
async fn dynamic_tools_prompt_lists_act_tools_and_hides_them_in_ask() {
    let mut systems = Vec::new();
    for (mode, expected) in [(Mode::Act, true), (Mode::Ask, false)] {
        let provider = Arc::new(ScriptedProvider::new(vec![Step {
            reply: Reply {
                text: "answer".into(),
                ..Default::default()
            },
            ..Default::default()
        }]));
        let agent = Agent::new(
            provider.clone(),
            vec![Arc::new(CountTool(Arc::new(AtomicUsize::new(0))))],
            Arc::new(FakeEnvironment::default()),
            ToolPolicy::new(mode, ["count"]),
        )
        .unwrap();
        let (tx, _rx) = mpsc::channel(64);
        let mut history = vec![];
        let mut store = Memory::default();
        agent
            .run(
                Turn {
                    system: "base prompt",
                    prompt: "work",
                    history: &mut history,
                    store: &mut store,
                },
                tx,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let request = provider.requests().pop().expect("request");
        assert!(!request.system.contains("<tools>"), "{mode:?}");
        assert_eq!(request.system, "base prompt", "{mode:?}");
        assert_eq!(!request.tools.is_empty(), expected, "{mode:?}");
        systems.push(request.system);
    }
    let act = &systems[0];
    let ask = &systems[1];
    let common = act
        .bytes()
        .zip(ask.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    assert_eq!(ask, "base prompt");
    assert!(act.starts_with(ask));
    assert_eq!(common, ask.len());
    println!(
        "ACT/ASK tools: act={} bytes ask={} bytes common={common} bytes",
        act.len(),
        ask.len()
    );
}

#[tokio::test]
async fn no_hard_step_budget_matches_pi() {
    let rounds = 20usize;
    let mut steps: Vec<Step> = (0..rounds)
        .map(|index| {
            step(vec![ToolCall {
                id: format!("count-{index}"),
                name: "count".into(),
                arguments: json!({}),
            }])
        })
        .collect();
    steps.push(step(vec![]));
    let count = Arc::new(AtomicUsize::new(0));
    let agent = Agent::new(
        Arc::new(ScriptedProvider::new(steps)),
        vec![Arc::new(CountTool(count.clone()))],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["count"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(rounds * 32);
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
        .await;
    assert_eq!(count.load(Ordering::SeqCst), rounds);
    assert_eq!(result.unwrap(), "answer");
}

#[tokio::test]
async fn completion_reminder_is_ephemeral_and_sent_once_after_the_threshold() {
    let mut steps = vec![edit_step("edit-1"), bash_step("check-1", "pytest -q")];
    steps.extend((0..8).map(|index| count_step(&format!("follow-up-{index}"))));
    steps.push(step(vec![]));
    let provider = Arc::new(ScriptedProvider::new(steps));
    let count = Arc::new(AtomicUsize::new(0));
    let agent = Agent::new(
        provider.clone(),
        vec![
            Arc::new(EditTool),
            Arc::new(BashTool(Arc::new(AtomicUsize::new(0)))),
            Arc::new(CountTool(count.clone())),
        ],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["edit", "bash", "count"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(256);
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
    assert_eq!(result, "answer");
    assert_eq!(count.load(Ordering::SeqCst), 8);
    assert_eq!(provider.requests().len(), 11);
    // The successful check after the edit arms the reminder; the tenth
    // request is the first one at least eight request hops later.
    assert_eq!(reminder_requests(&provider), vec![9]);
    assert_eq!(
        provider.requests()[9].messages.last().unwrap().text,
        COMPLETION_REMINDER
    );
    assert!(
        history
            .iter()
            .all(|message| !message.text.contains("Host reminder:"))
    );
    assert!(
        !store
            .0
            .iter()
            .any(|record| record.to_string().contains("Host reminder:"))
    );
    provider.assert_finished().unwrap();
}

#[tokio::test]
async fn completion_reminder_waits_for_the_threshold() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        edit_step("edit-1"),
        bash_step("check-1", "cargo test -p spore-agent"),
        step(vec![]),
    ]));
    let agent = Agent::new(
        provider.clone(),
        vec![
            Arc::new(EditTool),
            Arc::new(BashTool(Arc::new(AtomicUsize::new(0)))),
        ],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["edit", "bash"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(64);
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
    assert_eq!(result, "answer");
    assert_eq!(provider.requests().len(), 3);
    assert!(reminder_requests(&provider).is_empty());
    assert!(provider.assert_finished().is_ok());
}

#[tokio::test]
async fn failed_check_does_not_arm_the_completion_reminder() {
    let mut steps = vec![edit_step("edit-1"), bash_step("check-1", "pytest -q")];
    steps.extend((0..9).map(|index| count_step(&format!("follow-up-{index}"))));
    steps.push(step(vec![]));
    let provider = Arc::new(ScriptedProvider::new(steps));
    let count = Arc::new(AtomicUsize::new(0));
    let agent = Agent::new(
        provider.clone(),
        vec![
            Arc::new(EditTool),
            Arc::new(FailingBashTool),
            Arc::new(CountTool(count.clone())),
        ],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["edit", "bash", "count"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(256);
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
    assert_eq!(result, "answer");
    assert_eq!(count.load(Ordering::SeqCst), 9);
    assert_eq!(provider.requests().len(), 12);
    assert!(reminder_requests(&provider).is_empty());
    let failed = history
        .iter()
        .find(|message| message.tool_call_id.as_deref() == Some("check-1"))
        .unwrap();
    assert!(failed.is_error);
    assert!(provider.assert_finished().is_ok());
}

#[tokio::test]
async fn a_check_before_any_mutation_does_not_arm_the_reminder() {
    let mut steps = vec![bash_step("baseline-1", "pytest -q"), edit_step("edit-1")];
    steps.extend((0..9).map(|index| count_step(&format!("follow-up-{index}"))));
    steps.push(step(vec![]));
    let provider = Arc::new(ScriptedProvider::new(steps));
    let count = Arc::new(AtomicUsize::new(0));
    let agent = Agent::new(
        provider.clone(),
        vec![
            Arc::new(EditTool),
            Arc::new(BashTool(Arc::new(AtomicUsize::new(0)))),
            Arc::new(CountTool(count.clone())),
        ],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["edit", "bash", "count"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(256);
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
    assert_eq!(result, "answer");
    assert_eq!(count.load(Ordering::SeqCst), 9);
    assert_eq!(provider.requests().len(), 12);
    assert!(
        reminder_requests(&provider).is_empty(),
        "a passing baseline before any edit must not arm the stop reminder"
    );
    assert!(provider.assert_finished().is_ok());
}

#[tokio::test]
async fn a_later_mutation_disarms_an_earlier_check() {
    let mut steps = vec![
        edit_step("edit-1"),
        bash_step("check-1", "pytest -q"),
        edit_step("edit-2"),
    ];
    steps.extend((0..9).map(|index| count_step(&format!("follow-up-{index}"))));
    steps.push(step(vec![]));
    let provider = Arc::new(ScriptedProvider::new(steps));
    let count = Arc::new(AtomicUsize::new(0));
    let agent = Agent::new(
        provider.clone(),
        vec![
            Arc::new(EditTool),
            Arc::new(BashTool(Arc::new(AtomicUsize::new(0)))),
            Arc::new(CountTool(count.clone())),
        ],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["edit", "bash", "count"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(256);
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
    assert_eq!(result, "answer");
    assert_eq!(count.load(Ordering::SeqCst), 9);
    assert_eq!(provider.requests().len(), 13);
    assert!(
        reminder_requests(&provider).is_empty(),
        "a check before the latest edit is stale and must not arm the reminder"
    );
    assert!(provider.assert_finished().is_ok());
}

#[tokio::test]
async fn repeated_unchanged_check_exposes_prior_evidence_and_still_runs() {
    let steps = vec![
        edit_step("edit-1"),
        bash_step("check-1", "pytest -q"),
        bash_step("check-2", "pytest -q"),
        step(vec![]),
    ];
    let provider = Arc::new(ScriptedProvider::new(steps));
    let count = Arc::new(AtomicUsize::new(0));
    let provider_tools = vec![
        Arc::new(EditTool) as Arc<dyn Tool>,
        Arc::new(BashTool(count.clone())) as Arc<dyn Tool>,
    ];
    let agent = Agent::new(
        provider.clone(),
        provider_tools,
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["edit", "bash"]),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(256);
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
    assert_eq!(result, "answer");
    assert_eq!(count.load(Ordering::SeqCst), 2);
    let events = verification_events(&mut rx);
    let evidence: Vec<_> = events
        .iter()
        .filter(|event| matches!(
            event,
            AgentEvent::VerificationEvidence { tool, .. } if tool == "bash"
        ))
        .collect();
    assert_eq!(evidence.len(), 2);
    assert!(matches!(
        evidence[0],
        AgentEvent::VerificationEvidence {
            status,
            coverage_complete: true,
            applicability,
            prior_applicable: false,
            state_sha256: Some(state),
            ..
        } if status == "passed" && applicability == "current" && state.len() == 64
    ));
    assert!(matches!(
        evidence[1],
        AgentEvent::VerificationEvidence {
            status,
            coverage_complete: true,
            applicability,
            prior_applicable: true,
            prior_status: Some(prior),
            command_sha256: command,
            state_sha256: Some(state),
            ..
        } if status == "passed"
            && applicability == "current"
            && prior == "passed"
            && command.len() == 64
            && state.len() == 64
    ));
    let (command_a, state_a) = match evidence[0] {
        AgentEvent::VerificationEvidence {
            command_sha256,
            state_sha256,
            ..
        } => (command_sha256, state_sha256),
        _ => unreachable!(),
    };
    let (command_b, state_b) = match evidence[1] {
        AgentEvent::VerificationEvidence {
            command_sha256,
            state_sha256,
            ..
        } => (command_sha256, state_sha256),
        _ => unreachable!(),
    };
    assert_eq!(command_a, command_b);
    assert_eq!(state_a, state_b);
    provider.assert_finished().ok();
}

#[tokio::test]
async fn backend_subset_and_incomplete_checks_never_arm_the_reminder() {
    for (command, tool, expected_status, expected_coverage) in [
        (
            "cargo test --backend bubblewrap",
            Arc::new(BashTool(Arc::new(AtomicUsize::new(0)))) as Arc<dyn Tool>,
            "passed",
            Some("backend:bubblewrap"),
        ),
        (
            "cargo test",
            Arc::new(TruncatedBashTool) as Arc<dyn Tool>,
            "incomplete",
            None,
        ),
    ] {
        let mut steps = vec![edit_step("edit-1"), bash_step("check-1", command)];
        steps.extend((0..9).map(|index| count_step(&format!("follow-up-{index}"))));
        steps.push(step(vec![]));
        let provider = Arc::new(ScriptedProvider::new(steps));
        let count = Arc::new(AtomicUsize::new(0));
        let agent = Agent::new(
            provider.clone(),
            vec![
                Arc::new(EditTool) as Arc<dyn Tool>,
                tool,
                Arc::new(CountTool(count.clone())) as Arc<dyn Tool>,
            ],
            Arc::new(FakeEnvironment::default()),
            ToolPolicy::new(Mode::Act, ["edit", "bash", "count"]),
        )
        .unwrap();
        let (tx, mut rx) = mpsc::channel(256);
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
        assert_eq!(result, "answer");
        assert_eq!(count.load(Ordering::SeqCst), 9);
        assert!(reminder_requests(&provider).is_empty(), "{command}");
        let events = verification_events(&mut rx);
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::VerificationEvidence {
                status,
                coverage_complete: false,
                coverage,
                ..
            } if status == expected_status
                && expected_coverage.is_none_or(|expected| coverage.iter().any(|label| label == expected))
        )), "{command}: {events:?}");
        provider.assert_finished().ok();
    }
}

#[tokio::test]
async fn a_cancelled_mutation_invalidates_prior_evidence() {
    let agent = Agent::new(
        Arc::new(ScriptedProvider::new(vec![
            bash_step("check-1", "pytest -q"),
            edit_step("edit-1"),
        ])),
        vec![
            Arc::new(BashTool(Arc::new(AtomicUsize::new(0)))) as Arc<dyn Tool>,
            Arc::new(CancellingEditTool) as Arc<dyn Tool>,
        ],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["bash", "edit"]),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(256);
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
        .await;
    assert!(result.is_err());
    let events = verification_events(&mut rx);
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::VerificationEvidence {
            tool,
            status,
            applicability,
            invalidated_by: Some(dimension),
            ..
        } if tool == "bash"
            && status == "passed"
            && applicability == "stale"
            && dimension == "source"
    )), "{events:?}");
}

#[tokio::test]
async fn denied_mutation_invalidates_and_verification_events_hide_secrets() {
    let sentinel = "SECRET-SENTINEL-DO-NOT-COPY";
    let provider = Arc::new(ScriptedProvider::new(vec![
        bash_step("check-1", "pytest -q"),
        step(vec![ToolCall {
            id: "edit-secret".into(),
            name: "edit".into(),
            arguments: json!({
                "path":"secret.txt",
                "old_text":"file",
                "new_text":sentinel
            }),
        }]),
    ]));
    let agent = Agent::new(
        provider,
        vec![
            Arc::new(BashTool(Arc::new(AtomicUsize::new(0)))) as Arc<dyn Tool>,
            Arc::new(EditTool) as Arc<dyn Tool>,
        ],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["bash", "edit"]),
    )
    .unwrap()
    .with_approvals(Arc::new(DenyEditGate));
    let (tx, mut rx) = mpsc::channel(256);
    let mut history = vec![];
    let mut store = Memory::default();
    let _ = agent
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
        .await;
    let events = verification_events(&mut rx);
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::VerificationEvidence {
            tool,
            applicability,
            invalidated_by: Some(dimension),
            ..
        } if tool == "bash" && applicability == "stale" && dimension == "source"
    )), "{events:?}");
    for event in &events {
        let serialized = serde_json::to_string(event).expect("serializable event");
        assert!(!serialized.contains(sentinel), "{serialized}");
    }
}

#[tokio::test]
async fn provider_reasoning_is_streamed_and_journaled_without_entering_history() {
    let provider = Arc::new(ScriptedProvider::new(vec![Step {
        reasoning: "private consideration".into(),
        reply: Reply {
            text: "done".into(),
            ..Default::default()
        },
        ..Default::default()
    }]));
    let agent = Agent::new(
        provider,
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, Vec::<String>::new()),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(64);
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
    let mut reasoning = String::new();
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::ReasoningDelta { text } = event {
            reasoning.push_str(&text);
        }
    }
    assert_eq!(reasoning, "private consideration");
    assert!(
        store.0.iter().any(
            |record| record["type"] == "reasoning" && record["text"] == "private consideration"
        )
    );
    assert!(
        history
            .iter()
            .all(|message| !message.text.contains("private consideration"))
    );
}

#[tokio::test]
async fn reasoning_trace_replays_reasoning_with_the_assistant_message() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        Step {
            reasoning: "private consideration".into(),
            reply: Reply {
                text: "answer".into(),
                tool_calls: vec![call()],
                ..Default::default()
            },
            ..Default::default()
        },
        Step {
            reply: Reply {
                text: "done".into(),
                ..Default::default()
            },
            ..Default::default()
        },
    ]));
    let agent = Agent::new(
        provider.clone(),
        vec![Arc::new(CountTool(Arc::new(AtomicUsize::new(0))))],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["count"]),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(64);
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
    assert!(
        store.0.iter().any(
            |record| record["type"] == "reasoning" && record["text"] == "private consideration"
        )
    );
    let assistant = store
        .0
        .iter()
        .find(|record| record["type"] == "message" && record["message"]["role"] == "assistant")
        .unwrap();
    assert_eq!(
        assistant["message"]["provider_data"]["spore_reasoning"],
        "private consideration"
    );
    let replayed = history
        .iter()
        .find(|message| message.role == "assistant")
        .unwrap();
    assert_eq!(
        replayed.provider_data.as_ref().unwrap()["spore_reasoning"],
        "private consideration"
    );
    let next = &provider.requests()[1];
    let replayed = next
        .messages
        .iter()
        .find(|message| message.role == "assistant")
        .unwrap();
    assert_eq!(
        replayed.provider_data.as_ref().unwrap()["spore_reasoning"],
        "private consideration"
    );
}

#[tokio::test]
async fn disabled_reasoning_trace_persists_neither_reasoning_nor_replay_data() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        Step {
            reasoning: "private consideration".into(),
            reply: Reply {
                text: "answer".into(),
                tool_calls: vec![call()],
                ..Default::default()
            },
            ..Default::default()
        },
        Step {
            reply: Reply {
                text: "done".into(),
                ..Default::default()
            },
            ..Default::default()
        },
    ]));
    let agent = Agent::new(
        provider.clone(),
        vec![Arc::new(CountTool(Arc::new(AtomicUsize::new(0))))],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["count"]),
    )
    .unwrap();
    agent.set_reasoning_trace(false);
    let (tx, mut rx) = mpsc::channel(64);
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
    assert!(!store.0.iter().any(|record| record["type"] == "reasoning"));
    assert!(!store.0.iter().any(|record| record["type"] == "message"
        && record["message"]["provider_data"]["spore_reasoning"] == "private consideration"));
    let assistant = history
        .iter()
        .find(|message| message.role == "assistant")
        .unwrap();
    assert!(assistant.provider_data.is_none());
    let next = &provider.requests()[1];
    let replayed = next
        .messages
        .iter()
        .find(|message| message.role == "assistant")
        .unwrap();
    assert!(replayed.provider_data.is_none());
    while let Ok(event) = rx.try_recv() {
        assert!(!matches!(event, AgentEvent::ReasoningDelta { .. }));
    }
}
