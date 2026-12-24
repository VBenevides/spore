use crate::{
    ApprovalGate, BackgroundCompaction, ContextPass, ExecutionEnvironment, ExecutionError,
    SessionStore, Tool, ToolHook,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use spore_models::{Message, ModelError, ModelEvent, Provider, Request, ToolCall, Usage};
use spore_policy::{Mode, PermissionMode, ToolPolicy, guard::GuardDecision};
use std::collections::VecDeque;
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
        #[serde(default)]
        prompt_sha256: Option<String>,
        #[serde(default)]
        tool_schema_sha256: Option<String>,
        #[serde(default)]
        profile: Option<String>,
        #[serde(default)]
        agent_backend: Option<String>,
    },
    /// Numeric source sizes for one provider attempt. No raw request text.
    RequestComposition {
        request_id: u64,
        purpose: String,
        attempt: usize,
        sizes: BTreeMap<String, u64>,
        input_tokens: Option<u64>,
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
    /// Bounded verification state. Command and state are hashes; raw
    /// arguments, output, and secrets do not enter this event.
    VerificationEvidence {
        id: String,
        tool: String,
        command_sha256: String,
        #[serde(default)]
        state_sha256: Option<String>,
        status: String,
        #[serde(default)]
        coverage: Vec<String>,
        coverage_complete: bool,
        applicability: String,
        prior_applicable: bool,
        #[serde(default)]
        prior_status: Option<String>,
        #[serde(default)]
        invalidated_by: Option<String>,
        #[serde(default)]
        reason: Option<String>,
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
/// Restore the provider-visible slim projection from the latest valid
/// checkpoint entries and the messages appended after its history count.
fn restore_slim_view(
    entries: &[Value],
    history: &[Message],
    history_count: usize,
) -> Result<(Vec<Message>, bool), String> {
    if !complete_context_groups(history) {
        return Err("Invalid Spore context history.".into());
    }
    let Some(entry) = entries.iter().rev().find(|e| e["type"] == "compaction") else {
        return Ok((history.to_vec(), false));
    };
    let Ok(mut messages) = serde_json::from_value::<Vec<Message>>(entry["messages"].clone()) else {
        return Ok((history.to_vec(), true));
    };
    if history_count > history.len() {
        return Ok((history.to_vec(), true));
    }
    messages.extend_from_slice(&history[history_count..]);
    if !complete_context_groups(&messages) {
        return Ok((history.to_vec(), true));
    }
    Ok((messages, false))
}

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

/// The journal checkpoint that defines the currently loaded context. Resets
/// clear earlier checkpoints.
fn latest_preserved_checkpoint(records: &[Value]) -> Option<&Value> {
    let mut latest = None;
    for record in records {
        if record["type"] == "context_checkpoint_reset" {
            latest = None;
        }
        if record["type"] == "context_checkpoint" && record["preserved_users"].is_array() {
            latest = Some(record);
        }
    }
    latest
}

fn same_preserved_user(expected: &Value, actual: &Message) -> bool {
    let Ok(expected) = Message::deserialize(expected) else {
        return false;
    };
    expected.role == actual.role
        && expected.text == actual.text
        && expected.tool_calls == actual.tool_calls
        && expected.tool_call_id == actual.tool_call_id
        && expected.is_error == actual.is_error
        && expected.provider_data == actual.provider_data
        && expected.images.len() == actual.images.len()
        && expected
            .images
            .iter()
            .zip(&actual.images)
            .all(|(expected, actual)| {
                expected.media_type == actual.media_type && expected.source == actual.source
            })
}

/// Number of trailing entries in a checkpoint's preserved users that belong to
/// the active interaction. Prompts at or before `through` are already archived.
pub fn active_preserved_users(
    records: &[Value],
    through: u64,
    active_from: u64,
    total: usize,
) -> usize {
    if total == 0 {
        return 0;
    }
    let start = usize::try_from(through).unwrap_or(0);
    let end = usize::try_from(active_from.saturating_sub(1)).unwrap_or(records.len());
    let active = records
        .iter()
        .enumerate()
        .skip(start)
        .take(end.saturating_sub(start))
        .filter(|(_, record)| {
            crate::continuation::is_continuation(record)
                || (crate::journal::kind(record) == Some("message")
                    && crate::journal::role(record) == Some("user"))
        })
        .count();
    active.min(total)
}

/// Remove older archived user messages from a loaded history before regular
/// compaction. Only the active interaction's preserved user entries and new
/// messages remain. The summary still represents the removed prompts.
pub fn loaded_compaction_history(records: &[Value], history: &[Message]) -> Vec<Message> {
    let Some(checkpoint) = latest_preserved_checkpoint(records) else {
        return history.to_vec();
    };
    let Some(users) = checkpoint["preserved_users"].as_array() else {
        return history.to_vec();
    };
    let total = users.len();
    if total == 0 || history.len() < total + 1 || history[0].role != "assistant" {
        return history.to_vec();
    }
    if !users
        .iter()
        .zip(&history[1..=total])
        .all(|(expected, actual)| same_preserved_user(expected, actual))
    {
        return history.to_vec();
    }
    let through = checkpoint["through"].as_u64().unwrap_or(0);
    let active_from = checkpoint["active_from"].as_u64().unwrap_or(0);
    let active = active_preserved_users(records, through, active_from, total);
    let drop = total.saturating_sub(active);
    if drop == 0 {
        return history.to_vec();
    }
    let mut filtered = Vec::with_capacity(history.len() - drop);
    filtered.push(history[0].clone());
    filtered.extend_from_slice(&history[1 + drop..=total]);
    filtered.extend_from_slice(&history[1 + total..]);
    filtered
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
    let filtered = loaded_compaction_history(records, history);
    let history = filtered.as_slice();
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
    let mut prefix_users = vec![0usize; history.len() + 1];
    for (index, message) in history.iter().enumerate() {
        prefix_users[index + 1] = prefix_users[index] + usize::from(message.role == "user");
    }
    let non_users_needed = history.len() as isize - retained.len() as isize;
    for split in 1..history.len() {
        let user_count = prefix_users[split];
        let prefix_non_users = (split - user_count) as isize;
        if prefix_non_users > non_users_needed {
            break;
        }
        let suffix = &history[split..];
        if retained.len() != user_count + suffix.len() {
            continue;
        }
        if !retained[..user_count]
            .iter()
            .eq(history[..split].iter().filter(|m| m.role == "user"))
            || retained[user_count..] != *suffix
        {
            continue;
        }
        // The same view results from cutting before or after a continuation.
        // Cut after it: a suffix that starts there reads as a new prompt, which
        // would mark the running interaction as archived.
        if suffix.len() > 1 && crate::continuation::is_compaction_prompt(&suffix[0]) {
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
            preserved_users: Some(
                history[..split]
                    .iter()
                    .filter(|m| m.role == "user")
                    .cloned()
                    .collect(),
            ),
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

/// Read-only calls of one agent that run at the same time.
const TOOL_CONCURRENCY: usize = 8;

pub struct Agent {
    /// One permit per running concurrent or early-started call.
    tool_permits: Arc<tokio::sync::Semaphore>,
    native: crate::native::Composition,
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
    request_diagnostics: std::sync::atomic::AtomicBool,
    /// Configured profile and backend labels for request provenance.
    profile: Option<String>,
    agent_backend: Option<String>,
}

/// A truncated text-only answer is continued at most this many times per user
/// turn. This is a fixed bound, not a user-facing setting.
const MAX_CONTINUATIONS: usize = 2;
const CONTINUATION_PROMPT: &str = "Continue exactly where the previous response stopped. Do not repeat text already produced. Output only the continuation.";
use crate::continuation::{COMPACTION_CONTINUATION_PROMPT, RECOVERY_CONTINUATION_PROMPT};
const CONTEXT_COMPACTING_NOTICE: &str =
    "Model context limit reached; compacting older conversation.";
const CONTEXT_CONTINUED_NOTICE: &str = "Context compacted; continuing the interrupted work.";
const CONTEXT_MID_TURN_NOTICE: &str =
    "Compaction threshold reached; compacting before the work continues.";
const CONTEXT_MID_TURN_FAILED_NOTICE: &str =
    "Context compaction failed; continuing with the current context.";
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
/// this turn. Disabled, mutating, and hidden tools never appear in ASK.
fn tool_prompt(tools: &BTreeMap<String, Arc<dyn Tool>>, policy: &ToolPolicy) -> String {
    let mut lines = Vec::new();
    for (name, tool) in tools {
        if !is_advertised(name, tool.as_ref(), policy) {
            continue;
        }
        // Descriptions already travel in the tool schemas. Repeat only action
        // selectors and the discovery tool so native guidance stays explicit.
        let definition = tool.definition();
        let selectors = ["action", "operation"]
            .iter()
            .filter_map(|field| {
                let choices = definition.parameters["properties"][*field]["enum"].as_array()?;
                Some(format!(" {field}={}", serde_json::to_string(choices).ok()?))
            })
            .collect::<String>();
        if !selectors.is_empty() || name == "discover_tools" {
            lines.push(format!("- {name}{selectors}"));
        }
    }
    if lines.is_empty() {
        String::new()
    } else {
        let mut guidance = String::from(
            "Select actions with JSON arguments. A list action lists that tool's records.",
        );
        if tools
            .get("discover_tools")
            .is_some_and(|tool| is_advertised("discover_tools", tool.as_ref(), policy))
        {
            guidance.push_str(
                " discover_tools {\"query\":\"\"} lists deferred tools (up to 20 results); narrow by name or substring. Load {\"load\":\"name\"} before use. Discovery omits eager tools.",
            );
        }
        format!("<tools>\n{guidance}\n{}\n</tools>", lines.join("\n"))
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
            native: Default::default(),
            provider,
            tool_permits: Arc::new(tokio::sync::Semaphore::new(TOOL_CONCURRENCY)),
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
            request_diagnostics: std::sync::atomic::AtomicBool::new(true),
            profile: None,
            agent_backend: None,
        })
    }
    /// Independent command runner sharing live policy, tools, hooks, and sandbox.
    /// No conversation, images, steering, or provider-request identity is shared.
    pub fn exec_handle(&self) -> Self {
        Self {
            native: self.native.clone(),
            provider: self.provider.clone(),
            tool_permits: self.tool_permits.clone(),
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
            request_diagnostics: std::sync::atomic::AtomicBool::new(false),
            profile: self.profile.clone(),
            agent_backend: self.agent_backend.clone(),
        }
    }
    /// Run no more calls together than the process quota admits. A quota
    /// rejects an extra process, so a larger group would fail calls.
    pub fn with_process_quota(mut self, max_processes: Option<u32>) -> Self {
        let limit = max_processes.map_or(TOOL_CONCURRENCY, |quota| {
            (quota as usize).clamp(1, TOOL_CONCURRENCY)
        });
        self.tool_permits = Arc::new(tokio::sync::Semaphore::new(limit));
        self
    }
    pub fn with_native_composition(mut self, composition: crate::native::Composition) -> Self {
        self.native = composition;
        self
    }
    /// Attach explicit configured profile and backend names to request telemetry.
    pub fn with_request_profile(
        mut self,
        profile: Option<String>,
        agent_backend: Option<String>,
    ) -> Self {
        self.profile = profile;
        self.agent_backend = agent_backend;
        self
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
    /// Identity of the current slim provider projection: composition, system
    /// prompt, tool schemas, model, window, output limit, and retry budget.
    pub fn compaction_identity(&self, system: &str) -> Value {
        let tools = self.tools.read().expect("tools").clone();
        let policy = self.policy.read().expect("policy").clone();
        let request = self.interaction_request(system, &[], &tools, &policy);
        self.request_identity(&request)
    }
    fn request_identity(&self, request: &Request) -> Value {
        let model = self.model();
        json!({"implementation":"rust-pi-v1","composition":self.native.resolved(),"system":request.system,"tools":request.tools,"model":model.id,"context_window":model.context_tokens,"output_tokens":model.output_tokens,"retries":self.retries})
    }
    /// The active context of a slim session: the latest valid projection plus
    /// the journal messages appended after it. Old journal pages stay archived.
    pub fn slim_context(
        &self,
        system: &str,
        history: &[Message],
        records: &[Value],
    ) -> Result<crate::SlimContext, String> {
        let identity = self.compaction_identity(system);
        let (entries, count) = crate::native::session_state(records, history, &identity);
        let (view, _) = restore_slim_view(&entries, history, count)?;
        Ok(crate::SlimContext { identity, view })
    }
    /// Build the provider request envelope for a compacted view on the active model.
    pub fn compacted_request(&self, system: &str, history: &[Message]) -> Request {
        let tools = self.tools.read().expect("tools").clone();
        let policy = self.policy.read().expect("policy").clone();
        self.interaction_request(system, history, &tools, &policy)
    }
    /// Build one durable slim projection checkpoint for the current history.
    pub fn slim_checkpoint_record(
        &self,
        identity: &Value,
        records: &[Value],
        history: &[Message],
        messages: Vec<Message>,
    ) -> Result<Value, String> {
        let has_header = !crate::native::session_state(records, history, identity)
            .0
            .is_empty();
        let mut data = json!({"entries":[{"type":"compaction","messages":messages}]});
        if !has_header {
            data["header"] = json!({"type":"session","implementation":"rust-pi-v1"});
        }
        crate::native::session_checkpoint(&data, history, identity)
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
    /// Toggle numeric request diagnostics without changing model requests.
    pub fn set_request_diagnostics(&self, enabled: bool) {
        self.request_diagnostics.store(enabled, Ordering::Relaxed);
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
        // A call without a free permit waits in its group, in call order.
        let Ok(permit) = self.tool_permits.clone().try_acquire_owned() else {
            early.prefix_open = false;
            return;
        };
        let token = cancel.child_token();
        let environment = self.environment.clone();
        let arguments = call.arguments.clone();
        let handle = tokio::spawn(async move {
            let _permit = permit;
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
    fn request_hashes(request: &Request) -> (String, String) {
        let prompt = format!("{:x}", Sha256::digest(request.system.as_bytes()));
        let mut tools = request.tools.clone();
        tools.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.description.cmp(&right.description))
        });
        let schema = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&tools).expect("serializable tool schemas"))
        );
        (prompt, schema)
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
        let (prompt_sha256, tool_schema_sha256) = Self::request_hashes(&request);
        let mut early = EarlyStarts::new();
        let mut partial = PartialReply::default();
        emit(
            events,
            AgentEvent::RequestStarted {
                request_id,
                purpose: purpose.into(),
                prompt_sha256: Some(prompt_sha256),
                tool_schema_sha256: Some(tool_schema_sha256),
                profile: self.profile.clone(),
                agent_backend: self.agent_backend.clone(),
            },
        )
        .await?;
        let mut first_response_ms = None;
        let mut attempt = 0;
        // The Rust Pi loop owns retries for its requests; do not multiply its
        // budget by the Spore transport/continuation recovery loop.
        let retries = if matches!(purpose, "pi_main" | "pi_summary") {
            0
        } else {
            self.retries
        };
        // Only idle recovery keeps partial text. Other retries still discard the
        // failed attempt, without discarding text already used for continuation.
        let mut kept_text = String::new();
        let mut kept_reasoning = String::new();
        let mut tool_repair_requested = false;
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
                    attempt + 1,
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
                    "will_retry":delay.is_some() && attempt < retries,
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
            if attempt == retries {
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
                Err(AgentError::Model(ModelError::IncompleteToolCall(_)))
            ) && !tool_repair_requested
            {
                // No call from the failed response ran. Ask for a fresh, complete
                // call rather than replaying the identical request or repairing JSON.
                request.messages.push(Message::user(
                    "The previous response contained invalid or incomplete JSON tool arguments. No tools from that response were executed. Reissue the needed calls with complete, valid JSON arguments. Use smaller calls if necessary. Do not repeat actions completed before that response.",
                ));
                if let Err(error) = request.check_budget(&self.provider.model()) {
                    persist_partial(store, &partial, purpose)?;
                    break Err(error.into());
                }
                tool_repair_requested = true;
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
                Err(AgentError::Model(ModelError::IncompleteToolCall(_))) => {
                    "requesting complete JSON tool arguments"
                }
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
        attempt: usize,
    ) -> Result<spore_models::Reply, AgentError> {
        let (tx, mut rx) = mpsc::channel(32);
        // Final safety net for compaction, side completions, and any harness
        // path that did not already omit unsupported history images.
        if !self.provider.supports_images() {
            request.strip_images();
        }
        let sizes = self
            .request_diagnostics
            .load(Ordering::Relaxed)
            .then(|| request.composition_chars())
            .flatten();
        let provider = if purpose == "pi_summary" {
            self.provider
                .without_reasoning()
                .unwrap_or_else(|| self.provider.clone())
        } else {
            self.provider.clone()
        };
        let pending = provider.stream(request, tx, cancel.clone());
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
                    if let Some(sizes) = sizes {
                        emit(events, AgentEvent::RequestComposition {
                            request_id,
                            purpose: purpose.into(),
                            attempt,
                            sizes,
                            input_tokens: result.as_ref().ok().map(|reply| reply.usage.prompt_tokens()),
                        }).await?;
                    }
                    let reply = result?;
                    if purpose != "pi_summary"
                        && reply.tool_calls.is_empty()
                        && reply.text.trim().is_empty()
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
        let compaction = purpose == "pi_summary";
        store.append(if compaction {
            json!({"type":"usage","source":"compaction","usage":reply.usage})
        } else {
            json!({"type":"usage","usage":reply.usage})
        })?;
        emit(events, AgentEvent::Usage(reply.usage.clone())).await?;
        if !compaction && let Some(context) = &self.context {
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
        *turn.history = request.messages.to_vec();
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
            .recover_with_events_for_records(
                prepared,
                turn.store.records(),
                cancel.clone(),
                events.clone(),
            )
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
        let tools_section = if self.native.source("instructions") == crate::native::Source::Pi {
            String::new()
        } else {
            tool_prompt(tools, policy)
        };
        let system = if tools_section.is_empty() {
            system.to_owned()
        } else {
            format!("{system}\n\n{tools_section}")
        };
        let mut definitions: Vec<_> = tools
            .iter()
            .filter(|(name, tool)| is_advertised(name, tool.as_ref(), policy))
            .map(|(_, tool)| tool.definition())
            .collect();
        if self.native.source("tool_schemas") == crate::native::Source::Pi {
            definitions.sort_by_key(|tool| {
                ["read", "bash", "edit", "write"]
                    .iter()
                    .position(|name| *name == tool.name)
                    .unwrap_or(4)
            });
        }
        Request {
            system,
            messages: history.to_vec().into(),
            tools: definitions,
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
            .prepare_with_events_for_records(
                request,
                turn.store.records(),
                cancel.clone(),
                events.clone(),
            )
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
        pending: &mut Option<BackgroundCompaction>,
        recovered: &mut bool,
    ) -> Result<(spore_models::Reply, bool, EarlyStarts), AgentError> {
        match self
            .complete(view, turn.store, events, cancel, continuations, purpose)
            .await
        {
            Ok(reply) => Ok(reply),
            Err(error) if is_context_limit(&error) => {
                *recovered = true;
                if let Some(job) = pending.take() {
                    job.cancel();
                    let outcome = job.wait().await;
                    self.record_summary_usage(turn, events, outcome.usage)
                        .await?;
                }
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
            messages: messages.into(),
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
        // Read the live policy: a host mode switch must reach the next call,
        // including a call from a turn that is already running.
        let policy = self.policy.read().expect("policy").clone();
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
    /// Run synchronous compaction before a request. Manual and fallback
    /// preparation stays inline; automatic threshold compaction uses the
    /// background path.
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
        let (prepared, summary_usage) = context
            .prepare_with_events_for_records(
                request,
                turn.store.records(),
                cancel.clone(),
                events.clone(),
            )
            .await;
        self.record_summary_usage(turn, events, summary_usage)
            .await?;
        Ok(prepared?)
    }
    async fn record_summary_usage(
        &self,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        usage: Vec<Usage>,
    ) -> Result<(), AgentError> {
        for usage in usage {
            turn.store
                .append(json!({"type":"usage","source":"compaction","usage":usage}))?;
            emit(events, AgentEvent::Usage(usage)).await?;
        }
        Ok(())
    }
    async fn discard_pending_compaction(
        &self,
        pending: &mut Option<BackgroundCompaction>,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
    ) -> Result<(), AgentError> {
        if let Some(job) = pending.take() {
            job.cancel();
            let outcome = job.wait().await;
            self.record_summary_usage(turn, events, outcome.usage)
                .await?;
        }
        Ok(())
    }
    /// Stop a running interaction that crossed the compaction trigger, compact
    /// it, and ask the model to continue. Without this, one long interaction
    /// grows until the provider rejects it. `slim` is the Pi context view.
    /// A failed summary clears `enabled`, so it is not retried after every
    /// tool result.
    #[allow(clippy::too_many_arguments)]
    async fn compact_mid_turn(
        &self,
        mut slim: Option<(&mut Vec<Message>, &Value)>,
        enabled: &mut bool,
        pending: &mut Option<BackgroundCompaction>,
        turn: &mut Turn<'_>,
        tools: &BTreeMap<String, Arc<dyn Tool>>,
        policy: &ToolPolicy,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<bool, AgentError> {
        // Only a trailing tool result shows that the model is in the middle of
        // its work. The caller has run tools in this interaction.
        if !*enabled || turn.history.last().is_none_or(|m| m.role != "tool") {
            return Ok(false);
        }
        let history = match &slim {
            Some((view, _)) => view.as_slice(),
            None => turn.history.as_slice(),
        };
        let request = self.interaction_request(turn.system, history, tools, policy);
        if !self.over_compaction_trigger(&request, slim.is_some())? {
            return Ok(false);
        }
        self.discard_pending_compaction(pending, turn, events)
            .await?;
        emit(
            events,
            AgentEvent::Notice {
                message: CONTEXT_MID_TURN_NOTICE.into(),
            },
        )
        .await?;
        let compacted = match &mut slim {
            Some((view, identity)) => {
                self.compact_pi_view(view, turn, events, cancel, identity)
                    .await
            }
            None => self.compact_history(request, turn, events, cancel).await,
        };
        let compacted = match compacted {
            Ok(compacted) => compacted,
            // The request can still fit the model, so keep working. A real
            // limit rejection then goes through the usual recovery.
            Err(AgentError::Model(_)) if !cancel.is_cancelled() => {
                *enabled = false;
                emit(
                    events,
                    AgentEvent::Notice {
                        message: CONTEXT_MID_TURN_FAILED_NOTICE.into(),
                    },
                )
                .await?;
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        if !compacted {
            return Ok(false);
        }
        let continuation = Message::user(COMPACTION_CONTINUATION_PROMPT);
        turn.store
            .append(crate::continuation::record(COMPACTION_CONTINUATION_PROMPT))?;
        turn.history.push(continuation.clone());
        if let Some((view, _)) = slim {
            view.push(continuation);
        }
        Ok(true)
    }
    /// Compact the Spore loop history. A context may rewrite the history or
    /// keep its own view of it, so compare what the model would receive.
    async fn compact_history(
        &self,
        request: Request,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<bool, AgentError> {
        let Some(context) = &self.context else {
            return Ok(false);
        };
        let before = context.model_view(request.clone())?.messages;
        let prepared = self.prepare_request(request, turn, events, cancel).await?;
        self.commit_context(&prepared, turn, events, cancel).await?;
        Ok(context.model_view(prepared)?.messages != before)
    }
    fn over_compaction_trigger(&self, request: &Request, slim: bool) -> Result<bool, AgentError> {
        if slim {
            return Ok(self.slim_compaction_needed(request));
        }
        let Some(context) = &self.context else {
            return Ok(false);
        };
        let Some(policy) = context.compaction_policy() else {
            return Ok(false);
        };
        Ok(policy.should_compact(&context.model_view(request.clone())?))
    }
    fn parallel_compaction_enabled(&self) -> bool {
        self.context.as_ref().is_some_and(|context| {
            context.parallel_compaction() && !context.compaction_requested_now()
        })
    }
    /// Start automatic compaction of the immutable prefix before the current
    /// interaction without blocking the running turn.
    #[allow(clippy::too_many_arguments)]
    fn maybe_start_auto_compaction(
        &self,
        turn: &Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        tools: &BTreeMap<String, Arc<dyn Tool>>,
        policy: &ToolPolicy,
        interaction_start: usize,
        pending: &mut Option<BackgroundCompaction>,
    ) {
        if pending.is_some() {
            return;
        }
        if !self.parallel_compaction_enabled() {
            return;
        }
        let Some(context) = &self.context else {
            return;
        };
        let request = self.interaction_request(turn.system, turn.history, tools, policy);
        if let Some(job) = context.start_background_compaction_for_records(
            request,
            turn.store.records(),
            interaction_start,
            cancel.child_token(),
            events.clone(),
        ) {
            *pending = Some(job);
        }
    }
    #[allow(clippy::too_many_arguments)]
    async fn finish_background_interaction(
        &self,
        turn: &mut Turn<'_>,
        tools: &BTreeMap<String, Arc<dyn Tool>>,
        policy: &ToolPolicy,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        interaction_start: usize,
        pending: &mut Option<BackgroundCompaction>,
    ) -> Result<(), AgentError> {
        let Some(context) = &self.context else {
            return Ok(());
        };
        self.maybe_start_auto_compaction(
            turn,
            events,
            cancel,
            tools,
            policy,
            interaction_start,
            pending,
        );
        let Some(job) = pending.take() else {
            return Ok(());
        };
        let outcome = job.wait().await;
        self.record_summary_usage(turn, events, outcome.usage)
            .await?;
        if cancel.is_cancelled() {
            return Ok(());
        }
        let prepared = match outcome.result {
            Ok(Some(prepared)) => prepared,
            Ok(None) => return Ok(()),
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
        if !context.background_compaction_is_durable() {
            if context
                .commit_ephemeral_compaction(prepared, turn.history, interaction_start)
                .is_err()
            {
                emit(
                    events,
                    AgentEvent::Notice {
                        message: CONTEXT_SETTLE_FAILED_NOTICE.into(),
                    },
                )
                .await?;
            }
            return Ok(());
        }
        let mut messages = prepared.prefix;
        messages.extend_from_slice(&turn.history[interaction_start..]);
        let request = self.interaction_request(turn.system, &messages, tools, policy);
        if context.validate_compacted_request(&request).is_err() {
            emit(
                events,
                AgentEvent::Notice {
                    message: CONTEXT_SETTLE_FAILED_NOTICE.into(),
                },
            )
            .await?;
            return Ok(());
        }
        self.commit_context(&request, turn, events, cancel).await?;
        context.commit_compaction_summary(&prepared.summary);
        Ok(())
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
                .preflight_call(call, tools, seen, turn, events, cancel)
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
        let mut queued = VecDeque::new();
        for (index, prepared) in prepared.iter().enumerate() {
            if let Some(run) = early.take(&prepared.call) {
                early_runs[index] = Some(run);
                continue;
            }
            queued.push_back((index, prepared));
        }
        let mut outcomes: Vec<Option<(Result<String, ExecutionError>, u64)>> =
            (0..count).map(|_| None).collect();
        // Early calls hold their own permits and release them when they end,
        // so their results can be collected after the queued calls.
        while !queued.is_empty() || !tasks.is_empty() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    for run in early_runs.iter_mut().filter_map(Option::take) {
                        run.handle.abort();
                        let _ = run.handle.await;
                    }
                    tasks.abort_all();
                    while tasks.join_next().await.is_some() {}
                    return Err(AgentError::Stopped("cancelled".into()));
                }
                permit = self.tool_permits.clone().acquire_owned(), if !queued.is_empty() => {
                    let (Ok(permit), Some((index, prepared))) = (permit, queued.pop_front()) else {
                        return Err(AgentError::Stopped("tool limit is closed".into()));
                    };
                    let tool = prepared.tool.clone();
                    let arguments = prepared.call.arguments.clone();
                    let environment = self.environment.clone();
                    // `is_cancelled` locks its token. A token for each call keeps
                    // calls that check it often from waiting on each other.
                    let token = cancel.child_token();
                    let handle = tasks.spawn(async move {
                        let _permit = permit;
                        let started = Instant::now();
                        let outcome = tool.execute(arguments, environment.as_ref(), token).await;
                        let duration_ms =
                            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                        (index, outcome, duration_ms)
                    });
                    identities.insert(handle.id(), index);
                }
                joined = tasks.join_next(), if !tasks.is_empty() => {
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
                        return Err(AgentError::Stopped("cancelled".into()));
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
        let tool = match self
            .preflight_call(
                &call,
                &tools,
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
    ) -> Result<Vec<crate::steering::Input>, AgentError> {
        let applied = self.steering.apply(prompt_id, turn.store, turn.history)?;
        for input in &applied {
            emit(
                events,
                AgentEvent::SteeringApplied {
                    id: input.id.clone(),
                    text: input.text.clone(),
                    prompt_id,
                },
            )
            .await?;
        }
        Ok(applied)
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
            let policy = self.policy.read().expect("policy").clone();
            let sync_events = self.sync_verification_tracker(
                &mut progress.verification,
                turn.system,
                turn.history,
                context.tools,
                &policy,
            );
            for event in sync_events {
                emit(events, event).await?;
            }
            let outcome = self
                .execute_tool_group(
                    &calls[start..end],
                    context.tools,
                    &mut progress.seen,
                    turn,
                    events,
                    cancel,
                    &mut progress.early,
                )
                .await;
            let outcome = match outcome {
                Ok(outcome) => outcome,
                Err(error) => {
                    let status = interrupted_status(&error, cancel);
                    let observed = observe_tool_group(
                        &mut progress.verification,
                        &calls[start..end],
                        &turn.history[tool_messages..],
                        context.model_requests,
                        Some(status),
                    );
                    let unexecuted = observe_unexecuted_mutations(
                        &mut progress.verification,
                        &calls[end..],
                        status,
                    );
                    for event in observed.into_iter().chain(unexecuted) {
                        let _ = events.try_send(event);
                    }
                    return Err(error);
                }
            };
            if let GroupOutcome::Denied { call_id, reason } = outcome {
                record_blocked_calls(&calls[start..], &call_id, &reason, turn)?;
                let observed = observe_tool_group(
                    &mut progress.verification,
                    &calls[start..],
                    &turn.history[tool_messages..],
                    context.model_requests,
                    Some(VerificationStatus::Denied),
                );
                for event in observed {
                    emit(events, event).await?;
                }
                return Ok(());
            }
            let observed = observe_tool_group(
                &mut progress.verification,
                &calls[start..end],
                &turn.history[tool_messages..],
                context.model_requests,
                None,
            );
            for event in observed {
                emit(events, event).await?;
            }
            start = end;
        }
        Ok(())
    }
    async fn run_pi(
        &self,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<String, AgentError> {
        let prompt_id = self.admit_prompt(turn, events).await?;
        let mut pending: Option<BackgroundCompaction> = None;
        let mut background = true;
        let result = self
            .run_pi_inner(
                turn,
                events,
                cancel,
                prompt_id,
                &mut pending,
                &mut background,
            )
            .await;
        if result.is_err()
            && let Some(job) = pending.take()
        {
            job.cancel();
            let outcome = job.wait().await;
            let _ = self.record_summary_usage(turn, events, outcome.usage).await;
        }
        result
    }
    async fn run_pi_inner(
        &self,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        prompt_id: u64,
        pending: &mut Option<BackgroundCompaction>,
        background: &mut bool,
    ) -> Result<String, AgentError> {
        let tools = self.tools.read().expect("tools").clone();
        let policy = self.policy.read().expect("policy").clone();
        let request = self.interaction_request(turn.system, turn.history, &tools, &policy);
        request.check_images()?;
        let identity = self.request_identity(&request);
        let (session_entries, history_count) =
            crate::native::session_state(turn.store.records(), turn.history, &identity);
        let context_pi = self.native.source("context") == crate::native::Source::Pi;
        let (mut view, invalid_projection) = if context_pi {
            restore_slim_view(&session_entries, turn.history, history_count)
                .map_err(AgentError::Stopped)?
        } else {
            (turn.history.clone(), false)
        };
        if invalid_projection {
            emit(
                events,
                AgentEvent::Notice {
                    message:
                        "Invalid Spore context projection ignored. Continuing with saved history."
                            .into(),
                },
            )
            .await?;
        }
        let interaction_start = turn.history.len() - 1;
        let view_interaction_start = if context_pi {
            let suffix_len = turn.history.len() - interaction_start;
            view.len().saturating_sub(suffix_len)
        } else {
            0
        };
        let mut progress = ToolProgress {
            seen: turn
                .history
                .iter()
                .flat_map(|m| m.tool_calls.iter().map(|c| c.id.clone()))
                .collect(),
            early: EarlyStarts::new(),
            verification: self.new_verification_tracker(
                turn.system,
                turn.history,
                &tools,
                &policy,
            ),
        };
        let mut retry = 0;
        let mut recovered = false;
        let mut mid_turn = true;
        let mut tools_ran = false;
        let mut compacted_mid_turn = false;
        loop {
            if cancel.is_cancelled() {
                return Err(AgentError::Stopped("cancelled".into()));
            }
            if tools_ran {
                let policy = self.policy.read().expect("policy").clone();
                let slim = context_pi.then_some((&mut view, &identity));
                if self
                    .compact_mid_turn(
                        slim,
                        &mut mid_turn,
                        pending,
                        turn,
                        &tools,
                        &policy,
                        events,
                        cancel,
                    )
                    .await?
                {
                    *background = false;
                    compacted_mid_turn = true;
                }
            }
            let before = turn.history.len();
            self.emit_steering(prompt_id, turn, events).await?;
            view.extend_from_slice(&turn.history[before..]);
            let policy = self.policy.read().expect("policy").clone();
            // The Pi context sends its own view, so do not copy the history too.
            let history: &[Message] = if context_pi { &[] } else { turn.history };
            let mut request = self.interaction_request(turn.system, history, &tools, &policy);
            let background_now = *background && self.parallel_compaction_enabled();
            if !background_now && pending.is_some() {
                self.discard_pending_compaction(pending, turn, events)
                    .await?;
            }
            if context_pi {
                request.messages = view.clone().into();
                if background_now {
                    self.maybe_start_pi_background(
                        pending,
                        &view,
                        view_interaction_start,
                        &request,
                        cancel,
                    );
                } else if !compacted_mid_turn && self.slim_compaction_needed(&request) {
                    self.compact_pi_view(&mut view, turn, events, cancel, &identity)
                        .await?;
                    *background = false;
                    request.messages = view.clone().into();
                }
            } else if background_now {
                // The request already holds this history, and its clone is cheap.
                // Building a second one would copy every message again.
                if pending.is_none()
                    && let Some(context) = &self.context
                {
                    *pending = context.start_background_compaction_for_records(
                        request.clone(),
                        turn.store.records(),
                        interaction_start,
                        cancel.child_token(),
                        events.clone(),
                    );
                }
                if let Some(context) = &self.context {
                    request = context.model_view(request)?;
                }
            } else if !compacted_mid_turn {
                request = self.prepare_request(request, turn, events, cancel).await?;
                self.commit_context(&request, turn, events, cancel).await?;
                if let Some(context) = &self.context {
                    request = context.model_view(request)?;
                }
            }
            let (reply, early) = match self
                .stream_reply(request, events, cancel, "pi_main", turn.store)
                .await
            {
                Ok(result) => result,
                Err(error) => {
                    if !recovered && is_context_limit(&error) {
                        *background = false;
                        if let Some(job) = pending.take() {
                            job.cancel();
                            let outcome = job.wait().await;
                            self.record_summary_usage(turn, events, outcome.usage)
                                .await?;
                        }
                        if context_pi {
                            if self
                                .compact_pi_view(&mut view, turn, events, cancel, &identity)
                                .await?
                            {
                                recovered = true;
                                continue;
                            }
                        } else {
                            let request = self.interaction_request(
                                turn.system,
                                turn.history,
                                &tools,
                                &policy,
                            );
                            self.recover_context(request, turn, events, cancel).await?;
                            recovered = true;
                            continue;
                        }
                    }
                    let retryable = matches!(&error, AgentError::Model(e) if crate::native::session_error(e).is_some() && !e.is_context_limit());
                    if !retryable || retry >= self.retries {
                        return Err(error);
                    }
                    retry += 1;
                    turn.store.append(json!({"type":"pi_runtime","event":{"type":"auto_retry_start","attempt":retry}}))?;
                    emit(
                        events,
                        AgentEvent::Notice {
                            message: format!("spore-slim: auto_retry_start ({retry})"),
                        },
                    )
                    .await?;
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(AgentError::Stopped("cancelled".into())),
                        _ = tokio::time::sleep(std::time::Duration::from_millis(2_000 * (1u64 << (retry-1).min(5)))) => {},
                    }
                    continue;
                }
            };
            if retry > 0 {
                turn.store.append(
                    json!({"type":"pi_runtime","event":{"type":"auto_retry_end","success":true}}),
                )?;
                retry = 0;
            }
            self.record_reply(
                &reply,
                &mut spore_models::Reply::default(),
                "pi_main",
                turn.store,
                events,
            )
            .await?;
            // Never authorize arguments from a truncated assistant reply.
            if reply.truncated {
                return Err(AgentError::IncompleteResponse);
            }
            let mut ids = HashSet::new();
            if reply.tool_calls.iter().any(|c| {
                c.id.is_empty() || !ids.insert(c.id.clone()) || progress.seen.contains(&c.id)
            }) {
                return Err(AgentError::Stopped(
                    "Spore received a duplicate or empty tool call ID.".into(),
                ));
            }
            let assistant = Message::assistant_with_reasoning(
                &reply,
                self.reasoning_trace.load(Ordering::Relaxed),
            );
            turn.store
                .append(json!({"type":"message","message":assistant}))?;
            turn.history.push(assistant.clone());
            view.push(assistant);
            let background_now = *background && self.parallel_compaction_enabled();
            if !background_now && pending.is_some() {
                self.discard_pending_compaction(pending, turn, events)
                    .await?;
            }
            if background_now {
                if context_pi {
                    let request = self.interaction_request(turn.system, &view, &tools, &policy);
                    self.maybe_start_pi_background(
                        pending,
                        &view,
                        view_interaction_start,
                        &request,
                        cancel,
                    );
                } else {
                    self.maybe_start_auto_compaction(
                        turn,
                        events,
                        cancel,
                        &tools,
                        &policy,
                        interaction_start,
                        pending,
                    );
                }
            }
            if reply.tool_calls.is_empty() {
                if self.steering.pending()? {
                    continue;
                }
                if context_pi {
                    if background_now {
                        self.finish_pi_background(
                            turn,
                            &mut view,
                            view_interaction_start,
                            pending,
                            events,
                            cancel,
                            &identity,
                        )
                        .await?;
                    } else {
                        let request = self.interaction_request(turn.system, &view, &tools, &policy);
                        if self.slim_compaction_needed(&request) {
                            self.compact_pi_view(&mut view, turn, events, cancel, &identity)
                                .await?;
                        }
                    }
                } else if background_now {
                    self.finish_background_interaction(
                        turn,
                        &tools,
                        &policy,
                        events,
                        cancel,
                        interaction_start,
                        pending,
                    )
                    .await?;
                } else {
                    self.finish_interaction(turn, &tools, &policy, events, cancel)
                        .await?;
                }
                return Ok(reply.text);
            }
            progress.early = early;
            let before = turn.history.len();
            let mut blocked = None::<String>;
            for call in &reply.tool_calls {
                if let Some(reason) = &blocked {
                    progress.seen.insert(call.id.clone());
                    record_blocked_calls(std::slice::from_ref(call), "", reason, turn)?;
                } else if !tools.contains_key(&call.name) {
                    // Pi returns an error result for unknown tools. Never route
                    // them to an executable host operation.
                    progress.seen.insert(call.id.clone());
                    record_blocked_calls(
                        std::slice::from_ref(call),
                        &call.id,
                        &format!("unknown tool {:?}", call.name),
                        turn,
                    )?;
                } else if let GroupOutcome::Denied { call_id, reason } = self
                    .execute_tool_group(
                        std::slice::from_ref(call),
                        &tools,
                        &mut progress.seen,
                        turn,
                        events,
                        cancel,
                        &mut progress.early,
                    )
                    .await?
                {
                    record_blocked_calls(std::slice::from_ref(call), &call_id, &reason, turn)?;
                    blocked = Some(reason);
                }
            }
            view.extend_from_slice(&turn.history[before..]);
            tools_ran = true;
        }
    }
    fn maybe_start_pi_background(
        &self,
        pending: &mut Option<BackgroundCompaction>,
        view: &[Message],
        view_interaction_start: usize,
        request: &Request,
        cancel: &CancellationToken,
    ) {
        if pending.is_some() || view_interaction_start == 0 {
            return;
        }
        if self.context.is_none() || !self.slim_compaction_needed(request) {
            return;
        }
        let policy = self
            .context
            .as_ref()
            .and_then(|context| context.compaction_policy());
        let keep = policy.map_or(crate::native::pi::KEEP_RECENT_TOKENS, |policy| {
            policy.keep_recent_tokens
        });
        let summary_tokens = policy.map_or(crate::native::pi::SUMMARY_TOKENS, |policy| {
            policy.summary_tokens
        });
        let prefix = view[..view_interaction_start].to_vec();
        let Some(plan) = crate::native::pi::Compaction::prepare_with_limit(
            &prefix,
            keep,
            self.model().output_tokens,
            summary_tokens,
        ) else {
            return;
        };
        *pending = Some(self.start_pi_compaction_plan(prefix, plan, cancel.child_token()));
    }
    fn start_pi_compaction_plan(
        &self,
        prefix: Vec<Message>,
        plan: crate::native::pi::Compaction,
        cancel: CancellationToken,
    ) -> BackgroundCompaction {
        let provider = self
            .provider
            .without_reasoning()
            .unwrap_or_else(|| self.provider.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        let worker_cancel = cancel.clone();
        tokio::spawn(async move {
            let mut usage = Vec::new();
            let result = async {
                let mut summaries = Vec::new();
                for summary in &plan.requests {
                    if worker_cancel.is_cancelled() {
                        return Err(ModelError::Cancelled);
                    }
                    let reply = crate::native::pi::summary_reply(
                        provider.clone(),
                        summary.clone(),
                        worker_cancel.clone(),
                        &mut usage,
                    )
                    .await?;
                    summaries.push(reply.text);
                }
                if worker_cancel.is_cancelled() {
                    return Err(ModelError::Cancelled);
                }
                let compacted = plan.finish(&prefix, &summaries);
                Ok(Some(crate::PreparedCompaction {
                    prefix: compacted,
                    summary: summaries.last().cloned().unwrap_or_default(),
                }))
            }
            .await;
            let _ = tx.send(crate::BackgroundCompactionResult { result, usage });
        });
        BackgroundCompaction::new(rx, cancel)
    }
    #[allow(clippy::too_many_arguments)]
    async fn finish_pi_background(
        &self,
        turn: &mut Turn<'_>,
        view: &mut Vec<Message>,
        view_interaction_start: usize,
        pending: &mut Option<BackgroundCompaction>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        identity: &Value,
    ) -> Result<(), AgentError> {
        let Some(job) = pending.take() else {
            return Ok(());
        };
        let outcome = job.wait().await;
        self.record_summary_usage(turn, events, outcome.usage)
            .await?;
        if cancel.is_cancelled() {
            return Ok(());
        }
        let prepared = match outcome.result {
            Ok(Some(prepared)) => prepared,
            Ok(None) => return Ok(()),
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
        let mut messages = prepared.prefix;
        messages.extend_from_slice(&view[view_interaction_start..]);
        let context_tokens = self.slim_context_tokens(turn.system, &messages);
        let has_header =
            !crate::native::session_state(turn.store.records(), turn.history, identity)
                .0
                .is_empty();
        let mut data = json!({"entries":[{"type":"compaction","messages":messages}]});
        if !has_header {
            data["header"] = json!({"type":"session","implementation":"rust-pi-v1"});
        }
        let mut record = crate::native::session_checkpoint(&data, turn.history, identity)
            .map_err(AgentError::Stopped)?;
        record["context_tokens"] = json!(context_tokens);
        turn.store.append(record)?;
        *view = messages;
        if let Some(context) = &self.context {
            context.reset_compaction_measurement();
        }
        emit(
            events,
            AgentEvent::ContextSize {
                tokens: context_tokens,
            },
        )
        .await?;
        Ok(())
    }
    fn slim_context_tokens(&self, system: &str, messages: &[Message]) -> u64 {
        let tools = self.tools.read().expect("tools").clone();
        let policy = self.policy.read().expect("policy").clone();
        self.interaction_request(system, messages, &tools, &policy)
            .estimated_tokens() as u64
    }
    fn slim_compaction_needed(&self, request: &Request) -> bool {
        self.context
            .as_ref()
            .and_then(|context| context.compaction_policy())
            .map(|policy| policy.should_compact(request))
            .unwrap_or_else(|| {
                // Standalone engine callers without host policy keep their legacy fallback.
                crate::native::pi::should_compact(
                    &request.messages,
                    self.model().context_tokens,
                    crate::native::pi::RESERVE_TOKENS,
                )
            })
    }
    async fn compact_pi_view(
        &self,
        view: &mut Vec<Message>,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        identity: &Value,
    ) -> Result<bool, AgentError> {
        use crate::native::pi;
        let policy = self
            .context
            .as_ref()
            .and_then(|context| context.compaction_policy());
        let keep = policy.map_or(pi::KEEP_RECENT_TOKENS, |policy| policy.keep_recent_tokens);
        let summary_tokens = policy.map_or(pi::SUMMARY_TOKENS, |policy| policy.summary_tokens);
        let Some(plan) = pi::Compaction::prepare_with_limit(
            view,
            keep,
            self.model().output_tokens,
            summary_tokens,
        ) else {
            return Ok(false);
        };
        let mut summaries = Vec::new();
        for request in &plan.requests {
            let mut request = request.clone();
            let mut summary_retried = false;
            let mut attempt = 0;
            let reply = loop {
                match self
                    .stream_reply(request.clone(), events, cancel, "pi_summary", turn.store)
                    .await
                {
                    Ok((reply, _)) => {
                        self.record_reply(
                            &reply,
                            &mut spore_models::Reply::default(),
                            "pi_summary",
                            turn.store,
                            events,
                        )
                        .await?;
                        if !summary_retried
                            && let Some((_, retried)) =
                                pi::summary_retry(&self.provider, &request, &reply)
                        {
                            request = retried;
                            summary_retried = true;
                            continue;
                        }
                        break reply;
                    }
                    Err(AgentError::Model(ref e)) if e.can_retry() && attempt < self.retries => {
                        attempt += 1;
                        tokio::select! {
                            _ = cancel.cancelled() => return Err(AgentError::Stopped("cancelled".into())),
                            _ = tokio::time::sleep(std::time::Duration::from_millis(2_000 * (1u64 << (attempt-1).min(5)))) => {},
                        }
                    }
                    Err(error) => return Err(error),
                }
            };
            pi::validate_summary(&reply)?;
            summaries.push(reply.text);
        }
        if cancel.is_cancelled() {
            return Err(AgentError::Stopped("cancelled".into()));
        }
        let messages = plan.finish(view, &summaries);
        let context_tokens = self.slim_context_tokens(turn.system, &messages);
        let has_header =
            !crate::native::session_state(turn.store.records(), turn.history, identity)
                .0
                .is_empty();
        let mut data = json!({"entries":[{"type":"compaction","messages":messages}]});
        if !has_header {
            data["header"] = json!({"type":"session","implementation":"rust-pi-v1"});
        }
        let mut record = crate::native::session_checkpoint(&data, turn.history, identity)
            .map_err(AgentError::Stopped)?;
        record["context_tokens"] = json!(context_tokens);
        turn.store.append(record)?;
        *view = messages;
        if let Some(context) = &self.context {
            context.reset_compaction_measurement();
        }
        emit(
            events,
            AgentEvent::ContextSize {
                tokens: context_tokens,
            },
        )
        .await?;
        Ok(true)
    }
    async fn run_inner(
        &self,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<String, AgentError> {
        if self.native.source("agent_loop") == crate::native::Source::Pi {
            return self.run_pi(turn, events, cancel).await;
        }
        let current_prompt_id = self.admit_prompt(turn, events).await?;
        let interaction_start = turn.history.len() - 1;
        let mut pending: Option<BackgroundCompaction> = None;
        let result = self
            .run_inner_spore(
                turn,
                events,
                cancel,
                current_prompt_id,
                interaction_start,
                &mut pending,
            )
            .await;
        if result.is_err()
            && let Some(job) = pending.take()
        {
            job.cancel();
            let outcome = job.wait().await;
            let _ = self.record_summary_usage(turn, events, outcome.usage).await;
        }
        result
    }
    async fn run_inner_spore(
        &self,
        turn: &mut Turn<'_>,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        current_prompt_id: u64,
        interaction_start: usize,
        pending: &mut Option<BackgroundCompaction>,
    ) -> Result<String, AgentError> {
        let tools = self.tools.read().expect("tools").clone();
        let policy = self.policy.read().expect("policy").clone();
        let mut progress = ToolProgress {
            seen: turn
                .history
                .iter()
                .flat_map(|m| m.tool_calls.iter().map(|c| c.id.clone()))
                .collect(),
            early: EarlyStarts::new(),
            verification: self.new_verification_tracker(
                turn.system,
                turn.history,
                &tools,
                &policy,
            ),
        };
        let mut continuations = 0usize;
        let mut model_requests = 0usize;
        let mut reminder_sent = false;
        let mut recovered = false;
        let mut background = true;
        let mut mid_turn = true;
        // A mid-turn compaction rewrites the history, so the interaction start
        // no longer marks a background split.
        let mut compacted_mid_turn = false;
        loop {
            if cancel.is_cancelled() {
                return Err(AgentError::Stopped("cancelled".into()));
            }
            model_requests += 1;
            if model_requests > 1 {
                let policy = self.policy.read().expect("policy").clone();
                compacted_mid_turn |= self
                    .compact_mid_turn(
                        None,
                        &mut mid_turn,
                        pending,
                        turn,
                        &tools,
                        &policy,
                        events,
                        cancel,
                    )
                    .await?;
            }
            self.emit_steering(current_prompt_id, turn, events).await?;
            let policy = self.policy.read().expect("policy").clone();
            let info = self.provider.model();
            let parallel = background && self.parallel_compaction_enabled();
            if !parallel && pending.is_some() {
                self.discard_pending_compaction(pending, turn, events)
                    .await?;
            }
            // After a mid-turn compaction, only that pass compacts again.
            let settled = compacted_mid_turn
                && !self
                    .context
                    .as_ref()
                    .is_some_and(|context| context.compaction_requested_now());
            let request =
                self.interaction_request(turn.system, turn.history.as_slice(), &tools, &policy);
            // The summary job shares this request. A second one would copy
            // every message again.
            if parallel
                && !compacted_mid_turn
                && pending.is_none()
                && let Some(context) = &self.context
            {
                *pending = context.start_background_compaction_for_records(
                    request.clone(),
                    turn.store.records(),
                    interaction_start,
                    cancel.child_token(),
                    events.clone(),
                );
            }
            let request = if parallel || settled {
                request
            } else {
                self.prepare_request(request, turn, events, cancel).await?
            };
            request.check_budget(&info)?;
            if !parallel && !settled {
                self.commit_context(&request, turn, events, cancel).await?;
            }
            let mut view = match &self.context {
                Some(context) => context.model_view(request.clone())?,
                None => request.clone(),
            };
            if !reminder_sent
                && progress
                    .verification
                    .successful_check_request()
                    .is_some_and(|check_request| {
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
                    pending,
                    &mut recovered,
                )
                .await?;
            if recovered {
                background = false;
            }
            let assistant = Message::assistant_with_reasoning(
                &reply,
                self.reasoning_trace.load(Ordering::Relaxed),
            );
            turn.store
                .append(json!({"type":"message","message":assistant}))?;
            turn.history.push(assistant);
            Self::record_truncation(turn, &reply, continuations, exhausted)?;
            let parallel = background && self.parallel_compaction_enabled();
            if !parallel && pending.is_some() {
                self.discard_pending_compaction(pending, turn, events)
                    .await?;
            }
            if parallel && !compacted_mid_turn {
                self.maybe_start_auto_compaction(
                    turn,
                    events,
                    cancel,
                    &tools,
                    &policy,
                    interaction_start,
                    pending,
                );
            }
            if reply.tool_calls.is_empty() {
                if self.steering.pending()? && !reply.truncated {
                    continue;
                }
                if exhausted || reply.truncated {
                    return Err(AgentError::IncompleteResponse);
                }
                if parallel && !compacted_mid_turn {
                    self.finish_background_interaction(
                        turn,
                        &tools,
                        &policy,
                        events,
                        cancel,
                        interaction_start,
                        pending,
                    )
                    .await?;
                } else {
                    self.finish_interaction(turn, &tools, &policy, events, cancel)
                        .await?;
                }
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

/// The tools that run the calls of one reply.
struct ToolRun<'a> {
    tools: &'a BTreeMap<String, Arc<dyn Tool>>,
    model_requests: usize,
}

/// State that persists across the tool calls of one interaction.
struct ToolProgress {
    seen: HashSet<String>,
    early: EarlyStarts,
    verification: VerificationTracker,
}

const MAX_VERIFICATION_RECORDS: usize = 32;
const MAX_COVERAGE_LABELS: usize = 8;
const MAX_LABEL_CHARS: usize = 64;
const MAX_TOOL_ID_CHARS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StateDimension {
    Source,
    Input,
    Dependency,
    Configuration,
    Environment,
}

impl StateDimension {
    const ALL: [Self; 5] = [
        Self::Source,
        Self::Input,
        Self::Dependency,
        Self::Configuration,
        Self::Environment,
    ];

    fn index(self) -> usize {
        match self {
            Self::Source => 0,
            Self::Input => 1,
            Self::Dependency => 2,
            Self::Configuration => 3,
            Self::Environment => 4,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Input => "input",
            Self::Dependency => "dependency",
            Self::Configuration => "configuration",
            Self::Environment => "environment",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VerificationStatus {
    Passed,
    Failed,
    Incomplete,
    Cancelled,
    Denied,
    Interrupted,
    Unknown,
}

impl VerificationStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Incomplete => "incomplete",
            Self::Cancelled => "cancelled",
            Self::Denied => "denied",
            Self::Interrupted => "interrupted",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct VerificationCoverage {
    labels: Vec<String>,
    complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Invalidation {
    dimensions: Vec<StateDimension>,
    reason: String,
}

#[derive(Clone, Debug)]
struct VerificationRecord {
    tool_id: String,
    tool_name: String,
    command_sha256: String,
    state_sha256: Option<String>,
    snapshot: [Option<String>; 5],
    status: VerificationStatus,
    coverage: VerificationCoverage,
    model_requests: usize,
    invalidation: Option<Invalidation>,
}

impl VerificationRecord {
    fn complete_pass(&self) -> bool {
        self.status == VerificationStatus::Passed
            && self.coverage.complete
            && self.state_sha256.is_some()
            && self.invalidation.is_none()
    }

    fn evidence_event(
        &self,
        applicability: &str,
        prior_applicable: bool,
        prior_status: Option<String>,
        reason: Option<String>,
    ) -> AgentEvent {
        AgentEvent::VerificationEvidence {
            id: self.tool_id.clone(),
            tool: self.tool_name.clone(),
            command_sha256: self.command_sha256.clone(),
            state_sha256: self.state_sha256.clone(),
            status: self.status.as_str().to_string(),
            coverage: self.coverage.labels.clone(),
            coverage_complete: self.coverage.complete,
            applicability: applicability.to_string(),
            prior_applicable,
            prior_status,
            invalidated_by: self.invalidation.as_ref().map(|invalidation| {
                invalidation
                    .dimensions
                    .iter()
                    .map(|dimension| dimension.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            }),
            reason,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum VerificationLookup {
    Current {
        status: VerificationStatus,
        state_sha256: String,
    },
    Stale {
        reason: String,
    },
    Unknown(String),
    None,
}

#[derive(Clone, Debug)]
struct VerificationTracker {
    signatures: [Option<String>; 5],
    snapshot: [Option<String>; 5],
    unknown: Option<String>,
    records: Vec<VerificationRecord>,
    dropped: u64,
    mutated: bool,
}

impl VerificationTracker {
    fn new(signatures: [Option<String>; 5]) -> Self {
        let mut stored = [None, None, None, None, None];
        let mut snapshot = [None, None, None, None, None];
        let mut unknown = None;
        for dimension in StateDimension::ALL {
            let index = dimension.index();
            if let Some(signature) = signatures[index].as_deref() {
                let hashed = sha256_hex(signature.as_bytes());
                stored[index] = Some(hashed.clone());
                snapshot[index] = Some(sha256_hex(
                    format!("{}:{}", dimension.as_str(), hashed).as_bytes(),
                ));
            } else {
                unknown.get_or_insert_with(|| "missing state fingerprint".to_string());
            }
        }
        Self {
            signatures: stored,
            snapshot,
            unknown,
            records: Vec::new(),
            dropped: 0,
            mutated: false,
        }
    }

    fn current_state_sha(&self) -> Option<String> {
        if self.unknown.is_some() {
            return None;
        }
        let mut bytes = b"spore-verification-state-v1\0".to_vec();
        for dimension in StateDimension::ALL {
            let value = self.snapshot[dimension.index()].as_deref()?;
            bytes.extend_from_slice(dimension.as_str().as_bytes());
            bytes.push(0);
            bytes.extend_from_slice(value.as_bytes());
            bytes.push(0);
        }
        Some(sha256_hex(&bytes))
    }

    fn sync_dimension_signature(
        &mut self,
        dimension: StateDimension,
        signature: &str,
    ) -> Vec<AgentEvent> {
        let hashed = sha256_hex(signature.as_bytes());
        let index = dimension.index();
        if self.signatures[index].as_deref() == Some(hashed.as_str()) {
            return Vec::new();
        }
        let had_signature = self.signatures[index].replace(hashed.clone()).is_some();
        if !had_signature && self.snapshot[index].is_none() {
            self.snapshot[index] = Some(sha256_hex(
                format!("{}:{}", dimension.as_str(), hashed).as_bytes(),
            ));
            if self.snapshot.iter().all(Option::is_some) {
                self.unknown = None;
            }
            return self.invalidate_records();
        }
        self.record_dimension_change(&[dimension], &hashed, "host-state-changed")
    }

    fn observe_mutation(&mut self, call: &ToolCall, outcome: &'static str) -> Vec<AgentEvent> {
        self.mutated = true;
        let dimensions = mutation_dimensions(call);
        let token = sha256_hex(
            format!(
                "{}:{}",
                verification_command_sha(call),
                sha256_hex(call.id.as_bytes())
            )
            .as_bytes(),
        );
        self.record_dimension_change(&dimensions, &token, outcome)
    }

    fn record_dimension_change(
        &mut self,
        dimensions: &[StateDimension],
        token: &str,
        outcome: &str,
    ) -> Vec<AgentEvent> {
        let mut seen = Vec::new();
        for &dimension in dimensions {
            if seen.contains(&dimension) {
                continue;
            }
            seen.push(dimension);
            let index = dimension.index();
            if let Some(previous) = self.snapshot[index].clone() {
                let value = format!(
                    "{}:{previous}:{token}:{outcome}",
                    dimension.as_str()
                );
                self.snapshot[index] = Some(sha256_hex(value.as_bytes()));
            }
        }
        self.invalidate_records()
    }

    fn invalidate_records(&mut self) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        for record in &mut self.records {
            if record.state_sha256.is_none() || record.invalidation.is_some() {
                continue;
            }
            let changed: Vec<StateDimension> = StateDimension::ALL
                .iter()
                .copied()
                .filter(|dimension| {
                    record.snapshot[dimension.index()] != self.snapshot[dimension.index()]
                })
                .collect();
            if changed.is_empty() {
                continue;
            }
            let reason = invalidation_reason(&changed);
            record.invalidation = Some(Invalidation {
                dimensions: changed,
                reason: reason.clone(),
            });
            events.push(record.evidence_event("stale", false, None, Some(reason)));
        }
        events
    }

    fn lookup(&self, command_sha256: &str) -> VerificationLookup {
        if let Some(reason) = &self.unknown {
            return VerificationLookup::Unknown(reason.clone());
        }
        let current = self.current_state_sha();
        if let Some(record) = self
            .records
            .iter()
            .rev()
            .find(|record| record.command_sha256 == command_sha256)
        {
            let Some(state) = record.state_sha256.as_deref() else {
                return VerificationLookup::Unknown("missing state fingerprint".to_string());
            };
            if !valid_sha256(state) || record.snapshot.iter().any(Option::is_none) {
                return VerificationLookup::Unknown("invalid state fingerprint".to_string());
            }
            if let Some(invalidation) = &record.invalidation {
                return VerificationLookup::Stale {
                    reason: invalidation.reason.clone(),
                };
            }
            if record.state_sha256 == current && record.snapshot == self.snapshot {
                return VerificationLookup::Current {
                    status: record.status,
                    state_sha256: state.to_string(),
                };
            }
            return VerificationLookup::Stale {
                reason: "state differs from tested state".to_string(),
            };
        }
        if self.dropped > 0 {
            return VerificationLookup::Unknown("verification record limit".to_string());
        }
        VerificationLookup::None
    }

    fn observe_test(
        &mut self,
        call: &ToolCall,
        message: Option<&Message>,
        missing: Option<VerificationStatus>,
        model_requests: usize,
    ) -> Vec<AgentEvent> {
        let (status, coverage) = match message {
            Some(message) => classify_test_message(call, &message.text, message.is_error),
            None => {
                let status = missing.unwrap_or(VerificationStatus::Unknown);
                (status, classify_test_not_run(call, status))
            }
        };
        let coverage = bound_coverage(coverage);
        let command_sha256 = verification_command_sha(call);
        let prior = self.lookup(&command_sha256);
        let (prior_applicable, prior_status, reason) = match prior {
            VerificationLookup::Current { status, .. } => {
                (true, Some(status.as_str().to_string()), None)
            }
            VerificationLookup::Stale { reason } => (false, None, Some(reason)),
            VerificationLookup::Unknown(reason) => (false, None, Some(reason)),
            VerificationLookup::None => (false, None, None),
        };
        let state_sha256 = self.current_state_sha();
        let applicability = if state_sha256.is_some() {
            "current"
        } else {
            "unknown"
        };
        let record = VerificationRecord {
            tool_id: bounded_chars(&call.id, MAX_TOOL_ID_CHARS),
            tool_name: bounded_chars(&call.name, MAX_LABEL_CHARS),
            command_sha256,
            state_sha256,
            snapshot: self.snapshot.clone(),
            status,
            coverage,
            model_requests,
            invalidation: None,
        };
        let event = record.evidence_event(
            applicability,
            prior_applicable,
            prior_status,
            reason,
        );
        self.records.push(record);
        while self.records.len() > MAX_VERIFICATION_RECORDS {
            self.records.remove(0);
            self.dropped = self.dropped.saturating_add(1);
        }
        vec![event]
    }

    fn successful_check_request(&self) -> Option<usize> {
        if !self.mutated {
            return None;
        }
        let state = self.current_state_sha()?;
        self.records
            .iter()
            .rev()
            .find(|record| {
                record.complete_pass()
                    && record.state_sha256.as_deref() == Some(state.as_str())
                    && record.snapshot == self.snapshot
            })
            .map(|record| record.model_requests)
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn bounded_chars(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

fn bound_coverage(mut coverage: VerificationCoverage) -> VerificationCoverage {
    if coverage.labels.len() > MAX_COVERAGE_LABELS {
        coverage.labels.truncate(MAX_COVERAGE_LABELS);
        coverage.complete = false;
    }
    for label in &mut coverage.labels {
        *label = bounded_chars(label, MAX_LABEL_CHARS);
    }
    coverage
}

fn invalidation_reason(dimensions: &[StateDimension]) -> String {
    let names = dimensions
        .iter()
        .map(|dimension| dimension.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!("{names} changed after verification")
}

fn canonical_json(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Null => out.push(b'n'),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(number) => {
            out.push(b'#');
            out.extend_from_slice(number.to_string().as_bytes());
        }
        Value::String(text) => {
            out.push(b'$');
            out.extend_from_slice(&(text.len() as u64).to_le_bytes());
            out.extend_from_slice(text.as_bytes());
        }
        Value::Array(items) => {
            out.push(b'[');
            out.extend_from_slice(&(items.len() as u64).to_le_bytes());
            for item in items {
                canonical_json(item, out);
            }
        }
        Value::Object(map) => {
            out.push(b'{');
            out.extend_from_slice(&(map.len() as u64).to_le_bytes());
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for key in keys {
                out.extend_from_slice(&(key.len() as u64).to_le_bytes());
                out.extend_from_slice(key.as_bytes());
                canonical_json(&map[key.as_str()], out);
            }
        }
    }
}

fn verification_command_sha(call: &ToolCall) -> String {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(call.name.as_bytes());
    bytes.push(0);
    canonical_json(&call.arguments, &mut bytes);
    sha256_hex(&bytes)
}

fn mutation_dimensions(call: &ToolCall) -> Vec<StateDimension> {
    let mut paths = Vec::new();
    if let Some(path) = call.arguments.get("path").and_then(Value::as_str) {
        paths.push(path.to_string());
    }
    if let Some(files) = call.arguments.get("files").and_then(Value::as_array) {
        for file in files {
            if let Some(path) = file.get("path").and_then(Value::as_str) {
                paths.push(path.to_string());
            }
        }
    }
    if paths.is_empty() {
        return vec![StateDimension::Source];
    }
    let mut dimensions = Vec::new();
    for path in paths {
        let dimension = classify_mutation_path(&path);
        if !dimensions.contains(&dimension) {
            dimensions.push(dimension);
        }
    }
    dimensions
}

fn classify_mutation_path(path: &str) -> StateDimension {
    let normalized = path.replace('\\', "/").to_ascii_lowercase();
    let file = normalized.rsplit('/').next().unwrap_or(&normalized);
    const DEPENDENCIES: &[&str] = &[
        "cargo.toml",
        "cargo.lock",
        "package.json",
        "package-lock.json",
        "yarn.lock",
        "pnpm-lock.yaml",
        "requirements.txt",
        "pyproject.toml",
        "poetry.lock",
        "go.mod",
        "go.sum",
        "gemfile",
        "gemfile.lock",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "composer.json",
        "composer.lock",
    ];
    if DEPENDENCIES.contains(&file) || file.starts_with("requirements-") {
        return StateDimension::Dependency;
    }
    if normalized.contains("/fixtures/")
        || normalized.contains("/inputs/")
        || normalized.contains("/testdata/")
        || file.contains("fixture")
        || file.starts_with("input.")
        || file == "input"
    {
        return StateDimension::Input;
    }
    let extension = file.rsplit_once('.').map(|(_, extension)| extension);
    if file.starts_with('.')
        || file.contains("config")
        || file.contains("settings")
        || matches!(extension, Some("cfg" | "conf" | "ini" | "env" | "yaml" | "yml"))
    {
        return StateDimension::Configuration;
    }
    StateDimension::Source
}

fn verification_backend_label(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|character| {
            character.is_ascii_alphanumeric() || *character == '-' || *character == '_'
        })
        .take(32)
        .collect::<String>()
        .to_ascii_lowercase();
    if matches!(cleaned.as_str(), "none" | "bubblewrap" | "docker" | "podman" | "all") {
        format!("backend:{cleaned}")
    } else {
        format!("backend-sha256:{}", &sha256_hex(raw.as_bytes())[..16])
    }
}

fn push_backend_values(value: &str, all: &mut bool, labels: &mut Vec<String>) {
    for item in value.split(',') {
        if item == "all" {
            *all = true;
        }
        labels.push(verification_backend_label(item));
    }
}

fn command_coverage(command: &str) -> VerificationCoverage {
    let tokens: Vec<&str> = command.split_whitespace().collect();
    let mut labels = Vec::new();
    let mut subset = false;
    let mut all = false;
    let mut index = 0usize;
    while index < tokens.len() {
        let token = tokens[index];
        if token == "--all-backends" {
            all = true;
            labels.push("backend:all".to_string());
        } else if token == "--backend" || token == "--backends" {
            subset = true;
            if let Some(value) = tokens.get(index + 1) {
                push_backend_values(value, &mut all, &mut labels);
                index += 1;
            } else {
                labels.push("backend:missing".to_string());
            }
        } else if let Some(value) = token.strip_prefix("--backend=") {
            subset = true;
            push_backend_values(value, &mut all, &mut labels);
        } else if let Some(value) = token
            .strip_prefix("SPORE_BACKEND=")
            .or_else(|| token.strip_prefix("SPORE_BACKENDS="))
            .or_else(|| token.strip_prefix("SPORE_AGENT_BACKEND="))
        {
            subset = true;
            push_backend_values(value, &mut all, &mut labels);
        }
        index += 1;
    }
    labels.sort();
    labels.dedup();
    if labels.is_empty() {
        VerificationCoverage {
            labels: vec!["command".to_string()],
            complete: true,
        }
    } else {
        VerificationCoverage {
            complete: all && !subset,
            labels,
        }
    }
}

fn incomplete_test_marker(text: &str) -> Option<&'static str> {
    if text.contains("[tool result truncated]") || text.contains("result truncated") {
        return Some("incomplete:tool-output-truncated");
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("output truncated") || lower.contains("truncated: true") {
        return Some("incomplete:tool-output-truncated");
    }
    for (phrase, marker) in [
        ("tests incomplete", "incomplete:tests-incomplete"),
        ("tests skipped", "incomplete:tests-skipped"),
        ("incomplete result", "incomplete:result"),
        ("partial results", "incomplete:partial-results"),
        ("not all tests", "incomplete:not-all-tests"),
        ("skipped backends", "incomplete:skipped-backends"),
        ("verification incomplete", "incomplete:verification"),
    ] {
        if lower.contains(phrase) {
            return Some(marker);
        }
    }
    None
}

fn classify_test_message(
    call: &ToolCall,
    text: &str,
    is_error: bool,
) -> (VerificationStatus, VerificationCoverage) {
    let command = call
        .arguments
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut coverage = command_coverage(command);
    if is_error {
        coverage.complete = false;
        let lower = text.to_ascii_lowercase();
        let status = if lower.contains("cancel") || lower.contains("operation cancelled") {
            VerificationStatus::Cancelled
        } else if lower.contains("not executed")
            && (lower.contains("denied") || lower.contains("approval") || lower.contains("skipped"))
        {
            VerificationStatus::Denied
        } else if lower.contains("interrupt") {
            VerificationStatus::Interrupted
        } else {
            VerificationStatus::Failed
        };
        return (status, coverage);
    }
    if let Some(marker) = incomplete_test_marker(text) {
        coverage.labels.push(marker.to_string());
        coverage.complete = false;
        return (VerificationStatus::Incomplete, coverage);
    }
    (VerificationStatus::Passed, coverage)
}

fn classify_test_not_run(
    call: &ToolCall,
    status: VerificationStatus,
) -> VerificationCoverage {
    let command = call
        .arguments
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut coverage = command_coverage(command);
    coverage.complete = false;
    coverage.labels.push(format!("status:{}", status.as_str()));
    coverage
}

fn mutation_outcome(
    call: &ToolCall,
    message: Option<&Message>,
    missing: Option<VerificationStatus>,
) -> &'static str {
    if let Some(message) = message {
        if !message.is_error {
            return "success";
        }
        let lower = message.text.to_ascii_lowercase();
        if lower.contains("cancel") {
            return "cancelled";
        }
        if lower.contains("not executed") || lower.contains("denied") {
            return "denied";
        }
        if lower.contains("interrupt") {
            return "interrupted";
        }
        if call.name == "edit" && call.arguments.get("files").is_some() {
            return "partial";
        }
        return "failed";
    }
    missing.map_or("unknown", VerificationStatus::as_str)
}

fn observe_tool_group(
    tracker: &mut VerificationTracker,
    calls: &[ToolCall],
    new_messages: &[Message],
    model_requests: usize,
    missing: Option<VerificationStatus>,
) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    for call in calls {
        let message = new_messages
            .iter()
            .find(|message| message.tool_call_id.as_deref() == Some(call.id.as_str()));
        if matches!(call.name.as_str(), "edit" | "write") {
            let outcome = mutation_outcome(call, message, missing);
            events.extend(tracker.observe_mutation(call, outcome));
        }
        if is_test_check(call) {
            events.extend(tracker.observe_test(call, message, missing, model_requests));
        }
    }
    events
}

fn observe_unexecuted_mutations(
    tracker: &mut VerificationTracker,
    calls: &[ToolCall],
    status: VerificationStatus,
) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    for call in calls {
        if matches!(call.name.as_str(), "edit" | "write") {
            events.extend(tracker.observe_mutation(call, status.as_str()));
        }
    }
    events
}

fn interrupted_status(error: &AgentError, cancel: &CancellationToken) -> VerificationStatus {
    if matches!(
        error,
        AgentError::Execution(ExecutionError::Denied(_))
    ) {
        VerificationStatus::Denied
    } else if matches!(error, AgentError::Execution(ExecutionError::Cancelled))
        || cancel.is_cancelled()
        || error.to_string().contains("cancelled")
    {
        VerificationStatus::Cancelled
    } else {
        VerificationStatus::Interrupted
    }
}

fn verification_input_signature(history: &[Message]) -> String {
    let mut bytes = Vec::new();
    for message in history {
        if message.role != "user" {
            continue;
        }
        bytes.extend_from_slice(&(message.text.len() as u64).to_le_bytes());
        bytes.extend_from_slice(message.text.as_bytes());
        bytes.extend_from_slice(&(message.images.len() as u64).to_le_bytes());
    }
    sha256_hex(&bytes)
}

fn verification_policy_signature(
    system: &str,
    tools: &BTreeMap<String, Arc<dyn Tool>>,
    policy: &ToolPolicy,
    profile: Option<&str>,
    agent_backend: Option<&str>,
) -> String {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(system.as_bytes());
    bytes.extend_from_slice(format!("\0{:?}\0{:?}", policy.mode(), policy.permission_mode()).as_bytes());
    bytes.extend_from_slice(profile.unwrap_or("").as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(agent_backend.unwrap_or("").as_bytes());
    for (name, tool) in tools {
        bytes.push(0);
        bytes.extend_from_slice(name.as_bytes());
        bytes.push(u8::from(policy.enabled(name)));
        bytes.push(u8::from(tool.exposed()));
        bytes.push(u8::from(tool.read_only()));
    }
    sha256_hex(&bytes)
}

fn verification_environment_signature(
    environment: &dyn ExecutionEnvironment,
    model: &spore_models::ModelInfo,
) -> String {
    let isolation = serde_json::to_vec(&environment.isolation()).expect("serializable isolation");
    let model = serde_json::to_vec(model).expect("serializable model");
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&(isolation.len() as u64).to_le_bytes());
    bytes.extend_from_slice(&isolation);
    bytes.extend_from_slice(&model);
    sha256_hex(&bytes)
}

impl Agent {
    fn new_verification_tracker(
        &self,
        system: &str,
        history: &[Message],
        tools: &BTreeMap<String, Arc<dyn Tool>>,
        policy: &ToolPolicy,
    ) -> VerificationTracker {
        let model = self.provider.model();
        VerificationTracker::new([
            Some("initial-source".to_string()),
            Some(verification_input_signature(history)),
            Some("initial-dependency".to_string()),
            Some(verification_policy_signature(
                system,
                tools,
                policy,
                self.profile.as_deref(),
                self.agent_backend.as_deref(),
            )),
            Some(verification_environment_signature(
                self.environment.as_ref(),
                &model,
            )),
        ])
    }

    fn sync_verification_tracker(
        &self,
        tracker: &mut VerificationTracker,
        system: &str,
        history: &[Message],
        tools: &BTreeMap<String, Arc<dyn Tool>>,
        policy: &ToolPolicy,
    ) -> Vec<AgentEvent> {
        let model = self.provider.model();
        let mut events = tracker.sync_dimension_signature(
            StateDimension::Input,
            &verification_input_signature(history),
        );
        events.extend(tracker.sync_dimension_signature(
            StateDimension::Configuration,
            &verification_policy_signature(
                system,
                tools,
                policy,
                self.profile.as_deref(),
                self.agent_backend.as_deref(),
            ),
        ));
        events.extend(tracker.sync_dimension_signature(
            StateDimension::Environment,
            &verification_environment_signature(self.environment.as_ref(), &model),
        ));
        events
    }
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
    let mut paged = records
        .first()
        .is_some_and(|r| r["page_context_version"] == 1);
    let mut total = 0usize;
    for record in records {
        if record["type"] == "context_checkpoint" {
            paged = true;
        }
        if crate::journal::kind(record) == Some("message")
            && crate::journal::role(record) == Some("user")
        {
            total += 1;
        }
    }
    AgentEvent::PromptSaved {
        prompt_id: records.len() as u64,
        total,
        archived: paged.then_some(false),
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
    use spore_models::ToolDefinition;

    fn verification_tracker() -> VerificationTracker {
        VerificationTracker::new([
            Some("source-fixture".to_string()),
            Some("input-fixture".to_string()),
            Some("dependency-fixture".to_string()),
            Some("configuration-fixture".to_string()),
            Some("environment-fixture".to_string()),
        ])
    }

    fn bash_call(id: &str, command: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: "bash".to_string(),
            arguments: json!({"command": command}),
        }
    }

    #[test]
    fn identical_command_and_known_state_exposes_prior_result() {
        let mut tracker = verification_tracker();
        let first = bash_call("check-1", "cargo test -p spore-agent");
        let first_events = tracker.observe_test(
            &first,
            Some(&Message::tool("check-1", "status: ok", false)),
            None,
            1,
        );
        assert!(matches!(
            first_events.as_slice(),
            [AgentEvent::VerificationEvidence {
                applicability,
                prior_applicable: false,
                ..
            }] if applicability == "current"
        ));

        let second = bash_call("check-2", "cargo test -p spore-agent");
        let second_events = tracker.observe_test(
            &second,
            Some(&Message::tool("check-2", "status: ok", false)),
            None,
            2,
        );
        assert!(matches!(
            second_events.as_slice(),
            [AgentEvent::VerificationEvidence {
                status,
                applicability,
                prior_applicable: true,
                prior_status: Some(prior),
                ..
            }] if status == "passed"
                && applicability == "current"
                && prior == "passed"
        ));
        assert!(matches!(
            tracker.lookup(&verification_command_sha(&first)),
            VerificationLookup::Current {
                status: VerificationStatus::Passed,
                ..
            }
        ));
    }

    #[test]
    fn each_state_dimension_invalidates_prior_verification() {
        for dimension in StateDimension::ALL {
            let mut tracker = verification_tracker();
            let check = bash_call("check", "cargo test");
            tracker.observe_test(
                &check,
                Some(&Message::tool("check", "status: ok", false)),
                None,
                1,
            );
            let before = tracker.snapshot.clone();
            let events = tracker.record_dimension_change(
                &[dimension],
                "changed-state-token",
                "changed",
            );
            assert!(matches!(
                tracker.lookup(&verification_command_sha(&check)),
                VerificationLookup::Stale { reason }
                    if reason.contains(dimension.as_str())
                        && reason.contains("changed after verification")
            ),
            "{}",
            dimension.as_str());
            for other in StateDimension::ALL {
                let index = other.index();
                if other == dimension {
                    assert_ne!(tracker.snapshot[index], before[index]);
                } else {
                    assert_eq!(tracker.snapshot[index], before[index]);
                }
            }
            assert!(events.iter().any(|event| matches!(
                event,
                AgentEvent::VerificationEvidence {
                    applicability,
                    invalidated_by,
                    reason,
                    ..
                } if applicability == "stale"
                    && invalidated_by.as_deref() == Some(dimension.as_str())
                    && reason.as_deref().is_some_and(|value| value.contains(dimension.as_str()))
            )), "{}", dimension.as_str());
        }
    }

    #[test]
    fn failed_denied_partial_cancelled_and_interrupted_mutations_invalidate() {
        for outcome in ["failed", "denied", "partial", "cancelled", "interrupted"] {
            let mut tracker = verification_tracker();
            let check = bash_call("check", "pytest -q");
            tracker.observe_test(
                &check,
                Some(&Message::tool("check", "status: ok", false)),
                None,
                1,
            );
            let edit = ToolCall {
                id: "edit".to_string(),
                name: "edit".to_string(),
                arguments: json!({"path":"src/lib.rs","old_text":"old","new_text":"new"}),
            };
            let events = tracker.observe_mutation(&edit, outcome);
            assert!(tracker.mutated);
            assert!(matches!(
                tracker.lookup(&verification_command_sha(&check)),
                VerificationLookup::Stale { reason } if reason.contains("source changed")
            ), "{outcome}");
            assert!(events.iter().any(|event| matches!(
                event,
                AgentEvent::VerificationEvidence { applicability, .. } if applicability == "stale"
            )));
        }
    }

    #[test]
    fn failures_cancellation_incomplete_and_backend_subset_are_distinct() {
        let failed = bash_call("failed", "pytest -q");
        let (status, coverage) =
            classify_test_message(&failed, "pytest failed", true);
        assert_eq!(status, VerificationStatus::Failed);
        assert!(!coverage.complete);

        let cancelled = bash_call("cancelled", "cargo test");
        let (status, coverage) =
            classify_test_message(&cancelled, "operation cancelled", true);
        assert_eq!(status, VerificationStatus::Cancelled);
        assert!(!coverage.complete);

        let denied = bash_call("denied", "cargo test");
        let (status, coverage) = classify_test_message(
            &denied,
            "tool test not executed: execution denied: fixture",
            true,
        );
        assert_eq!(status, VerificationStatus::Denied);
        assert!(!coverage.complete);

        let incomplete = bash_call("incomplete", "cargo test");
        let (status, coverage) =
            classify_test_message(&incomplete, "Tests incomplete: 3 of 10", false);
        assert_eq!(status, VerificationStatus::Incomplete);
        assert!(!coverage.complete);
        assert!(coverage
            .labels
            .iter()
            .any(|label| label.starts_with("incomplete:")));

        let subset = bash_call("subset", "cargo test --backend bubblewrap");
        let (status, coverage) =
            classify_test_message(&subset, "status: ok", false);
        assert_eq!(status, VerificationStatus::Passed);
        assert!(!coverage.complete);
        assert!(coverage.labels.contains(&"backend:bubblewrap".to_string()));
        let mut tracker = verification_tracker();
        tracker.observe_test(
            &subset,
            Some(&Message::tool("subset", "status: ok", false)),
            None,
            1,
        );
        assert!(tracker.successful_check_request().is_none());
        let all_backends = bash_call("all", "cargo test --all-backends");
        let (status, coverage) =
            classify_test_message(&all_backends, "status: ok", false);
        assert_eq!(status, VerificationStatus::Passed);
        assert!(coverage.complete);
        let multiple = bash_call("multi", "cargo test --backends bubblewrap,docker");
        let (status, coverage) =
            classify_test_message(&multiple, "status: ok", false);
        assert_eq!(status, VerificationStatus::Passed);
        assert!(!coverage.complete);
        assert!(coverage.labels.contains(&"backend:bubblewrap".to_string()));
        assert!(coverage.labels.contains(&"backend:docker".to_string()));
    }

    #[test]
    fn missing_and_legacy_state_never_claim_applicability() {
        let mut missing = VerificationTracker::new([
            None,
            Some("input-fixture".to_string()),
            Some("dependency-fixture".to_string()),
            Some("configuration-fixture".to_string()),
            Some("environment-fixture".to_string()),
        ]);
        let check = bash_call("check", "cargo test");
        let events = missing.observe_test(
            &check,
            Some(&Message::tool("check", "status: ok", false)),
            None,
            1,
        );
        assert!(matches!(
            events.as_slice(),
            [AgentEvent::VerificationEvidence {
                state_sha256: None,
                applicability,
                prior_applicable: false,
                ..
            }] if applicability == "unknown"
        ));
        assert!(matches!(
            missing.lookup(&verification_command_sha(&check)),
            VerificationLookup::Unknown(reason) if reason.contains("missing state fingerprint")
        ));

        let mut legacy = verification_tracker();
        legacy.records.push(VerificationRecord {
            tool_id: "old-check".to_string(),
            tool_name: "bash".to_string(),
            command_sha256: verification_command_sha(&check),
            state_sha256: None,
            snapshot: [None, None, None, None, None],
            status: VerificationStatus::Passed,
            coverage: VerificationCoverage {
                labels: vec!["command".to_string()],
                complete: true,
            },
            model_requests: 1,
            invalidation: None,
        });
        assert!(matches!(
            legacy.lookup(&verification_command_sha(&check)),
            VerificationLookup::Unknown(reason) if reason.contains("missing state fingerprint")
        ));
        legacy.records.push(VerificationRecord {
            tool_id: "old-check".to_string(),
            tool_name: "bash".to_string(),
            command_sha256: verification_command_sha(&check),
            state_sha256: Some("old-fingerprint".to_string()),
            snapshot: [None, None, None, None, None],
            status: VerificationStatus::Passed,
            coverage: VerificationCoverage {
                labels: vec!["command".to_string()],
                complete: true,
            },
            model_requests: 1,
            invalidation: None,
        });
        assert!(matches!(
            legacy.lookup(&verification_command_sha(&check)),
            VerificationLookup::Unknown(reason) if reason.contains("invalid state fingerprint")
        ));
    }

    #[test]
    fn retained_verification_metadata_is_bounded() {
        let mut tracker = verification_tracker();
        let mut oldest = String::new();
        let mut last_events = Vec::new();
        for index in 0..(MAX_VERIFICATION_RECORDS + 8) {
            let id = format!("id-{index}-{}", "x".repeat(300));
            let backends = (0..12)
                .map(|backend| format!("--backend backend-{index}-{backend}"))
                .collect::<Vec<_>>()
                .join(" ");
            let command = format!("cargo test {backends}");
            let call = bash_call(&id, &command);
            if index == 0 {
                oldest = verification_command_sha(&call);
            }
            last_events = tracker.observe_test(
                &call,
                Some(&Message::tool(&id, "status: ok", false)),
                None,
                index,
            );
        }
        assert_eq!(tracker.records.len(), MAX_VERIFICATION_RECORDS);
        assert_eq!(tracker.dropped, 8);
        assert!(matches!(
            tracker.lookup(&oldest),
            VerificationLookup::Unknown(reason) if reason.contains("record limit")
        ));
        match last_events.as_slice() {
            [AgentEvent::VerificationEvidence {
                id,
                coverage,
                coverage_complete,
                command_sha256,
                state_sha256,
                ..
            }] => {
                assert!(id.chars().count() <= MAX_TOOL_ID_CHARS);
                assert!(coverage.len() <= MAX_COVERAGE_LABELS);
                assert!(coverage.iter().all(|label| label.chars().count() <= MAX_LABEL_CHARS));
                assert!(!coverage_complete);
                assert_eq!(command_sha256.len(), 64);
                assert_eq!(state_sha256.as_deref().map(str::len), Some(64));
            }
            other => panic!("unexpected event: {other:?}"),
        }
        for record in &tracker.records {
            assert!(record.tool_id.chars().count() <= MAX_TOOL_ID_CHARS);
            assert!(record.command_sha256.len() == 64);
            assert!(record
                .state_sha256
                .as_deref()
                .is_none_or(|value| value.len() == 64));
        }
    }

    struct PromptTool {
        name: &'static str,
        snippet: Option<&'static str>,
        read_only: bool,
        exposed: bool,
        parameters: Value,
    }

    #[async_trait::async_trait]
    impl Tool for PromptTool {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: self.name.into(),
                description: "First sentence. Full schema details stay in the declaration.".into(),
                parameters: self.parameters.clone(),
            }
        }
        fn prompt_snippet(&self) -> Option<&'static str> {
            self.snippet
        }
        fn read_only(&self) -> bool {
            self.read_only
        }
        fn exposed(&self) -> bool {
            self.exposed
        }
        async fn execute(
            &self,
            _: Value,
            _: &dyn ExecutionEnvironment,
            _: CancellationToken,
        ) -> Result<String, ExecutionError> {
            unreachable!("prompt fixtures do not execute")
        }
    }

    #[test]
    fn explicit_prompt_snippets_preserve_sentences_and_fallback_stays_short() {
        for (snippet, expected) in [
            (
                Some("Use one file.\nRead it first."),
                "Use one file. Read it first.",
            ),
            (None, "First sentence"),
            (Some(" \n\t"), "First sentence"),
        ] {
            let tool = PromptTool {
                name: "fixture",
                snippet,
                read_only: true,
                exposed: true,
                parameters: json!({}),
            };
            assert_eq!(crate::tool_description(&tool), expected);
            assert!(crate::tool_description(&tool).chars().count() <= 200);
            assert!(
                tool.definition()
                    .description
                    .contains("Full schema details")
            );
        }
    }

    #[test]
    fn dynamic_prompt_uses_schema_selectors_and_filters_unavailable_tools() {
        let tools: BTreeMap<String, Arc<dyn Tool>> = [
            (
                "fixture",
                false,
                true,
                json!({"action":{"enum":["start","list"]}}),
            ),
            (
                "inspect",
                true,
                true,
                json!({"operation":{"enum":["help","disk_usage"]}}),
            ),
            ("hidden", true, false, json!({"action":{"enum":["secret"]}})),
            (
                "disabled",
                true,
                true,
                json!({"action":{"enum":["secret"]}}),
            ),
        ]
        .into_iter()
        .map(|(name, read_only, exposed, properties)| {
            (
                name.into(),
                Arc::new(PromptTool {
                    name,
                    snippet: None,
                    read_only,
                    exposed,
                    parameters: json!({"type":"object","properties":properties}),
                }) as Arc<dyn Tool>,
            )
        })
        .collect();
        for mode in [Mode::Act, Mode::Ask] {
            let system = tool_prompt(
                &tools,
                &ToolPolicy::new(mode, ["fixture", "inspect", "hidden"]),
            );
            assert!(
                system.contains("operation=[\"help\",\"disk_usage\"]"),
                "{system}"
            );
            assert_eq!(
                system.contains("action=[\"start\",\"list\"]"),
                mode == Mode::Act,
                "{system}"
            );
            assert!(
                system.contains("Select actions with JSON arguments"),
                "{system}"
            );
            assert!(
                system.contains("A list action lists that tool's records"),
                "{system}"
            );
            assert!(!system.contains("secret"), "{system}");
            assert!(!system.contains("discover_tools"), "{system}");
        }
    }

    #[test]
    fn discovery_guidance_requires_an_advertised_discovery_tool() {
        for (mode, enabled, exposed, read_only, advertised) in [
            (Mode::Act, true, true, true, true),
            (Mode::Ask, true, true, true, true),
            (Mode::Act, false, true, true, false),
            (Mode::Act, true, false, true, false),
            (Mode::Ask, true, true, false, false),
        ] {
            let tools = BTreeMap::from([(
                "discover_tools".into(),
                Arc::new(PromptTool {
                    name: "discover_tools",
                    snippet: None,
                    read_only,
                    exposed,
                    parameters: json!({}),
                }) as Arc<dyn Tool>,
            )]);
            let names = if enabled {
                vec!["discover_tools"]
            } else {
                vec![]
            };
            let system = tool_prompt(&tools, &ToolPolicy::new(mode, names));
            assert_eq!(system.contains("{\"query\":\"\"}"), advertised, "{system}");
            assert_eq!(
                system.contains("{\"load\":\"name\"}"),
                advertised,
                "{system}"
            );
            if advertised {
                assert!(system.contains("up to 20 results"), "{system}");
                assert!(system.contains("Discovery omits eager tools"), "{system}");
            } else {
                assert!(system.is_empty(), "{system}");
            }
        }
    }

    #[test]
    fn mutation_paths_map_to_independent_state_dimensions() {
        for (path, dimension) in [
            ("src/lib.rs", StateDimension::Source),
            ("tests/fixtures/input.txt", StateDimension::Input),
            ("Cargo.toml", StateDimension::Dependency),
            ("config/service.yaml", StateDimension::Configuration),
        ] {
            let mut tracker = verification_tracker();
            let check = bash_call("check", "cargo test");
            tracker.observe_test(
                &check,
                Some(&Message::tool("check", "status: ok", false)),
                None,
                1,
            );
            let edit = ToolCall {
                id: "edit".to_string(),
                name: "edit".to_string(),
                arguments: json!({"path":path,"old_text":"old","new_text":"new"}),
            };
            let events = tracker.observe_mutation(&edit, "changed");
            assert!(matches!(
                tracker.lookup(&verification_command_sha(&check)),
                VerificationLookup::Stale { reason } if reason.contains(dimension.as_str())
            ), "{path}");
            assert!(events.iter().any(|event| matches!(
                event,
                AgentEvent::VerificationEvidence {
                    invalidated_by: Some(changed),
                    ..
                } if changed == dimension.as_str()
            )), "{path}");
        }
    }

    #[test]
    fn host_configuration_and_environment_changes_invalidate_independently() {
        for (dimension, signature) in [
            (StateDimension::Configuration, "changed-policy-signature"),
            (StateDimension::Environment, "changed-isolation-signature"),
        ] {
            let mut tracker = verification_tracker();
            let check = bash_call("check", "cargo test");
            tracker.observe_test(
                &check,
                Some(&Message::tool("check", "status: ok", false)),
                None,
                1,
            );
            let events = tracker.sync_dimension_signature(dimension, signature);
            assert!(matches!(
                tracker.lookup(&verification_command_sha(&check)),
                VerificationLookup::Stale { reason } if reason.contains(dimension.as_str())
            ), "{}", dimension.as_str());
            assert!(events.iter().any(|event| matches!(
                event,
                AgentEvent::VerificationEvidence {
                    invalidated_by: Some(changed),
                    ..
                } if changed == dimension.as_str()
            )), "{}", dimension.as_str());
        }
    }

    #[test]
    fn a_failed_multifile_edit_invalidates_prior_verification() {
        let call = ToolCall {
            id: "batch".into(),
            name: "edit".into(),
            arguments: json!({"files":[{"path":"a","old_text":"old","new_text":"new"}]}),
        };
        let test = ToolCall {
            id: "check".into(),
            name: "bash".into(),
            arguments: json!({"command":"cargo test"}),
        };
        let mut tracker = verification_tracker();
        tracker.observe_test(
            &test,
            Some(&Message::tool("check", "ok", false)),
            None,
            1,
        );
        let events = observe_tool_group(
            &mut tracker,
            &[call],
            &[Message::tool("batch", "batch stopped after one file", true)],
            2,
            None,
        );
        assert!(tracker.mutated);
        assert!(matches!(
            tracker.lookup(&verification_command_sha(&test)),
            VerificationLookup::Stale { reason } if reason.contains("source changed")
        ));
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::VerificationEvidence { applicability, invalidated_by, .. }
                if applicability == "stale" && invalidated_by.as_deref() == Some("source")
        )));
    }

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
    fn checkpoint_pruning_five_hundred_tool_calls_scales_near_linearly() {
        fn median(calls: usize) -> std::time::Duration {
            let history = {
                let mut proposal = Message::assistant_text("");
                for index in 0..calls {
                    proposal.tool_calls.push(spore_models::ToolCall {
                        id: format!("call-{index}"),
                        name: "read".into(),
                        arguments: json!({}),
                    });
                }
                let mut history = vec![proposal];
                history.extend(
                    (0..calls).map(|index| Message::tool(format!("call-{index}"), "ok", false)),
                );
                history.push(Message::user("current task"));
                history
            };
            let records = records(&history);
            let mut samples = Vec::new();
            for _ in 0..7 {
                let next = vec![
                    Message::assistant_text("summary"),
                    Message::user("current task"),
                ];
                let started = std::time::Instant::now();
                let transition = checkpoint_transition(&records, &history, &next)
                    .unwrap()
                    .unwrap();
                samples.push(started.elapsed());
                assert_eq!(transition.preserved_users, Some(Vec::new()));
            }
            samples.sort();
            samples[samples.len() / 2]
        }
        let small = median(50);
        let large = median(500);
        assert!(
            large < small * 30 + std::time::Duration::from_millis(5),
            "checkpoint 500 calls took {large:?}, 50 calls took {small:?}"
        );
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
    fn slim_projection_appends_messages_after_its_history_count() {
        let projection = vec![
            Message::user("summary"),
            Message::user("old"),
            Message::assistant_text("old answer"),
        ];
        let history = vec![
            Message::user("old"),
            Message::assistant_text("old answer"),
            Message::user("new"),
            Message::assistant_text("new answer"),
        ];
        let entries = vec![json!({"type":"compaction","messages":projection})];
        let (view, invalid) = restore_slim_view(&entries, &history, 2).unwrap();
        assert!(!invalid);
        assert_eq!(view.len(), 5);
        assert_eq!(view[0].text, "summary");
        assert_eq!(view[3].text, "new");
        assert_eq!(view[4].text, "new answer");
        let invalid_messages = vec![json!({"type":"compaction","messages":"bad"})];
        let (view, invalid) = restore_slim_view(&invalid_messages, &history, 2).unwrap();
        assert!(invalid);
        assert_eq!(view, history);
        let orphan = vec![Message::assistant(&spore_models::Reply {
            tool_calls: vec![ToolCall {
                id: "missing".into(),
                name: "read".into(),
                arguments: json!({}),
            }],
            ..Default::default()
        })];
        let invalid_group = vec![json!({"type":"compaction","messages":orphan})];
        let (view, invalid) = restore_slim_view(&invalid_group, &history, 2).unwrap();
        assert!(invalid);
        assert_eq!(view, history);
        let incomplete = vec![Message::tool("orphan", "result", false)];
        let error = restore_slim_view(&entries, &incomplete, 1).unwrap_err();
        assert_eq!(error, "Invalid Spore context history.");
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
