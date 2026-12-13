use crate::{
    ApprovalGate, ContextPass, ExecutionEnvironment, ExecutionError, SessionStore, Tool, ToolHook,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use spore_models::{Message, ModelError, ModelEvent, Provider, Request, ToolCall, Usage};
use spore_policy::{Mode, PermissionMode, ToolPolicy, guard::GuardDecision};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::mpsc,
    task::{JoinHandle, JoinSet},
};
use tokio_util::sync::CancellationToken;

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error(transparent)]
    Execution(#[from] ExecutionError),
    #[error(transparent)]
    Storage(#[from] std::io::Error),
    #[error("agent stopped: {0}")]
    Stopped(String),
    #[error("response continuation retries failed or made no progress; the answer is incomplete")]
    IncompleteResponse,
    /// The provider still rejected the context after one forced compaction retry.
    /// This carries no provider-controlled text.
    #[error("model context limit exceeded after one compaction retry")]
    ContextLimit,
    /// Forced compaction could not produce a request that can be retried.
    #[error("model context limit recovery failed: {reason}")]
    ContextRecovery { reason: &'static str },
    #[error("cannot persist interaction duration: {source}; prior outcome: {prior:?}")]
    Finalization {
        #[source]
        source: std::io::Error,
        prior: Option<Box<AgentError>>,
    },
}

/// A provider context-limit rejection, including one wrapped in exhausted
/// retries. Other agent failures never trigger recovery.
fn is_context_limit(error: &AgentError) -> bool {
    matches!(error, AgentError::Model(error) if error.is_context_limit())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AgentEvent {
    ApprovalRequested {
        request: Value,
    },
    /// Fixed host notice for display. Never contains provider or secret text.
    Notice {
        message: String,
    },
    Started,
    /// The route now serving the turn. Sent when a quota fallback switches
    /// mid-turn so clients name the model that is answering.
    Route {
        provider: Option<String>,
        model: String,
        role: Option<String>,
        /// Thinking level the new route runs with.
        thinking: Option<String>,
        /// Context window of the route now serving the turn.
        context_tokens: Option<u64>,
    },
    RequestActivity {
        activity: spore_models::RequestActivity,
    },
    /// Transient summary activity, not a durable transcript entry.
    ContextCompaction {
        active: bool,
        /// Current phase: preparing, waiting, applying, or a final outcome.
        #[serde(default)]
        stage: Option<String>,
    },
    /// One completed summary attempt. Usage is metadata only; no transcript
    /// text, credentials, or provider request body enters this event.
    CompactionReport {
        elapsed_ms: u64,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        /// True when a prepared summary was applied without a new request.
        reused: bool,
        /// True when the bounded standalone fallback produced this summary.
        fallback: bool,
        /// True when a prepared result was discarded instead of applied.
        discarded: bool,
    },
    /// Estimated model-facing size after a committed context replacement.
    ContextSize {
        tokens: u64,
    },
    SteeringApplied {
        id: String,
        text: String,
        prompt_id: u64,
    },
    SteeringRejected {
        id: String,
    },
    Elapsed {
        elapsed_ms: u64,
    },
    PromptSaved {
        prompt_id: u64,
        total: usize,
        archived: Option<bool>,
    },
    /// A detached side conversation was persisted as a display page.
    BtwSaved {
        prompt_id: u64,
        index: usize,
        total: usize,
    },
    ContextCommitted {
        through: u64,
        active_from: u64,
        summary: String,
        preserved_users: Option<Vec<Message>>,
    },
    Delta {
        text: String,
    },
    /// Provider-exposed reasoning/thinking text, streamed for display and
    /// optional trace storage. Never fed back to the model.
    ReasoningDelta {
        text: String,
    },
    /// Remove only the failed attempt's streamed display text before retrying.
    ResponseDiscarded {
        text_bytes: usize,
        reasoning_bytes: usize,
    },
    /// One host-loaded skill body, emitted before its turn starts.
    Skill {
        name: String,
        content: String,
    },
    RequestStarted {
        request_id: u64,
        purpose: String,
    },
    /// The request left the harness. The gap to `RequestFirstResponse` is
    /// provider queueing and generation wait, not local preparation.
    RequestSent {
        request_id: u64,
        elapsed_ms: u64,
    },
    /// Allowlisted gateway response headers and the retry count.
    RequestHeaders {
        request_id: u64,
        status: u16,
        retries: usize,
        headers: BTreeMap<String, String>,
    },
    RequestFirstResponse {
        request_id: u64,
        elapsed_ms: u64,
    },
    RequestFinished {
        request_id: u64,
        elapsed_ms: u64,
        first_response_ms: Option<u64>,
        outcome: String,
    },
    ToolStarted {
        id: String,
        name: String,
        arguments: Value,
    },
    ToolFinished {
        id: String,
        output: String,
        is_error: bool,
    },
    ToolTiming {
        id: String,
        name: String,
        duration_ms: u64,
    },
    Usage(Usage),
    Finished {
        text: String,
        status: String,
        prompt_id: Option<u64>,
        elapsed_ms: Option<u64>,
    },
}

/// A validated transition: the last fully archived prompt (or zero), the first
/// retained journal message, and literal user instructions beside the summary.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextCheckpoint {
    pub through: u64,
    pub active_from: u64,
    pub summary: String,
    /// Literal user messages before a record-level cut. None denotes a legacy
    /// checkpoint at a user-prompt boundary.
    pub preserved_users: Option<Vec<Message>>,
}

/// Check complete tool-call/result groups, rejecting orphan or duplicate IDs.
pub fn complete_context_groups(messages: &[Message]) -> bool {
    let mut pending = std::collections::HashSet::new();
    for message in messages {
        if message.role != "tool" && !pending.is_empty() {
            return false;
        }
        for call in &message.tool_calls {
            if !pending.insert(call.id.as_str()) {
                return false;
            }
        }
        if message.role == "tool" {
            if !message.tool_calls.is_empty() {
                return false;
            }
            let Some(id) = message.tool_call_id.as_deref() else {
                return false;
            };
            if !pending.remove(id) {
                return false;
            }
        } else if message.tool_call_id.is_some() {
            return false;
        }
    }
    pending.is_empty()
}

/// Compute a checkpoint without persisting anything. Record-level transitions
/// preserve removed user instructions and an exact suffix at a complete tool
/// group boundary. Legacy transitions at whole-interaction boundaries remain readable.
pub fn checkpoint_transition(
    records: &[Value],
    history: &[Message],
    next: &[Message],
) -> Result<Option<ContextCheckpoint>, AgentError> {
    if next == history {
        return Ok(None);
    }
    let Some((summary, retained)) = next.split_first() else {
        return Err(AgentError::Stopped(
            "invalid empty context transition".into(),
        ));
    };
    if summary.role != "assistant"
        || !summary.tool_calls.is_empty()
        || summary.tool_call_id.is_some()
        || summary.provider_data.is_some()
        || summary.text.is_empty()
    {
        return Err(AgentError::Stopped(
            "context transition must retain complete active interactions".into(),
        ));
    }
    // A record-level cut preserves every removed user message verbatim and an
    // exact suffix. Validate both sides before accepting a new checkpoint.
    for split in 1..history.len() {
        let users = history[..split].iter().filter(|m| m.role == "user");
        let user_count = users.clone().count();
        let suffix = &history[split..];
        if retained.len() != user_count + suffix.len()
            || !retained.iter().take(user_count).eq(users.clone())
            || retained[user_count..] != *suffix
        {
            continue;
        }
        if !complete_context_groups(&history[..split]) || !complete_context_groups(suffix) {
            return Err(AgentError::Stopped(
                "context transition splits a tool group".into(),
            ));
        }
        let positions = records
            .iter()
            .enumerate()
            .filter(|(_, record)| {
                matches!(
                    crate::journal::kind(record),
                    Some("message" | "tool_outcome" | "tool_reconciliation" | "continuation")
                )
            })
            .map(|(i, _)| i + 1)
            .collect::<Vec<_>>();
        let Some(offset) = positions.len().checked_sub(suffix.len()) else {
            return Err(AgentError::Stopped(
                "context transition lacks journal messages".into(),
            ));
        };
        let active_from = positions[offset] as u64;
        if records
            .iter()
            .rev()
            .take_while(|r| r["type"] != "context_checkpoint_reset")
            .find(|r| r["type"] == "context_checkpoint")
            .and_then(|r| r["active_from"].as_u64())
            .is_some_and(|previous| active_from <= previous)
        {
            return Err(AgentError::Stopped(
                "context transition must advance the retained boundary".into(),
            ));
        }
        let through = records[..active_from as usize - 1]
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                crate::journal::kind(r) == Some("message")
                    && crate::journal::role(r) == Some("user")
            })
            .map(|(i, _)| i as u64 + 1)
            .rev()
            .nth(usize::from(suffix[0].role != "user"))
            .unwrap_or(0);
        return Ok(Some(ContextCheckpoint {
            through,
            active_from,
            summary: summary.text.clone(),
            preserved_users: Some(users.cloned().collect()),
        }));
    }
    if retained.first().is_none_or(|m| m.role != "user") || !history.ends_with(retained) {
        return Err(AgentError::Stopped(
            "context transition must preserve user instructions and an exact complete suffix"
                .into(),
        ));
    }
    // The legacy boundary below maps retained user messages to journal prompts
    // one for one. A continuation is a user-role context line that is not a
    // prompt, so this boundary cannot describe it; refuse instead of writing a
    // checkpoint that shifts or drops context.
    if records.iter().any(crate::continuation::is_continuation) {
        return Err(AgentError::Stopped(
            "context transition must retain a complete message suffix".into(),
        ));
    }
    let prompts = records
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            crate::journal::kind(r) == Some("message") && crate::journal::role(r) == Some("user")
        })
        .map(|(i, _)| (i + 1) as u64)
        .collect::<Vec<_>>();
    let keep = retained.iter().filter(|m| m.role == "user").count();
    let Some(first) = prompts.len().checked_sub(keep).filter(|n| *n > 0) else {
        return Err(AgentError::Stopped(
            "context transition has no completed interaction to archive".into(),
        ));
    };
    Ok(Some(ContextCheckpoint {
        through: prompts[first - 1],
        active_from: prompts[first],
        summary: summary.text.clone(),
        preserved_users: None,
    }))
}

pub struct Turn<'a> {
    pub system: &'a str,
    pub prompt: &'a str,
    pub history: &'a mut Vec<Message>,
    pub store: &'a mut dyn SessionStore,
}

pub struct Agent {
    provider: Arc<dyn Provider>,
    tools: Arc<RwLock<BTreeMap<String, Arc<dyn Tool>>>>,
    environment: Arc<dyn ExecutionEnvironment>,
    policy: Arc<RwLock<ToolPolicy>>,
    context: Option<Arc<dyn ContextPass>>,
    approvals: Option<Arc<dyn ApprovalGate>>,
    hooks: Arc<RwLock<Vec<Arc<dyn ToolHook>>>>,
    steering: Arc<crate::steering::Steering>,
    /// Images for the next user message. They are consumed by the next turn.
    images: std::sync::Mutex<Vec<spore_models::ImagePart>>,
    /// Monotonic provider-request identity for latency events.
    next_request: AtomicU64,
    retries: usize,
    /// Stream and journal provider-exposed reasoning. Default on; hosts may
    /// disable it for privacy.
    reasoning_trace: std::sync::atomic::AtomicBool,
}

/// A truncated text-only answer is continued at most this many times per user
/// turn. This is a fixed bound, not a user-facing setting.
const MAX_CONTINUATIONS: usize = 2;
const CONTINUATION_PROMPT: &str = "Continue exactly where the previous response stopped. Do not repeat text already produced. Output only the continuation.";
const RECOVERY_CONTINUATION_PROMPT: &str = "Continue the interrupted work";
const CONTEXT_COMPACTING_NOTICE: &str =
    "Model context limit reached; compacting older conversation.";
const CONTEXT_CONTINUED_NOTICE: &str = "Context compacted; continuing the interrupted work.";
const CONTEXT_SETTLE_FAILED_NOTICE: &str =
    "Context compaction failed; the interaction finished with the current context.";
// Separate budget for side completions. Main replies use the model's output limit.
const MAX_REPLY_BYTES: usize = 1_048_576;

/// One ephemeral nudge after the directly affected checks pass. It is appended
/// only to the provider view, never to durable history or the journal.
const COMPLETION_REMINDER_AFTER: usize = 8;
const COMPLETION_REMINDER: &str = "Host reminder: the directly affected checks have passed. Stop when the requested behavior is implemented. Report optional tests, changelogs, adjacent callbacks, or speculative verification as follow-ups instead of implementing them. Do not reopen settled decisions without new evidence.";
const CHECK_COMMAND_MARKERS: [&str; 9] = [
    "pytest",
    "cargo test",
    "go test",
    "npm test",
    "pnpm test",
    "yarn test",
    "bun test",
    "make test",
    "ansible-test",
];

fn command_contains(command: &str, phrase: &str) -> bool {
    command.match_indices(phrase).any(|(index, _)| {
        let before = command[..index].chars().next_back();
        let after = command[index + phrase.len()..].chars().next();
        let word = |character: Option<char>| {
            character.is_some_and(|character| character.is_ascii_alphanumeric() || character == '_')
        };
        !word(before) && !word(after)
    })
}

/// A successful check is a recognized test command run through `bash`. The
/// result is inspected separately; this only classifies the call.
fn is_test_check(call: &ToolCall) -> bool {
    call.name == "bash"
        && call
            .arguments
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(|command| {
                CHECK_COMMAND_MARKERS
                    .iter()
                    .any(|marker| command_contains(command, marker))
            })
}

/// ASK advertises read-only tools only; ACT advertises every exposed tool.
fn is_advertised(name: &str, tool: &dyn Tool, policy: &ToolPolicy) -> bool {
    policy.enabled(name) && tool.exposed() && (policy.mode() == Mode::Act || tool.read_only())
}

/// A model that was given no tool schemas can still emit its tool-call envelope
/// as prose. DeepSeek models use these markers (with either bar glyph), and such
/// a reply is a call the side completion cannot run, not an answer.
fn leaked_tool_call(text: &str) -> bool {
    ["<|DSML|", "<\u{FF5C}DSML\u{FF5C}"]
        .iter()
        .any(|marker| text.contains(marker))
}

/// Build a compact `<tools>` section from the schemas actually advertised for
/// this turn. Prefix-only, read-only, and hidden tools never appear in ASK.
fn tool_prompt(tools: &BTreeMap<String, Arc<dyn Tool>>, policy: &ToolPolicy) -> String {
    let mut lines = Vec::new();
    for (name, tool) in tools {
        if !is_advertised(name, tool.as_ref(), policy) {
            continue;
        }
        let fallback = tool.definition().description;
        let snippet = tool.prompt_snippet().map(str::to_owned).unwrap_or_else(|| {
            fallback
                .split_once(". ")
                .map_or(fallback.as_str(), |(sentence, _)| sentence)
                .to_owned()
        });
        let snippet = snippet
            .replace(['\n', '\r'], " ")
            .trim()
            .chars()
            .take(240)
            .collect::<String>();
        if !snippet.is_empty() {
            lines.push(format!("- {name}: {snippet}"));
        }
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("<tools>\n{}\n</tools>", lines.join("\n"))
    }
}

/// A validated call prepared for execution. Every call in a concurrent group
/// is preflighted before any of them starts.
struct PreparedCall {
    call: ToolCall,
    tool: Arc<dyn Tool>,
}

/// Result of policy and approval checks before a tool starts.
enum Preflight {
    Ready(Arc<dyn Tool>),
    /// The deterministic guard refused this call. Report it to the model as an
    /// unavailable tool result so the turn can continue without execution.
    Denied(String),
}

/// How one attempted group ended. A denial stops later groups because the
/// remaining calls have not been checked or run.
enum GroupOutcome {
    Completed,
    Denied { call_id: String, reason: String },
}

/// Only an explicit opt-in on a read-only tool may run concurrently with
/// adjacent calls from the same assistant turn. Mutations and tools without
/// the opt-in are ordering barriers.
fn can_run_concurrently(tools: &BTreeMap<String, Arc<dyn Tool>>, call: &ToolCall) -> bool {
    tools
        .get(&call.name)
        .is_some_and(|tool| tool.read_only() && tool.parallel_safe())
}

/// A tool call started speculatively while the assistant response was still
/// streaming. It is adopted only if the final call has the same identity and
/// arguments; otherwise it is aborted. Early starts never journal an intent or
/// emit start/finish events before adoption.
struct EarlyRun {
    call: ToolCall,
    handle: JoinHandle<(Result<String, ExecutionError>, u64)>,
}

struct EarlyStarts {
    runs: HashMap<String, EarlyRun>,
    /// microPi's prefix rule: once a call cannot start early, later calls in
    /// the same assistant message must not start early either.
    prefix_open: bool,
}

impl EarlyStarts {
    fn new() -> Self {
        Self {
            runs: HashMap::new(),
            prefix_open: true,
        }
    }

    fn take(&mut self, call: &ToolCall) -> Option<EarlyRun> {
        let run = self.runs.remove(&call.id)?;
        if run.call.name == call.name && run.call.arguments == call.arguments {
            Some(run)
        } else {
            run.handle.abort();
            None
        }
    }
}

type EarlyOutcome = (Result<String, ExecutionError>, u64);

impl EarlyRun {
    /// Await an adopted run unless cancellation wins first. A finished run keeps
    /// its real result. A pending run is aborted and never invents an outcome.
    async fn join(mut self, cancel: &CancellationToken) -> Option<EarlyOutcome> {
        tokio::select! {
            biased;
            joined = &mut self.handle => Some(joined.unwrap_or_else(|_| {
                (Err(ExecutionError::Failed("early tool task failed".into())), 0)
            })),
            _ = cancel.cancelled() => {
                self.handle.abort();
                let _ = (&mut self.handle).await;
                None
            }
        }
    }
}

impl Drop for EarlyStarts {
    fn drop(&mut self) {
        for (_, run) in self.runs.drain() {
            run.handle.abort();
        }
    }
}

#[derive(Default)]
struct PartialReply {
    text: String,
    reasoning: String,
    thinking: bool,
    /// Last response status and allowlisted headers, for failure diagnostics.
    status: Option<u16>,
    headers: BTreeMap<String, String>,
}

/// Secret-free description of an agent failure for the session journal.
fn error_diagnostic(error: &AgentError) -> Value {
    match error {
        AgentError::Model(error) => error.diagnostic(),
        AgentError::Stopped(message) => json!({"kind":"stopped","message":message}),
        AgentError::Execution(error) => json!({"kind":"execution","message":error.to_string()}),
        AgentError::Storage(error) => {
            json!({"kind":"storage","io_kind":format!("{:?}", error.kind())})
        }
        AgentError::IncompleteResponse => json!({"kind":"incomplete_response"}),
        AgentError::ContextLimit => json!({"kind":"context_limit"}),
        AgentError::ContextRecovery { reason } => {
            json!({"kind":"context_recovery","reason":reason})
        }
        AgentError::Finalization { prior, .. } => json!({
            "kind":"finalization",
            "prior":prior.as_deref().map(error_diagnostic),
        }),
    }
}

fn persist_partial(
    store: &mut dyn SessionStore,
    partial: &PartialReply,
    purpose: &str,
) -> Result<(), AgentError> {
    if !partial.reasoning.is_empty() {
        store.append(json!({
            "type":"reasoning",
            "purpose":purpose,
            "text":partial.reasoning,
        }))?;
    }
    if !partial.text.is_empty() {
        store.append(json!({
            "type":"message",
            "message":Message::assistant_text(partial.text.clone()),
        }))?;
    }
    Ok(())
}

async fn emit(events: &mpsc::Sender<AgentEvent>, event: AgentEvent) -> Result<(), AgentError> {
    tokio::time::timeout(Duration::from_secs(5), events.send(event))
        .await
        .map_err(|_| AgentError::Stopped("event consumer stalled".into()))?
        .map_err(|_| AgentError::Stopped("event consumer disconnected".into()))
}

impl Agent {
    pub fn new(
        provider: Arc<dyn Provider>,
        tools: Vec<Arc<dyn Tool>>,
        environment: Arc<dyn ExecutionEnvironment>,
        policy: ToolPolicy,
    ) -> Result<Self, AgentError> {
        let mut registry = BTreeMap::new();
        for tool in tools {
            let name = tool.definition().name;
            if name.is_empty() || registry.insert(name.clone(), tool).is_some() {
                return Err(AgentError::Stopped(format!(
                    "invalid or duplicate tool {name:?}"
                )));
            }
        }
        Ok(Self {
            provider,
            tools: Arc::new(RwLock::new(registry)),
            environment,
            policy: Arc::new(RwLock::new(policy)),
            context: None,
            approvals: None,
            hooks: Arc::new(RwLock::new(Vec::new())),
            steering: Arc::new(crate::steering::Steering::default()),
            images: std::sync::Mutex::new(Vec::new()),
            next_request: AtomicU64::new(0),
            retries: 2,
            reasoning_trace: std::sync::atomic::AtomicBool::new(true),
        })
    }
    /// Independent command runner sharing live policy, tools, hooks, and sandbox.
    /// No conversation, images, steering, or provider-request identity is shared.
    pub fn exec_handle(&self) -> Self {
        Self {
            provider: self.provider.clone(),
            tools: self.tools.clone(),
            environment: self.environment.clone(),
            policy: self.policy.clone(),
            approvals: self.approvals.clone(),
            hooks: self.hooks.clone(),
            context: None,
            steering: Arc::new(crate::steering::Steering::default()),
            images: std::sync::Mutex::new(Vec::new()),
            next_request: AtomicU64::new(0),
            retries: self.retries,
            reasoning_trace: std::sync::atomic::AtomicBool::new(false),
        }
    }
    pub fn with_retries(mut self, retries: usize) -> Result<Self, AgentError> {
        if retries > 2 {
            return Err(AgentError::Stopped(
                "provider retries must be between 0 and 2".into(),
            ));
        }
        self.retries = retries;
        Ok(self)
    }
    /// Attach images to the next user message. The request validator enforces the bounds.
    pub fn attach_images(&self, images: Vec<spore_models::ImagePart>) {
        *self.images.lock().expect("image lock") = images;
    }
    pub fn with_approvals(mut self, approvals: Arc<dyn ApprovalGate>) -> Self {
        self.approvals = Some(approvals);
        self
    }
    /// Update the host approval gate when the user changes approval policy.
    pub fn set_approvals(&mut self, approvals: Option<Arc<dyn ApprovalGate>>) {
        self.approvals = approvals;
    }
    pub fn steering(&self) -> Arc<crate::steering::Steering> {
        self.steering.clone()
    }
    pub fn with_context(mut self, context: Arc<dyn ContextPass>) -> Self {
        self.context = Some(context);
        self
    }
    /// Provider metadata for the active route.
    pub fn model(&self) -> spore_models::ModelInfo {
        self.provider.model()
    }
    /// Replace the live tool policy. The next turn picks it up without rebuilding.
    pub fn set_policy(&self, policy: ToolPolicy) {
        *self.policy.write().expect("policy") = policy;
    }
    /// Shared policy cell. A host can restrict a running turn through it.
    pub fn policy_handle(&self) -> Arc<RwLock<ToolPolicy>> {
        self.policy.clone()
    }
    /// Host-side inventory of registered implementations, independent of policy grants.
    pub fn registered_tools(&self) -> Vec<String> {
        let mut names: Vec<_> = self.tools.read().expect("tools").keys().cloned().collect();
        names.sort();
        names
    }
    /// Add or remove one tool between turns. Delegation uses this to toggle its
    /// tool without rebuilding the provider, policy, or context pass.
    pub fn set_tool(&self, name: &str, tool: Option<Arc<dyn Tool>>) {
        let mut tools = self.tools.write().expect("tools");
        match tool {
            Some(tool) => {
                tools.insert(name.to_owned(), tool);
            }
            None => {
                tools.remove(name);
            }
        }
    }
    /// Enable or disable provider-reasoning display and journal records. The
    /// setting does not change whether reasoning is requested from the model.
    pub fn set_reasoning_trace(&self, enabled: bool) {
        self.reasoning_trace.store(enabled, Ordering::Relaxed);
    }
    pub fn reset_tool_session(&self) {
        for tool in self.tools.read().expect("tools").values() {
            tool.reset_session();
        }
    }
    /// Replace the host tool hooks. Registration order is preserved.
    pub fn set_hooks(&self, hooks: Vec<Arc<dyn ToolHook>>) {
        *self.hooks.write().expect("hooks") = hooks;
    }
    /// Replace the provider and its context pass between turns.
    pub fn set_provider(&mut self, provider: Arc<dyn Provider>, context: Arc<dyn ContextPass>) {
        self.provider = provider;
        self.context = Some(context);
    }
    /// Prepare an explicitly parallel-safe read-only call after the response
    /// ends without truncation. Adoption repeats the normal policy checks and
    /// requires byte-identical arguments.
    fn start_early_tool(
        &self,
        call: &ToolCall,
        early: &mut EarlyStarts,
        cancel: &CancellationToken,
    ) {
        if !early.prefix_open
            || call.id.is_empty()
            || !call.arguments.is_object()
            || early.runs.contains_key(&call.id)
        {
            early.prefix_open = false;
            return;
        }
        let tool = {
            let Ok(tools) = self.tools.read() else {
                early.prefix_open = false;
                return;
            };
            let Some(tool) = tools.get(&call.name).cloned() else {
                early.prefix_open = false;
                return;
            };
            if !tool.read_only() || !tool.parallel_safe() || !tool.early_start() {
                early.prefix_open = false;
                return;
            }
            let Ok(policy) = self.policy.read() else {
                early.prefix_open = false;
                return;
            };
            let eligible = is_advertised(&call.name, tool.as_ref(), &policy)
                && policy
                    .authorize_call(&call.name, true, &call.arguments, cancel)
                    .is_ok()
                && matches!(
                    policy.guard_decision(&call.name, &call.arguments),
                    None | Some(GuardDecision::Allow)
                );
            if !eligible {
                early.prefix_open = false;
                return;
            }
            tool
        };
        let token = cancel.child_token();
        let environment = self.environment.clone();
        let arguments = call.arguments.clone();
        let handle = tokio::spawn(async move {
            let started = Instant::now();
            let outcome = tool.execute(arguments, environment.as_ref(), token).await;
            let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            (outcome, duration_ms)
        });
        early.runs.insert(
            call.id.clone(),
            EarlyRun {
                call: call.clone(),
                handle,
            },
        );
    }
    #[allow(clippy::too_many_arguments)]
    async fn handle_model_event(
        &self,
        event: ModelEvent,
        events: &mpsc::Sender<AgentEvent>,
        request_id: u64,
        started: Instant,
        first_response_ms: &mut Option<u64>,
        early: &mut EarlyStarts,
        cancel: &CancellationToken,
        partial: &mut PartialReply,
    ) -> Result<(), AgentError> {
        match event {
            ModelEvent::Route {
                provider,
                model,
                role,
                thinking,
                context_tokens,
            } => {
                emit(
                    events,
                    AgentEvent::Route {
                        provider,
                        model,
                        role,
                        thinking: thinking.map(|level| level.as_str().to_string()),
                        context_tokens: Some(context_tokens as u64),
                    },
                )
                .await?;
            }
            ModelEvent::Activity(activity) => {
                emit(events, AgentEvent::RequestActivity { activity }).await?;
            }
            ModelEvent::RequestSent => {
                emit(
                    events,
                    AgentEvent::RequestActivity {
                        activity: spore_models::RequestActivity::WaitingForModel,
                    },
                )
                .await?;
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                emit(
                    events,
                    AgentEvent::RequestSent {
                        request_id,
                        elapsed_ms,
                    },
                )
                .await?;
            }
            ModelEvent::ResponseHeaders {
                status,
                retries,
                headers,
            } => {
                partial.status = Some(status);
                partial.headers = headers.clone();
                emit(
                    events,
                    AgentEvent::RequestHeaders {
                        request_id,
                        status,
                        retries,
                        headers,
                    },
                )
                .await?;
            }
            ModelEvent::FirstResponse => {
                if first_response_ms.is_none() {
                    let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    *first_response_ms = Some(elapsed);
                    emit(
                        events,
                        AgentEvent::RequestFirstResponse {
                            request_id,
                            elapsed_ms: elapsed,
                        },
                    )
                    .await?;
                }
            }
            ModelEvent::TextDelta(text) => {
                partial.thinking = false;
                partial.text.push_str(&text);
                emit(events, AgentEvent::Delta { text }).await?;
            }
            ModelEvent::ReasoningDelta(text) => {
                if !partial.thinking && !text.is_empty() {
                    partial.thinking = true;
                    emit(
                        events,
                        AgentEvent::RequestActivity {
                            activity: spore_models::RequestActivity::Thinking,
                        },
                    )
                    .await?;
                }
                if self.reasoning_trace.load(Ordering::Relaxed) {
                    partial.reasoning.push_str(&text);
                    emit(events, AgentEvent::ReasoningDelta { text }).await?;
                }
            }
            // Even parseable arguments can be incomplete when the response
            // reaches its token limit. Wait for the final stop reason before
            // starting any tool, including read-only tools.
            ModelEvent::ToolCallReady(_) => {
                let _ = (early, cancel);
            }
        }
        Ok(())
    }
    async fn stream_reply(
        &self,
        mut request: Request,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        purpose: &str,
        store: &mut dyn SessionStore,
    ) -> Result<(spore_models::Reply, EarlyStarts), AgentError> {
        let request_id = self
            .next_request
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        let started = Instant::now();
        let mut early = EarlyStarts::new();
        let mut partial = PartialReply::default();
        emit(
            events,
            AgentEvent::RequestStarted {
                request_id,
                purpose: purpose.into(),
            },
        )
        .await?;
        let mut first_response_ms = None;
        let mut attempt = 0;
        // Only idle recovery keeps partial text. Other retries still discard the
        // failed attempt, without discarding text already used for continuation.
        let mut kept_text = String::new();
        let mut kept_reasoning = String::new();
        let result = loop {
            let mut result = self
                .stream_reply_inner(
                    request.clone(),
                    events,
                    cancel,
                    request_id,
                    started,
                    &mut first_response_ms,
                    &mut early,
                    store,
                    purpose,
                    &mut partial,
                )
                .await;
            let delay = match &result {
                Err(AgentError::Model(error)) if error.can_retry() => {
                    Some(error.retry_delay(attempt))
                }
                _ => None,
            };
            if let Err(error) = &result
                && !cancel.is_cancelled()
            {
                // Best effort: a journal failure must not mask the provider error.
                let _ = store.append(json!({
                    "type":"provider_failure",
                    "request_id":request_id,
                    "purpose":purpose,
                    "attempt":attempt + 1,
                    "will_retry":delay.is_some() && attempt < self.retries,
                    "elapsed_ms":u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "http_status":partial.status,
                    "headers":partial.headers,
                    "error":error_diagnostic(error),
                }));
            }
            if let Ok(reply) = &mut result {
                reply.text.insert_str(0, &kept_text);
                reply.reasoning.insert_str(0, &kept_reasoning);
                // Responses routes replay native items instead of message.text.
                // Keep the interrupted text there too, without dropping the final
                // response's reasoning items or complete tool calls.
                if !kept_text.is_empty()
                    && let Some(data) = reply.provider_data.as_mut()
                {
                    let items = match data {
                        Value::Array(items) => Some(items),
                        Value::Object(object) => {
                            object.get_mut("items").and_then(Value::as_array_mut)
                        }
                        _ => None,
                    };
                    if let Some(items) = items {
                        items.insert(
                            0,
                            json!({
                                "role":"assistant",
                                "content":[{"type":"output_text","text":kept_text}],
                            }),
                        );
                    }
                }
            }
            if delay.is_none() || cancel.is_cancelled() {
                break result;
            }
            if attempt == self.retries {
                persist_partial(store, &partial, purpose)?;
                break result.map_err(|error| match error {
                    AgentError::Model(last) => AgentError::Model(ModelError::RetryExhausted {
                        attempts: attempt + 1,
                        source: Box::new(last),
                    }),
                    other => other,
                });
            }
            if matches!(
                &result,
                Err(AgentError::Model(ModelError::StreamIdleTimeout))
            ) {
                // Never adopt incomplete tool calls. Completed tool outcomes are
                // already in the request; only confirmed text is added here.
                let text = &partial.text[kept_text.len()..];
                if !text.is_empty() {
                    request
                        .messages
                        .push(Message::assistant_text(text.to_owned()));
                }
                request.messages.push(Message::user(
                    "The previous response was interrupted. Continue the interaction from where it stopped. Do not repeat completed actions.",
                ));
                if let Err(error) = request.check_budget(&self.provider.model()) {
                    persist_partial(store, &partial, purpose)?;
                    break Err(error.into());
                }
                kept_text = partial.text.clone();
                kept_reasoning = partial.reasoning.clone();
                emit(
                    events,
                    AgentEvent::Notice {
                        message: format!(
                            "No response data for 2 minutes; continuing interaction (recovery {}/{})",
                            attempt + 1, self.retries,
                        ),
                    },
                )
                .await?;
            } else {
                emit(
                    events,
                    AgentEvent::ResponseDiscarded {
                        text_bytes: partial.text.len() - kept_text.len(),
                        reasoning_bytes: partial.reasoning.len() - kept_reasoning.len(),
                    },
                )
                .await?;
                partial = PartialReply {
                    text: kept_text.clone(),
                    reasoning: kept_reasoning.clone(),
                    ..Default::default()
                };
            }
            early = EarlyStarts::new();
            partial.thinking = false;
            partial.status = None;
            partial.headers.clear();
            emit(
                events,
                AgentEvent::RequestActivity {
                    activity: spore_models::RequestActivity::Retrying,
                },
            )
            .await?;
            let reason = match &result {
                Err(AgentError::Model(ModelError::CredentialStoreBusy)) => {
                    "credential store is busy"
                }
                Err(AgentError::Model(ModelError::EmptyReply)) => {
                    "provider returned an empty final reply"
                }
                Err(AgentError::Model(ModelError::StreamIdleTimeout)) => "provider stream is idle",
                _ => "temporary provider failure",
            };
            emit(
                events,
                AgentEvent::Notice {
                    message: format!(
                        "Retrying request ({}/{}): {reason}",
                        attempt + 1,
                        self.retries
                    ),
                },
            )
            .await?;
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    if !kept_text.is_empty() || !kept_reasoning.is_empty() {
                        persist_partial(store, &partial, purpose)?;
                    }
                    break Err(ModelError::Cancelled.into());
                }
                _ = tokio::time::sleep(delay.expect("retryable error")) => {}
            }
            attempt += 1;
            emit(
                events,
                AgentEvent::RequestActivity {
                    activity: spore_models::RequestActivity::WaitingForModel,
                },
            )
            .await?;
        };
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let outcome = match &result {
            Ok(_) => "completed",
            Err(_) if cancel.is_cancelled() => "cancelled",
            Err(_) => "failed",
        };
        let _ = emit(
            events,
            AgentEvent::RequestFinished {
                request_id,
                elapsed_ms,
                first_response_ms,
                outcome: outcome.into(),
            },
        )
        .await;
        result.map(|reply| (reply, early))
    }
    #[allow(clippy::too_many_arguments)]
    async fn stream_reply_inner(
        &self,
        mut request: Request,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        request_id: u64,
        started: Instant,
        first_response_ms: &mut Option<u64>,
        early: &mut EarlyStarts,
        store: &mut dyn SessionStore,
        purpose: &str,
        partial: &mut PartialReply,
    ) -> Result<spore_models::Reply, AgentError> {
        let (tx, mut rx) = mpsc::channel(32);
        // Final safety net for compaction, side completions, and any harness
        // path that did not already omit unsupported history images.
        if !self.provider.supports_images() {
            request.strip_images();
        }
        let pending = self.provider.stream(request, tx, cancel.clone());
        tokio::pin!(pending);
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    persist_partial(store, partial, purpose)?;
                    return Err(AgentError::Stopped("cancelled".into()));
                }
                result = &mut pending => {
                    while let Ok(event) = rx.try_recv() {
                        self.handle_model_event(
                            event,
                            events,
                            request_id,
                            started,
                            first_response_ms,
                            early,
                            cancel,
                            partial,
                        )
                        .await?;
                    }
                    if matches!(&result, Err(ModelError::Cancelled)) {
                        persist_partial(store, partial, purpose)?;
                    }
                    let reply = result?;
                    if reply.tool_calls.is_empty() && reply.text.trim().is_empty()
                    {
                        // An empty success is not evidence of task completion.
                        // Keep billed usage, but retry before admitting an empty
                        // assistant message or reporting a successful turn.
                        store.append(json!({"type":"usage","usage":reply.usage}))?;
                        store.append(json!({
                            "type":"empty_reply",
                            "request_id":request_id,
                            "purpose":purpose,
                            "stop_reason":reply.stop_reason,
                            "truncated":reply.truncated,
                            "output_tokens":reply.usage.output_tokens,
                            "reasoning_bytes":reply.reasoning.len(),
                            "has_provider_data":reply.provider_data.is_some(),
                            "http_status":partial.status,
                            "headers":partial.headers,
                        }))?;
                        emit(events, AgentEvent::Usage(reply.usage.clone())).await?;
                        if let Some(context) = &self.context { context.observe(&reply.usage); }
                        return Err(ModelError::EmptyReply.into());
                    }
                    return Ok(reply);
                }
                Some(event) = rx.recv() => {
                    self.handle_model_event(
                        event,
                        events,
                        request_id,
                        started,
                        first_response_ms,
                        early,
                        cancel,
                        partial,
                    )
                    .await?;
                }
            }
        }
    }
    /// Merge the final reply of a completion into the accumulated reply.
    fn merge_final_reply(
        accumulated: &mut spore_models::Reply,
        reply: spore_models::Reply,
        first_segment: bool,
    ) {
        accumulated.text.push_str(&reply.text);
        if first_segment {
            accumulated.provider_data = reply.provider_data;
            accumulated.reasoning = reply.reasoning;
        }
        if !reply.tool_calls.is_empty() {
            accumulated.tool_calls = reply.tool_calls;
            accumulated.truncated = reply.truncated;
        }
    }
    /// Keep one truncated segment. Returns true when the loop must stop.
    fn keep_segment(
        accumulated: &mut spore_models::Reply,
        segments: &mut Vec<String>,
        segment: String,
        continuations: &mut usize,
        cancel: &CancellationToken,
    ) -> Result<bool, AgentError> {
        if segment_stalls(&segment, segments) {
            // Empty or repeated output ends the loop.
            return Ok(true);
        }
        accumulated.text.push_str(&segment);
        segments.push(segment);
        if *continuations >= MAX_CONTINUATIONS {
            return Ok(true);
        }
        if cancel.is_cancelled() {
            return Err(AgentError::Stopped("cancelled".into()));
        }
        *continuations += 1;
        Ok(false)
    }
    /// Consume one model completion. A text-only length stop is retried with an
    /// ephemeral continuation instruction, bounded by [`MAX_CONTINUATIONS`].
    /// Intermediate prompts are never persisted in the visible history.
    async fn complete(
        &self,
        request: Request,
        store: &mut dyn SessionStore,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        continuations: &mut usize,
        purpose: &str,
    ) -> Result<(spore_models::Reply, bool, EarlyStarts), AgentError> {
        let info = self.provider.model();
        let mut accumulated = spore_models::Reply::default();
        let mut early = EarlyStarts::new();
        let mut segments: Vec<String> = Vec::new();
        let mut exhausted = false;
        loop {
            if cancel.is_cancelled() {
                return Err(AgentError::Stopped("cancelled".into()));
            }
            let Some(attempt) = continuation_attempt(&request, &accumulated, &segments, &info)
            else {
                // The partial answer is kept and marked truncated rather than
                // failing a turn that already produced useful text.
                exhausted = true;
                break;
            };
            let purpose = if segments.is_empty() {
                purpose
            } else {
                "continuation"
            };
            let (reply, mut reply_early) = self
                .stream_reply(attempt, events, cancel, purpose, store)
                .await?;
            if !reply.truncated {
                for call in &reply.tool_calls {
                    self.start_early_tool(call, &mut reply_early, cancel);
                }
            }
            self.record_reply(&reply, &mut accumulated, purpose, store, events)
                .await?;
            let has_tools = !reply.tool_calls.is_empty();
            if has_tools || !reply.truncated {
                // A turn with tool calls is never continued automatically.
                let first_segment = segments.is_empty();
                Self::merge_final_reply(&mut accumulated, reply, first_segment);
                if has_tools {
                    early = reply_early;
                }
                break;
            }
            let segment = reply.text;
            exhausted = Self::keep_segment(
                &mut accumulated,
                &mut segments,
                segment,
                continuations,
                cancel,
            )?;
            if exhausted {
                break;
            }
        }
        accumulated.truncated = exhausted || accumulated.truncated;
        Ok((accumulated, exhausted, early))
    }
    /// Record one streamed reply's reasoning and usage.
    async fn record_reply(
        &self,
        reply: &spore_models::Reply,
        accumulated: &mut spore_models::Reply,
        purpose: &str,
        store: &mut dyn SessionStore,
        events: &mpsc::Sender<AgentEvent>,
    ) -> Result<(), AgentError> {
        if self.reasoning_trace.load(Ordering::Relaxed) && !reply.reasoning.is_empty() {
            store.append(json!({
                "type":"reasoning",
                "purpose":purpose,
                "text":reply.reasoning,
            }))?;
        }
        add_usage(&mut accumulated.usage, &reply.usage);
        accumulated.stop_reason = reply.stop_reason.clone();
        store.append(json!({"type":"usage","usage":reply.usage}))?;
        emit(events, AgentEvent::Usage(reply.usage.clone())).await?;
        if let Some(context) = &self.context {
            context.observe(&reply.usage);
        }
        Ok(())
    }
    /// Persist a context transition and expose it once. Threshold compaction and
    /// forced recovery both use this path, so a checkpoint cannot be skipped or
    /// written twice by one transition.
    async fn commit_context(
        &self,
        request: &Request,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<(), AgentError> {
        if request.messages == *turn.history {
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Err(AgentError::Stopped("cancelled".into()));
        }
        let Some(checkpoint) =
            checkpoint_transition(turn.store.records(), turn.history, &request.messages)?
        else {
            return Ok(());
        };
        let context_tokens = request.estimated_tokens() as u64;
        turn.store.append(json!({
            "type":"context_checkpoint",
            "through":checkpoint.through,
            "active_from":checkpoint.active_from,
            "summary":checkpoint.summary,
            "preserved_users":checkpoint.preserved_users,
            "context_tokens":context_tokens,
        }))?;
        *turn.history = request.messages.clone();
        emit(
            events,
            AgentEvent::ContextCommitted {
                through: checkpoint.through,
                active_from: checkpoint.active_from,
                summary: checkpoint.summary,
                preserved_users: checkpoint.preserved_users,
            },
        )
        .await?;
        emit(
            events,
            AgentEvent::ContextSize {
                tokens: context_tokens,
            },
        )
        .await
    }
    /// Force one compaction after a context-limit rejection, persist the
    /// checkpoint, and return the retry view. Any failure is terminal: there is
    /// no second recovery attempt.
    async fn recover_context(
        &self,
        prepared: Request,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<Request, AgentError> {
        if cancel.is_cancelled() {
            return Err(AgentError::Stopped("cancelled".into()));
        }
        let Some(context) = &self.context else {
            return Err(AgentError::ContextLimit);
        };
        let (recovered, usage) = context
            .recover_with_events(prepared, cancel.clone(), events.clone())
            .await;
        for usage in usage {
            turn.store
                .append(json!({"type":"usage","source":"compaction","usage":usage}))?;
            emit(events, AgentEvent::Usage(usage)).await?;
        }
        if cancel.is_cancelled() {
            return Err(AgentError::Stopped("cancelled".into()));
        }
        let Some(recovered) = recovered.map_err(|error| match error {
            ModelError::Cancelled => AgentError::Stopped("cancelled".into()),
            error if error.is_context_limit() => AgentError::ContextRecovery {
                reason: "summary input still exceeds the model context limit after bounded recovery",
            },
            _ => AgentError::ContextRecovery {
                reason: "forced summary could not be produced",
            },
        })?
        else {
            return Err(AgentError::ContextRecovery {
                reason: "no older interaction remains to compact",
            });
        };
        self.commit_context(&recovered, turn, events, cancel)
            .await?;
        let request = context.model_view(recovered)?;
        let info = self.provider.model();
        request
            .check_budget(&info)
            .map_err(|_| AgentError::ContextRecovery {
                reason: "compacted request failed validation",
            })?;
        Ok(request)
    }
    /// One model request for this turn: the trusted system prompt with the
    /// section for the advertised tools, the complete durable history, and the
    /// model's output reservation.
    fn interaction_request(
        &self,
        system: &str,
        history: &[Message],
        tools: &BTreeMap<String, Arc<dyn Tool>>,
        policy: &ToolPolicy,
    ) -> Request {
        let tools_section = tool_prompt(tools, policy);
        let system = if tools_section.is_empty() {
            system.to_owned()
        } else {
            format!("{system}\n\n{tools_section}")
        };
        Request {
            system,
            messages: history.to_vec(),
            tools: tools
                .iter()
                .filter(|(name, tool)| is_advertised(name, tool.as_ref(), policy))
                .map(|(_, tool)| tool.definition())
                .collect(),
            max_output_tokens: self.provider.model().output_tokens,
        }
    }
    /// Compaction at the interaction boundary, before the result is reported.
    /// The trigger decides; a skipped or failed summary never fails a completed
    /// interaction.
    async fn finish_interaction(
        &self,
        turn: &mut Turn<'_>,
        tools: &BTreeMap<String, Arc<dyn Tool>>,
        policy: &ToolPolicy,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<(), AgentError> {
        let Some(context) = &self.context else {
            return Ok(());
        };
        let request = self.interaction_request(turn.system, turn.history.as_slice(), tools, policy);
        let (settled, usage) = context
            .prepare_with_events(request, cancel.clone(), events.clone())
            .await;
        for usage in usage {
            turn.store
                .append(json!({"type":"usage","source":"compaction","usage":usage}))?;
            emit(events, AgentEvent::Usage(usage)).await?;
        }
        if cancel.is_cancelled() {
            return Ok(());
        }
        let settled = match settled {
            Ok(settled) => settled,
            Err(_) => {
                emit(
                    events,
                    AgentEvent::Notice {
                        message: CONTEXT_SETTLE_FAILED_NOTICE.into(),
                    },
                )
                .await?;
                return Ok(());
            }
        };
        self.commit_context(&settled, turn, events, cancel).await
    }
    /// Retry a completion at most once after a context-limit rejection.
    #[allow(clippy::too_many_arguments)]
    async fn complete_with_recovery(
        &self,
        prepared: Request,
        view: Request,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        continuations: &mut usize,
        purpose: &str,
    ) -> Result<(spore_models::Reply, bool, EarlyStarts), AgentError> {
        match self
            .complete(view, turn.store, events, cancel, continuations, purpose)
            .await
        {
            Ok(reply) => Ok(reply),
            Err(error) if is_context_limit(&error) => {
                emit(
                    events,
                    AgentEvent::Notice {
                        message: CONTEXT_COMPACTING_NOTICE.into(),
                    },
                )
                .await?;
                let mut retry = self.recover_context(prepared, turn, events, cancel).await?;
                // The continuation is context, not a prompt. Saving it as a user
                // message would open a page while this turn's terminal timing is
                // still unwritten, and every later page read would fail.
                let continuation = Message::user(RECOVERY_CONTINUATION_PROMPT);
                turn.store
                    .append(crate::continuation::record(RECOVERY_CONTINUATION_PROMPT))?;
                turn.history.push(continuation.clone());
                retry.messages.push(continuation);
                let info = self.provider.model();
                let cap = info.output_tokens.min(info.context_tokens / 8).min(32_768);
                if cap > 0 {
                    retry.max_output_tokens = retry.max_output_tokens.min(cap);
                }
                retry.check_budget(&info)?;
                emit(
                    events,
                    AgentEvent::Notice {
                        message: CONTEXT_CONTINUED_NOTICE.into(),
                    },
                )
                .await?;
                match self
                    .complete(
                        retry,
                        turn.store,
                        events,
                        cancel,
                        continuations,
                        "context_retry",
                    )
                    .await
                {
                    Ok(reply) => Ok(reply),
                    Err(error) if is_context_limit(&error) => Err(AgentError::ContextLimit),
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    }
    /// One detached side completion. It shares the main context as read-only
    /// input, advertises no tools, and persists only sourced usage. `source`
    /// labels that usage record; the host decides how to persist the reply.
    // The detached completion inherits the main turn inputs; `source` only
    // labels its durable usage record.
    #[allow(clippy::too_many_arguments)]
    pub async fn side_complete(
        &self,
        system: &str,
        history: &[Message],
        prompt: &str,
        store: &mut dyn SessionStore,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        source: &str,
    ) -> Result<spore_models::Reply, AgentError> {
        if prompt.is_empty() || prompt.len() > 262_144 {
            return Err(AgentError::Stopped(
                "prompt must contain 1..262144 bytes".into(),
            ));
        }
        if cancel.is_cancelled() {
            return Err(AgentError::Stopped("cancelled".into()));
        }
        let info = self.model();
        let mut messages = history.to_vec();
        messages.push(Message::user(prompt));
        let request = Request {
            system: system.into(),
            messages,
            tools: vec![],
            max_output_tokens: info.output_tokens,
        };
        request.check_budget(&info)?;
        let (reply, _early) = self
            .stream_reply(request, events, cancel, "side_complete", store)
            .await?;
        if !reply.tool_calls.is_empty() {
            return Err(AgentError::Stopped(
                "side completion must not call tools".into(),
            ));
        }
        if leaked_tool_call(&reply.text) {
            return Err(AgentError::Stopped(
                "side completion must not call tools".into(),
            ));
        }
        if reply.text.len() > MAX_REPLY_BYTES {
            return Err(AgentError::Stopped(
                "side completion reply exceeds 1 MiB".into(),
            ));
        }
        store.append(json!({
            "type":"usage",
            "source":source,
            "usage":reply.usage,
        }))?;
        // No `AgentEvent::Usage` here: side billing stays in the journal and
        // must not be attributed to the visible main turn.
        Ok(reply)
    }
    /// Validate one call and obtain its registered implementation. Intent and
    /// start records are written by the group executor only after every call
    /// in the group has passed preflight.
    #[allow(clippy::too_many_arguments)]
    async fn preflight_call(
        &self,
        call: &ToolCall,
        tools: &BTreeMap<String, Arc<dyn Tool>>,
        policy: &ToolPolicy,
        seen: &mut HashSet<String>,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<Preflight, AgentError> {
        if cancel.is_cancelled() {
            return Err(AgentError::Stopped("cancelled".into()));
        }
        if call.id.is_empty() || !seen.insert(call.id.clone()) {
            return Err(AgentError::Stopped(
                "duplicate or empty tool call id; execution refused".into(),
            ));
        }
        let tool = tools
            .get(&call.name)
            .ok_or_else(|| AgentError::Stopped(format!("unknown tool {:?}", call.name)))?
            .clone();
        // ASK is a hard boundary: write tools are not advertised and a
        // hallucinated mutation never becomes an approval prompt.
        policy.authorize_call(&call.name, tool.read_only(), &call.arguments, cancel)?;
        // The deterministic guard runs before any approval prompt. An
        // uncertain call fails closed when no gate can ask the host.
        match policy.guard_decision(&call.name, &call.arguments) {
            None | Some(GuardDecision::Allow) => {}
            Some(GuardDecision::Deny(reason)) => {
                return Ok(Preflight::Denied(reason));
            }
            Some(GuardDecision::Ask(ask)) => {
                let gate = self.approvals.as_ref().ok_or_else(|| {
                    AgentError::Stopped(format!("approval required: {}", ask.reasons.join("; ")))
                })?;
                let receipt = gate
                    .request_with_context(call, &ask, events, cancel)
                    .await?;
                if cancel.is_cancelled() {
                    return Err(ExecutionError::Cancelled.into());
                }
                turn.store
                    .append(json!({"type":"tool_approval","tool_id":call.id,"receipt":receipt}))?;
            }
        }
        // ACT can still require one-call approval for mutating tools. Guarded
        // asks already prompted above, so this uniform path is limited to
        // policies without guard-specific approvals.
        if policy.mode() == Mode::Act
            && !tool.read_only()
            && policy.uniform_approvals()
            && matches!(
                policy.permission_mode(),
                None | Some(PermissionMode::Permissive)
            )
            && let Some(gate) = &self.approvals
        {
            let receipt = gate.request(call, events, cancel).await?;
            if cancel.is_cancelled() {
                return Err(ExecutionError::Cancelled.into());
            }
            turn.store
                .append(json!({"type":"tool_approval","tool_id":call.id,"receipt":receipt}))?;
        }
        if !call.arguments.is_object() {
            return Err(AgentError::Stopped(
                "tool arguments must be a complete JSON object".into(),
            ));
        }
        let hooks = self.hooks.read().expect("hooks").clone();
        for hook in hooks {
            hook.before_tool_call(call).await?;
        }
        Ok(Preflight::Ready(tool))
    }
    /// Run one prepared call, reusing an early start when one exists.
    async fn run_single_call(
        &self,
        prepared: &PreparedCall,
        early: &mut EarlyStarts,
        cancel: &CancellationToken,
    ) -> Option<EarlyOutcome> {
        if let Some(run) = early.take(&prepared.call) {
            return run.join(cancel).await;
        }
        let tool_started = Instant::now();
        let outcome = prepared
            .tool
            .execute(
                prepared.call.arguments.clone(),
                self.environment.as_ref(),
                cancel.clone(),
            )
            .await;
        let duration_ms = u64::try_from(tool_started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Some((outcome, duration_ms))
    }
    /// Run speculative and threshold compaction before a request. A failed or
    /// skipped speculation never fails the turn; only the preparation can.
    async fn prepare_request(
        &self,
        request: Request,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<Request, AgentError> {
        let Some(context) = &self.context else {
            return Ok(request);
        };
        let (_, speculative_usage) = context
            .speculate_with_events(&request, cancel.clone(), events.clone())
            .await;
        for usage in speculative_usage {
            turn.store
                .append(json!({"type":"usage","source":"speculation","usage":usage}))?;
            emit(events, AgentEvent::Usage(usage)).await?;
        }
        let (prepared, summary_usage) = context
            .prepare_with_events(request, cancel.clone(), events.clone())
            .await;
        for usage in summary_usage {
            turn.store
                .append(json!({"type":"usage","source":"compaction","usage":usage}))?;
            emit(events, AgentEvent::Usage(usage)).await?;
        }
        Ok(prepared?)
    }
    /// Preflight and execute one contiguous group in call order. A group with
    /// more than one call is entirely parallel-safe read-only calls, so its
    /// calls run concurrently. Intents, start announcements, outcomes, history,
    /// and finish events stay in assistant call order; only wall-clock
    /// execution overlaps.
    #[allow(clippy::too_many_arguments)]
    async fn execute_tool_group(
        &self,
        calls: &[ToolCall],
        tools: &BTreeMap<String, Arc<dyn Tool>>,
        policy: &ToolPolicy,
        seen: &mut HashSet<String>,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        early: &mut EarlyStarts,
    ) -> Result<GroupOutcome, AgentError> {
        if calls.is_empty() {
            return Ok(GroupOutcome::Completed);
        }
        if cancel.is_cancelled() {
            return Err(AgentError::Stopped("cancelled".into()));
        }
        let mut prepared = Vec::with_capacity(calls.len());
        for call in calls {
            match self
                .preflight_call(call, tools, policy, seen, turn, events, cancel)
                .await
            {
                Ok(Preflight::Ready(tool)) => prepared.push(PreparedCall {
                    call: call.clone(),
                    tool,
                }),
                Ok(Preflight::Denied(reason)) => {
                    return Ok(GroupOutcome::Denied {
                        call_id: call.id.clone(),
                        reason,
                    });
                }
                Err(error) => {
                    record_unstarted_calls(calls, &error, turn)?;
                    return Err(error);
                }
            }
        }
        announce_prepared(&prepared, turn, events).await?;
        if prepared.len() == 1 {
            let prepared = prepared.pop().expect("one prepared call");
            let Some((outcome, duration_ms)) = self.run_single_call(&prepared, early, cancel).await
            else {
                return Err(AgentError::Stopped("cancelled".into()));
            };
            self.finish_tool_call(&prepared.call, outcome, duration_ms, turn, events)
                .await?;
        } else {
            self.execute_concurrent_group(prepared, turn, events, cancel, early)
                .await?;
        }
        Ok(GroupOutcome::Completed)
    }
    /// Run a fully preflighted parallel-safe group. Results are collected by
    /// completion but finalized strictly in call order. Cancellation aborts
    /// every remaining task and returns without fabricating outcomes.
    async fn execute_concurrent_group(
        &self,
        prepared: Vec<PreparedCall>,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        early: &mut EarlyStarts,
    ) -> Result<(), AgentError> {
        if cancel.is_cancelled() {
            return Err(AgentError::Stopped("cancelled".into()));
        }
        let count = prepared.len();
        let mut tasks = JoinSet::new();
        let mut identities = HashMap::new();
        let mut early_runs: Vec<Option<EarlyRun>> = (0..count).map(|_| None).collect();
        for (index, prepared) in prepared.iter().enumerate() {
            if let Some(run) = early.take(&prepared.call) {
                early_runs[index] = Some(run);
                continue;
            }
            let tool = prepared.tool.clone();
            let arguments = prepared.call.arguments.clone();
            let environment = self.environment.clone();
            let token = cancel.clone();
            let handle = tasks.spawn(async move {
                let started = Instant::now();
                let outcome = tool.execute(arguments, environment.as_ref(), token).await;
                let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                (index, outcome, duration_ms)
            });
            identities.insert(handle.id(), index);
        }
        let mut outcomes: Vec<Option<(Result<String, ExecutionError>, u64)>> =
            (0..count).map(|_| None).collect();
        let mut early_runs = early_runs.into_iter().enumerate();
        while let Some((index, run)) = early_runs.next() {
            if let Some(run) = run {
                match run.join(cancel).await {
                    Some(result) => outcomes[index] = Some(result),
                    None => {
                        for (_, rest) in early_runs {
                            if let Some(rest) = rest {
                                rest.handle.abort();
                                let _ = rest.handle.await;
                            }
                        }
                        tasks.abort_all();
                        while tasks.join_next().await.is_some() {}
                        return Err(AgentError::Stopped("cancelled".into()));
                    }
                }
            }
        }
        while !tasks.is_empty() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    tasks.abort_all();
                    while tasks.join_next().await.is_some() {}
                    return Err(AgentError::Stopped("cancelled".into()));
                }
                joined = tasks.join_next() => {
                    let Some(joined) = joined else { break; };
                    match joined {
                        Ok((index, outcome, duration_ms)) => {
                            outcomes[index] = Some((outcome, duration_ms));
                        }
                        Err(error) => {
                            // A panicking tool must not strand its siblings or
                            // abort the turn; it becomes an ordered error result.
                            if let Some(index) = identities.get(&error.id()).copied() {
                                outcomes[index] = Some((
                                    Err(ExecutionError::Failed("tool task failed".into())),
                                    0,
                                ));
                            }
                        }
                    }
                }
            }
        }
        for (prepared, outcome) in prepared.iter().zip(outcomes) {
            let (outcome, duration_ms) = outcome.ok_or_else(|| {
                AgentError::Stopped("parallel tool task completed without a result".into())
            })?;
            self.finish_tool_call(&prepared.call, outcome, duration_ms, turn, events)
                .await?;
        }
        Ok(())
    }
    /// Persist and announce one outcome. Callers finalize in call order, so a
    /// completed-later call cannot overtake an earlier one in the journal.
    async fn finish_tool_call(
        &self,
        call: &ToolCall,
        outcome: Result<String, ExecutionError>,
        duration_ms: u64,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
    ) -> Result<(), AgentError> {
        let (mut output, is_error) = match outcome {
            Ok(text) => (text, false),
            Err(error) => (error.to_string(), true),
        };
        if output.len() > 65_536 {
            let mut end = 65_536;
            while !output.is_char_boundary(end) {
                end -= 1;
            }
            output.truncate(end);
            output.push_str("\n[tool result truncated]");
        }
        let message = Message::tool(&call.id, &output, is_error);
        turn.store
            .append(json!({"type":"tool_outcome","id":call.id,"message":message}))?;
        turn.history.push(message);
        emit(
            events,
            AgentEvent::ToolFinished {
                id: call.id.clone(),
                output: output.clone(),
                is_error,
            },
        )
        .await?;
        emit(
            events,
            AgentEvent::ToolTiming {
                id: call.id.clone(),
                name: call.name.clone(),
                duration_ms,
            },
        )
        .await?;
        let hooks = self.hooks.read().expect("hooks").clone();
        for hook in hooks {
            hook.after_tool_call(call, &output, is_error).await;
        }
        Ok(())
    }
    /// Execute a user shell command without a provider request or model-history
    /// message. Use the live Bash implementation, policy, approvals, and hooks.
    pub async fn exec(
        &self,
        command: &str,
        mut turn: Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: CancellationToken,
    ) -> Result<String, AgentError> {
        if command.trim().is_empty() || command.len() > 16_384 || command.contains('\0') {
            return Err(AgentError::Stopped("invalid exec command".into()));
        }
        let call = ToolCall {
            id: format!("exec-{}", self.next_request.fetch_add(1, Ordering::Relaxed)),
            name: "bash".into(),
            arguments: json!({"command":command,"reduce_output":false}),
        };
        let tools = self.tools.read().expect("tools").clone();
        let policy = self.policy.read().expect("policy").clone();
        let tool = match self
            .preflight_call(
                &call,
                &tools,
                &policy,
                &mut HashSet::new(),
                &mut turn,
                events,
                &cancel,
            )
            .await?
        {
            Preflight::Ready(tool) => tool,
            Preflight::Denied(reason) => {
                return Err(AgentError::Stopped(format!(
                    "guard denied tool call: {reason}"
                )));
            }
        };
        turn.store
            .append(json!({"type":"exec_intent","id":call.id,"command":command}))?;
        let outcome = tool
            .execute(call.arguments.clone(), self.environment.as_ref(), cancel)
            .await;
        let (output, is_error) = match &outcome {
            Ok(output) => (output.clone(), false),
            Err(error) => (error.to_string(), true),
        };
        turn.store.append(
            json!({"type":"exec_outcome","id":call.id,"output":output,"is_error":is_error}),
        )?;
        let hooks = self.hooks.read().expect("hooks").clone();
        for hook in hooks {
            hook.after_tool_call(&call, &output, is_error).await;
        }
        outcome.map_err(AgentError::from)
    }

    pub async fn run(
        &self,
        mut turn: Turn<'_>,
        events: mpsc::Sender<AgentEvent>,
        cancel: CancellationToken,
    ) -> Result<String, AgentError> {
        let started = std::time::Instant::now();
        let before = turn.store.record_count();
        // Provider and tool code can panic. Release the mailbox on the way out,
        // or the next turn on the kept session refuses to start. Releasing an
        // already finished mailbox is a no-op.
        struct Release(Arc<crate::steering::Steering>);
        impl Drop for Release {
            fn drop(&mut self) {
                let _ = self.0.finish();
            }
        }
        let _release = Release(self.steering.clone());
        let mut result = {
            let run = self.run_inner(&mut turn, &events, &cancel);
            tokio::pin!(run);
            let mut tick = tokio::time::interval_at(
                tokio::time::Instant::now() + Duration::from_secs(1),
                Duration::from_secs(1),
            );
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    result=&mut run=>break result,
                    _=tick.tick()=>{let _=events.try_send(AgentEvent::Elapsed {elapsed_ms:u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)});}
                }
            }
        };
        match self.steering.finish() {
            Ok(rejected) => {
                for id in rejected {
                    let _ = emit(&events, AgentEvent::SteeringRejected { id }).await;
                }
            }
            Err(error) => result = Err(error),
        }
        let original_status = if result.is_ok() {
            "completed"
        } else if cancel.is_cancelled() {
            "cancelled"
        } else {
            "failed"
        };
        if let Err(error) = &result
            && original_status == "failed"
        {
            // Best effort and before `interaction_timing`, which closes the turn.
            let _ = turn.store.append(json!({
                "type":"turn_failure",
                "error":error_diagnostic(error),
                "display":error.to_string(),
            }));
        }
        let prompt_id = turn
            .store
            .records()
            .iter()
            .enumerate()
            .skip(before)
            .find(|(_, r)| {
                crate::journal::kind(r) == Some("message")
                    && crate::journal::role(r) == Some("user")
            })
            .map(|(i, _)| (i + 1) as u64);
        let mut elapsed_ms = None;
        if let Some(prompt_id) = prompt_id {
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            match turn.store.append(json!({"type":"interaction_timing","prompt_id":prompt_id,"elapsed_ms":elapsed,"status":original_status})) {
                Ok(())=>elapsed_ms=Some(elapsed),
                Err(source)=>result=Err(AgentError::Finalization {source,prior:result.err().map(Box::new)}),
            }
        }
        let (text, status) = match &result {
            Ok(text) => (text.clone(), "completed"),
            Err(error @ AgentError::Finalization { .. }) => (error.to_string(), "failed"),
            Err(_) if cancel.is_cancelled() => (String::new(), "cancelled"),
            Err(error) => (error.to_string(), "failed"),
        };
        // A terminal event is independent of cancellation. Bound delivery on disconnect.
        let _ = emit(
            &events,
            AgentEvent::Finished {
                text,
                status: status.into(),
                prompt_id,
                elapsed_ms,
            },
        )
        .await;
        result
    }
    fn record_truncation(
        turn: &mut Turn<'_>,
        reply: &spore_models::Reply,
        continuations: usize,
        exhausted: bool,
    ) -> Result<(), AgentError> {
        if reply.truncated {
            // Observable marker without provider text.
            turn.store.append(json!({
                "type":"truncated",
                "continuations":continuations,
                "exhausted":exhausted,
                "stop_reason":reply.stop_reason,
            }))?;
        }
        Ok(())
    }
    async fn emit_steering(
        &self,
        prompt_id: u64,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
    ) -> Result<(), AgentError> {
        for input in self.steering.apply(prompt_id, turn.store, turn.history)? {
            emit(
                events,
                AgentEvent::SteeringApplied {
                    id: input.id,
                    text: input.text,
                    prompt_id,
                },
            )
            .await?;
        }
        Ok(())
    }
    /// Validate and store the user prompt. Returns its prompt identifier.
    async fn admit_prompt(
        &self,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
    ) -> Result<u64, AgentError> {
        if turn.prompt.is_empty() || turn.prompt.len() > 262_144 {
            return Err(AgentError::Stopped(
                "prompt must contain 1..262144 bytes".into(),
            ));
        }
        emit(events, AgentEvent::Started).await?;
        let mut user = Message::user(turn.prompt);
        user.images = std::mem::take(&mut *self.images.lock().expect("image lock"));
        // The resume list orders sessions by the moment a prompt was accepted.
        // Resuming a session never writes this record.
        let accepted = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        turn.store
            .append(json!({"type":"message", "at":accepted, "message":user}))?;
        turn.history.push(user);
        let current_prompt_id = turn.store.record_count() as u64;
        emit(events, prompt_saved(turn.store.records())).await?;
        Ok(current_prompt_id)
    }
    /// Run every tool call of one reply in groups and track mutations.
    async fn run_tool_calls(
        &self,
        calls: &[ToolCall],
        context: &ToolRun<'_>,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        progress: &mut ToolProgress,
    ) -> Result<(), AgentError> {
        let mut start = 0usize;
        while start < calls.len() {
            let end = tool_group_end(context.tools, calls, start);
            let tool_messages = turn.history.len();
            let outcome = self
                .execute_tool_group(
                    &calls[start..end],
                    context.tools,
                    context.policy,
                    &mut progress.seen,
                    turn,
                    events,
                    cancel,
                    &mut progress.early,
                )
                .await?;
            if let GroupOutcome::Denied { call_id, reason } = outcome {
                record_blocked_calls(&calls[start..], &call_id, &reason, turn)?;
                return Ok(());
            }
            track_mutations(
                &calls[start..end],
                &turn.history[tool_messages..],
                context.model_requests,
                &mut progress.has_mutation,
                &mut progress.successful_check,
            );
            start = end;
        }
        Ok(())
    }
    async fn run_inner(
        &self,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<String, AgentError> {
        let current_prompt_id = self.admit_prompt(turn, events).await?;
        let mut progress = ToolProgress {
            seen: turn
                .history
                .iter()
                .flat_map(|m| m.tool_calls.iter().map(|c| c.id.clone()))
                .collect(),
            early: EarlyStarts::new(),
            has_mutation: false,
            successful_check: None,
        };
        let mut continuations = 0usize;
        let mut model_requests = 0usize;
        let mut reminder_sent = false;
        let tools = self.tools.read().expect("tools").clone();
        loop {
            if cancel.is_cancelled() {
                return Err(AgentError::Stopped("cancelled".into()));
            }
            model_requests += 1;
            self.emit_steering(current_prompt_id, turn, events).await?;
            let policy = self.policy.read().expect("policy").clone();
            let info = self.provider.model();
            let request =
                self.interaction_request(turn.system, turn.history.as_slice(), &tools, &policy);
            let request = self.prepare_request(request, turn, events, cancel).await?;
            request.check_budget(&info)?;
            self.commit_context(&request, turn, events, cancel).await?;
            let mut view = match &self.context {
                Some(context) => context.model_view(request.clone())?,
                None => request.clone(),
            };
            if !reminder_sent
                && progress.successful_check.is_some_and(|check_request| {
                    model_requests.saturating_sub(check_request) >= COMPLETION_REMINDER_AFTER
                })
            {
                reminder_sent = add_completion_reminder(&mut view, &info);
            }
            view.check_budget(&info)?;
            let (reply, exhausted, early) = self
                .complete_with_recovery(
                    request,
                    view,
                    turn,
                    events,
                    cancel,
                    &mut continuations,
                    "main",
                )
                .await?;
            let assistant = Message::assistant_with_reasoning(
                &reply,
                self.reasoning_trace.load(Ordering::Relaxed),
            );
            turn.store
                .append(json!({"type":"message","message":assistant}))?;
            turn.history.push(assistant);
            Self::record_truncation(turn, &reply, continuations, exhausted)?;
            if reply.tool_calls.is_empty() {
                if self.steering.pending()? && !reply.truncated {
                    continue;
                }
                if exhausted || reply.truncated {
                    return Err(AgentError::IncompleteResponse);
                }
                // A finished interaction is compacted now, so the next one starts
                // under the limit instead of paying for the summary on its first
                // request. An interaction that starts over the limit is compacted
                // by the request preparation above.
                self.finish_interaction(turn, &tools, &policy, events, cancel)
                    .await?;
                return Ok(reply.text);
            }
            if reply.truncated {
                // Match Pi: return an error for every truncated call so the
                // model can reissue it, without approvals, hooks, or execution.
                let mut recorded = HashSet::new();
                for call in &reply.tool_calls {
                    if call.id.is_empty() || !recorded.insert(&call.id) {
                        continue;
                    }
                    let output = format!(
                        "Tool call {:?} was not executed: the response hit the output token limit, so its arguments may be truncated. Re-issue the tool call with complete arguments.",
                        call.name
                    );
                    let message = Message::tool(&call.id, &output, true);
                    turn.store
                        .append(json!({"type":"tool_outcome","id":call.id,"message":message}))?;
                    turn.history.push(message);
                    emit(
                        events,
                        AgentEvent::ToolStarted {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            arguments: call.arguments.clone(),
                        },
                    )
                    .await?;
                    emit(
                        events,
                        AgentEvent::ToolFinished {
                            id: call.id.clone(),
                            output,
                            is_error: true,
                        },
                    )
                    .await?;
                }
                continue;
            }
            progress.early = early;
            let context = ToolRun {
                tools: &tools,
                policy: &policy,
                model_requests,
            };
            self.run_tool_calls(
                &reply.tool_calls,
                &context,
                turn,
                events,
                cancel,
                &mut progress,
            )
            .await?;
        }
    }
}

/// The tools and policy that run the calls of one reply.
struct ToolRun<'a> {
    tools: &'a BTreeMap<String, Arc<dyn Tool>>,
    policy: &'a ToolPolicy,
    model_requests: usize,
}

/// State that persists across the tool calls of one interaction.
struct ToolProgress {
    seen: HashSet<String>,
    early: EarlyStarts,
    has_mutation: bool,
    successful_check: Option<usize>,
}

/// Append the completion reminder when it fits the budget. Returns whether
/// the reminder was kept.
fn add_completion_reminder(view: &mut Request, info: &spore_models::ModelInfo) -> bool {
    view.messages.push(Message::user(COMPLETION_REMINDER));
    if view.check_budget(info).is_ok() {
        return true;
    }
    view.messages.pop();
    false
}

/// End index of the group that starts at `start`. Consecutive concurrent-safe
/// calls share a group; any other call runs alone.
fn tool_group_end(
    tools: &BTreeMap<String, Arc<dyn Tool>>,
    calls: &[ToolCall],
    start: usize,
) -> usize {
    let mut end = start + 1;
    if can_run_concurrently(tools, &calls[start]) {
        while end < calls.len() && can_run_concurrently(tools, &calls[end]) {
            end += 1;
        }
    }
    end
}

fn prompt_saved(records: &[Value]) -> AgentEvent {
    let paged = records
        .first()
        .is_some_and(|r| r["page_context_version"] == 1)
        || records.iter().any(|r| r["type"] == "context_checkpoint");
    AgentEvent::PromptSaved {
        prompt_id: records.len() as u64,
        total: records
            .iter()
            .filter(|r| {
                crate::journal::kind(r) == Some("message")
                    && crate::journal::role(r) == Some("user")
            })
            .count(),
        archived: paged.then_some(false),
    }
}

/// Track the last passing check after a group of calls. A mutation voids an
/// earlier check, and a baseline check cannot arm the reminder before a change.
fn track_mutations(
    calls: &[ToolCall],
    new_messages: &[Message],
    model_requests: usize,
    has_mutation: &mut bool,
    successful_check: &mut Option<usize>,
) {
    for call in calls {
        let succeeded = new_messages.iter().any(|message| {
            message.tool_call_id.as_deref() == Some(call.id.as_str()) && !message.is_error
        });
        if !succeeded {
            continue;
        }
        if matches!(call.name.as_str(), "edit" | "write") {
            *has_mutation = true;
            *successful_check = None;
        } else if *has_mutation && is_test_check(call) {
            *successful_check = Some(model_requests);
        }
    }
}

/// The assistant message that holds these calls is already durable, so record
/// an outcome for every call that was not started. Otherwise a denied or
/// cancelled approval leaves the journal looking like the call may have run.
fn record_unstarted_calls(
    calls: &[ToolCall],
    error: &AgentError,
    turn: &mut Turn<'_>,
) -> Result<(), AgentError> {
    let text = format!("tool call not executed: {error}");
    let mut recorded = HashSet::new();
    for call in calls {
        if call.id.is_empty() || !recorded.insert(call.id.clone()) {
            continue;
        }
        let message = Message::tool(&call.id, &text, true);
        turn.store.append(json!({
            "type":"tool_outcome",
            "id":call.id,
            "message":message,
        }))?;
        turn.history.push(message);
    }
    Ok(())
}

/// Record one blocked call and every call that was not checked after it.
/// The next model request receives a complete set of tool results.
fn record_blocked_calls(
    calls: &[ToolCall],
    denied_id: &str,
    reason: &str,
    turn: &mut Turn<'_>,
) -> Result<(), AgentError> {
    let denied = format!("tool call not executed: execution denied: {reason}");
    let skipped = format!(
        "tool call not executed because another call in the same reply was denied: {reason}"
    );
    let mut recorded = HashSet::new();
    for call in calls {
        if call.id.is_empty() || !recorded.insert(call.id.clone()) {
            continue;
        }
        let text = if call.id == denied_id {
            &denied
        } else {
            &skipped
        };
        let message = Message::tool(&call.id, text, true);
        turn.store.append(json!({
            "type":"tool_outcome",
            "id":call.id,
            "message":message,
        }))?;
        turn.history.push(message);
    }
    Ok(())
}

/// Write the intent record and the start event of each prepared call, in call order.
async fn announce_prepared(
    prepared: &[PreparedCall],
    turn: &mut Turn<'_>,
    events: &mpsc::Sender<AgentEvent>,
) -> Result<(), AgentError> {
    for prepared in prepared {
        turn.store.append(json!({
            "type":"tool_intent",
            "id":prepared.call.id,
            "name":prepared.call.name,
        }))?;
        emit(
            events,
            AgentEvent::ToolStarted {
                id: prepared.call.id.clone(),
                name: prepared.call.name.clone(),
                arguments: prepared.call.arguments.clone(),
            },
        )
        .await?;
    }
    Ok(())
}

/// Build the next request of a continuation loop. `None` means the continuation
/// prompt no longer fits the model budget.
fn continuation_attempt(
    request: &Request,
    accumulated: &spore_models::Reply,
    segments: &[String],
    info: &spore_models::ModelInfo,
) -> Option<Request> {
    let mut attempt = request.clone();
    if segments.is_empty() {
        return Some(attempt);
    }
    attempt
        .messages
        .push(Message::assistant_text(accumulated.text.clone()));
    attempt.messages.push(Message::user(CONTINUATION_PROMPT));
    attempt.check_budget(info).ok()?;
    Some(attempt)
}

/// Whether a continuation segment makes no progress.
fn segment_stalls(segment: &str, segments: &[String]) -> bool {
    segment.is_empty() || segments.iter().any(|previous| previous == segment)
}

fn add_usage(total: &mut spore_models::Usage, usage: &spore_models::Usage) {
    total.input_tokens = total.input_tokens.saturating_add(usage.input_tokens);
    total.output_tokens = total.output_tokens.saturating_add(usage.output_tokens);
    total.cache_read_tokens = total
        .cache_read_tokens
        .saturating_add(usage.cache_read_tokens);
    total.cache_write_tokens = total
        .cache_write_tokens
        .saturating_add(usage.cache_write_tokens);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records(history: &[Message]) -> Vec<Value> {
        std::iter::once(json!({"type":"session"}))
            .chain(
                history
                    .iter()
                    .map(|message| json!({"type":"message","message":message})),
            )
            .collect()
    }

    fn checkpoint(
        next: &[Message],
        history: &[Message],
    ) -> Result<Option<ContextCheckpoint>, AgentError> {
        checkpoint_transition(&records(history), history, next)
    }

    #[test]
    fn two_prompts_archive_the_older_interaction() {
        let history = vec![
            Message::user("old task"),
            Message::assistant_text("old answer"),
            Message::user("current task"),
        ];
        let next = vec![
            Message::assistant_text("summary"),
            Message::user("current task"),
        ];
        let transition = checkpoint(&next, &history).unwrap().unwrap();
        assert_eq!(
            transition,
            ContextCheckpoint {
                through: 2,
                active_from: 4,
                summary: "summary".into(),
                preserved_users: None,
            }
        );
    }

    #[test]
    fn a_continuation_can_start_the_retained_suffix() {
        let history = vec![
            Message::assistant_text("old answer"),
            Message::user("Continue the interrupted work"),
            Message::assistant_text("more work"),
        ];
        let records = vec![
            json!({"type":"session"}),
            json!({"type":"message","message":{"role":"assistant","text":"old answer"}}),
            crate::continuation::record("Continue the interrupted work"),
            json!({"type":"message","message":{"role":"assistant","text":"more work"}}),
        ];
        let next = vec![
            Message::assistant_text("summary"),
            Message::user("Continue the interrupted work"),
            Message::assistant_text("more work"),
        ];
        let transition = checkpoint_transition(&records, &history, &next)
            .unwrap()
            .unwrap();
        assert_eq!(
            transition,
            ContextCheckpoint {
                through: 0,
                active_from: 3,
                summary: "summary".into(),
                preserved_users: Some(Vec::new()),
            }
        );
    }

    #[test]
    fn a_continuation_refuses_the_legacy_prompt_only_boundary() {
        let history = vec![
            Message::user("old task"),
            Message::assistant_text("old answer"),
            Message::user("current task"),
            Message::user("Continue the interrupted work"),
        ];
        let records = vec![
            json!({"type":"session"}),
            json!({"type":"message","message":{"role":"user","text":"old task"}}),
            json!({"type":"message","message":{"role":"assistant","text":"old answer"}}),
            json!({"type":"message","message":{"role":"user","text":"current task"}}),
            crate::continuation::record("Continue the interrupted work"),
        ];
        let next = vec![
            Message::assistant_text("summary"),
            Message::user("current task"),
            Message::user("Continue the interrupted work"),
        ];
        let error = checkpoint_transition(&records, &history, &next).unwrap_err();
        assert!(matches!(
            error,
            AgentError::Stopped(message)
                if message == "context transition must retain a complete message suffix"
        ));
    }

    #[test]
    fn a_late_checkpoint_preserves_large_user_messages_and_provider_fields() {
        let history = (0..48)
            .map(|index| {
                if index % 2 == 0 {
                    let mut user = Message::user(format!("{index} {}", "x".repeat(8192)));
                    user.provider_data = Some(json!({"synthetic_user_metadata":index}));
                    user
                } else {
                    Message::assistant_text(format!("answer {index}"))
                }
            })
            .collect::<Vec<_>>();
        let cut = history.len() - 2;
        let users = history[..cut]
            .iter()
            .filter(|message| message.role == "user")
            .cloned()
            .collect::<Vec<_>>();
        let mut next = vec![Message::assistant_text("summary")];
        next.extend(users.iter().cloned());
        next.extend_from_slice(&history[cut..]);
        let transition = checkpoint(&next, &history).unwrap().unwrap();
        assert_eq!(transition.through, cut as u64);
        assert_eq!(transition.active_from, cut as u64 + 2);
        assert_eq!(transition.preserved_users, Some(users));
        next[1].provider_data = Some(json!({"altered":true}));
        assert!(checkpoint(&next, &history).is_err());
    }

    #[test]
    fn equal_histories_are_not_a_transition() {
        let history = vec![Message::user("only task")];
        assert_eq!(checkpoint(&history, &history).unwrap(), None);
    }

    #[test]
    fn leaked_tool_call_markup_is_not_an_answer() {
        assert!(leaked_tool_call(
            "\n\n<|DSML| calls>\n<|DSML| invoke name=\"bash\">"
        ));
        assert!(leaked_tool_call("<\u{FF5C}DSML\u{FF5C} calls>"));
        assert!(!leaked_tool_call("The settings live in config.yml."));
    }

    #[test]
    fn retained_messages_must_be_a_suffix_of_history() {
        let history = vec![
            Message::user("old task"),
            Message::assistant_text("old answer"),
            Message::user("current task"),
        ];
        let next = vec![
            Message::assistant_text("summary"),
            Message::user("different task"),
        ];
        let error = checkpoint(&next, &history).unwrap_err();
        assert_eq!(
            error.to_string(),
            "agent stopped: context transition must preserve user instructions and an exact complete suffix"
        );
    }

    #[test]
    fn malformed_summaries_are_rejected() {
        let history = vec![Message::user("current task")];
        let empty = vec![Message::assistant_text(""), Message::user("current task")];
        assert_eq!(
            checkpoint(&empty, &history).unwrap_err().to_string(),
            "agent stopped: context transition must retain complete active interactions"
        );
        let user_summary = vec![Message::user("summary"), Message::user("current task")];
        assert_eq!(
            checkpoint(&user_summary, &history).unwrap_err().to_string(),
            "agent stopped: context transition must retain complete active interactions"
        );
    }

    #[test]
    fn a_single_interaction_has_no_older_prompt_to_archive() {
        let history = vec![Message::user("current task")];
        let next = vec![
            Message::assistant_text("summary"),
            Message::user("current task"),
        ];
        let error = checkpoint(&next, &history).unwrap_err();
        assert_eq!(
            error.to_string(),
            "agent stopped: context transition has no completed interaction to archive"
        );
    }
}
