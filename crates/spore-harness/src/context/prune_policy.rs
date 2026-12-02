//! Tool-result pruning ported from pig-plugins (`internal/contextprune`).
//!
//! The view a provider receives keeps the newest work verbatim and reduces what
//! came before it in two passes, exactly like the reference implementation:
//!
//! 1. Per-tool rules run over results older than the recent window: superseded
//!    reads and edits collapse to a one-line notice, a later `todo` replaces an
//!    earlier one, oversized `bash` bodies keep their head and tail, and old
//!    search output becomes a notice.
//! 2. Two accumulated budgets then bound what is left: failures get
//!    [`DEFAULT_ERROR_BUDGET_BYTES`] and successful results
//!    [`DEFAULT_RESULT_BUDGET_BYTES`]. Only when a budget is exceeded does the
//!    pass reduce anything, and it reduces down to 75% of the budget so the
//!    next request does not have to rewrite the same bodies again.
//!
//! Reduction is batched: nothing changes unless the pass saves at least
//! [`DEFAULT_MIN_SAVING_CHARS`] characters, so the prompt prefix stays stable
//! while ordinary turns grow. The exception is a request that is already over
//! the compaction limit (`Policy::pressure`), where budget-driven savings apply
//! on their own.
//!
//! One deliberate deviation from the reference: pig-plugins only reduces a
//! result when a recovery handle proves the original body is still retrievable
//! (`context_recover`). Spore keeps every message in the session journal and
//! prunes only the provider view, so the journal itself is the recovery path and
//! markers point at it instead of at a handle.

use spore_models::{Message, ToolCall};
use std::collections::HashMap;

/// Cumulative allowance for historical successful tool results.
pub const DEFAULT_RESULT_BUDGET_BYTES: usize = 65_536;
/// Excerpt kept in front of a reduced result body.
pub const DEFAULT_RESULT_EXCERPT_BYTES: usize = 128;
pub const MIN_RESULT_BUDGET_BYTES: usize = 4_096;
pub const MAX_RESULT_BUDGET_BYTES: usize = 16 << 20;
pub const MAX_RESULT_EXCERPT_BYTES: usize = 4_096;
/// Cumulative allowance for historical failed tool results.
pub const DEFAULT_ERROR_BUDGET_BYTES: usize = 32_768;
/// Excerpt kept for each reduced failure.
pub const DEFAULT_ERROR_EXCERPT_BYTES: usize = 3_072;
/// A reduced failure never keeps less than this much of its body.
pub const MIN_FAILURE_BYTES: usize = 512;
/// Newest messages that are never reduced.
pub const DEFAULT_KEEP_RECENT: usize = 8;
/// Newest tool-call groups that are never reduced.
pub const DEFAULT_KEEP_RECENT_GROUPS: usize = 10;
/// Smallest saving worth rewriting the prompt for.
pub const DEFAULT_MIN_SAVING_CHARS: usize = 32_000;
pub const DEFAULT_BASH_MAX_CHARS: usize = 8_192;
pub const DEFAULT_BASH_HEAD_CHARS: usize = 4_096;
pub const DEFAULT_BASH_TAIL_CHARS: usize = 1_024;

/// A reduced budget leaves the next request this share of the budget to spare.
const POST_REDUCTION_PERCENT: usize = 75;
const NAME_LIMIT: usize = 64;
const TOOL: &str = "tool";
const ASSISTANT: &str = "assistant";

/// Pruning policy for one request.
#[derive(Clone, Debug)]
pub struct Policy {
    pub keep_recent: usize,
    pub keep_recent_groups: usize,
    pub min_saving_chars: usize,
    /// True when the request is already over the compaction limit.
    pub pressure: bool,
    pub result_budget_bytes: usize,
    pub result_excerpt_bytes: usize,
    pub error_budget_bytes: usize,
    pub error_excerpt_bytes: usize,
    pub bash_max_chars: usize,
    pub bash_head_chars: usize,
    pub bash_tail_chars: usize,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            keep_recent: DEFAULT_KEEP_RECENT,
            keep_recent_groups: DEFAULT_KEEP_RECENT_GROUPS,
            min_saving_chars: DEFAULT_MIN_SAVING_CHARS,
            pressure: false,
            result_budget_bytes: DEFAULT_RESULT_BUDGET_BYTES,
            result_excerpt_bytes: DEFAULT_RESULT_EXCERPT_BYTES,
            error_budget_bytes: DEFAULT_ERROR_BUDGET_BYTES,
            error_excerpt_bytes: DEFAULT_ERROR_EXCERPT_BYTES,
            bash_max_chars: DEFAULT_BASH_MAX_CHARS,
            bash_head_chars: DEFAULT_BASH_HEAD_CHARS,
            bash_tail_chars: DEFAULT_BASH_TAIL_CHARS,
        }
    }
}

impl Policy {
    /// Compatibility form of the `stale_tool_chars` override: an explicit
    /// per-`bash`-result ceiling that applies on every request.
    pub fn from_stale_tool_chars(limit: usize) -> Self {
        Self {
            min_saving_chars: 0,
            bash_max_chars: limit,
            bash_head_chars: (limit / 2).max(1),
            bash_tail_chars: (limit / 8).max(1),
            ..Self::default()
        }
    }

    fn excerpt_cap(&self) -> usize {
        self.result_excerpt_bytes.clamp(1, MAX_RESULT_EXCERPT_BYTES)
    }
}

struct Decision {
    text: String,
    saved: usize,
    budget_required: bool,
}

struct PathEvent {
    index: usize,
    kind: String,
    span: String,
}

/// Reduce the provider view in place and report how many characters were saved.
pub fn prune(messages: &mut [Message], policy: &Policy) -> usize {
    let decisions = decide(messages, policy);
    let mut saved = 0;
    for (index, decision) in decisions {
        if let Some(message) = messages.get_mut(index) {
            saved += decision.saved;
            message.text = decision.text;
        }
    }
    saved
}

/// File events by path, and the index of the last todo result.
fn index_events(
    messages: &[Message],
    calls: &HashMap<String, ToolCall>,
) -> (HashMap<String, Vec<PathEvent>>, Option<usize>) {
    let mut by_path: HashMap<String, Vec<PathEvent>> = HashMap::new();
    let mut last_todo = None;
    for (index, message) in messages.iter().enumerate() {
        if message.role != TOOL {
            continue;
        }
        let Some(call) = call_for(message, calls) else {
            continue;
        };
        match call.name.as_str() {
            "read" | "edit" | "write" => {
                if let Some(path) = clean_path(call) {
                    by_path.entry(path).or_default().push(PathEvent {
                        index,
                        kind: call.name.clone(),
                        span: read_span(call),
                    });
                }
            }
            "todo" => last_todo = Some(index),
            _ => {}
        }
    }
    (by_path, last_todo)
}

/// Index from which tool results stay untouched. The newest groups of tool
/// calls are kept, and never fewer messages than `protected_from` keeps.
fn tool_boundary(messages: &[Message], policy: &Policy, protected_from: usize) -> usize {
    if policy.keep_recent_groups == 0 {
        return protected_from;
    }
    let mut groups = 0;
    for index in (0..messages.len()).rev() {
        if messages[index].tool_calls.is_empty() {
            continue;
        }
        groups += 1;
        if groups == policy.keep_recent_groups {
            return index.min(protected_from);
        }
    }
    protected_from
}

fn decide(messages: &[Message], policy: &Policy) -> HashMap<usize, Decision> {
    let calls = collect_calls(messages);
    let (by_path, last_todo) = index_events(messages, &calls);
    let protected_from = messages.len().saturating_sub(policy.keep_recent);
    let tool_protected_from = tool_boundary(messages, policy, protected_from);

    let mut decisions: HashMap<usize, Decision> = HashMap::new();
    for index in (0..protected_from.min(messages.len())).rev() {
        let message = &messages[index];
        if message.provider_data.is_some() || index >= tool_protected_from {
            continue;
        }
        if message.role != TOOL {
            continue;
        }
        let Some(call) = call_for(message, &calls) else {
            continue;
        };
        let Some(text) = plain_body(message) else {
            continue;
        };
        let Some(replacement) = replacement_for(call, index, text, &by_path, last_todo, policy)
        else {
            continue;
        };
        // A superseded result is replaced even when the notice is longer, because
        // it points at the fresher result. Only a no-op replacement is skipped.
        if replacement == text {
            continue;
        }
        let saved = text.len().saturating_sub(replacement.len());
        decisions.insert(
            index,
            Decision {
                text: replacement,
                saved,
                budget_required: false,
            },
        );
    }

    decide_historical_errors(
        messages,
        &calls,
        tool_protected_from,
        policy,
        &mut decisions,
    );
    decide_historical_results(
        messages,
        &calls,
        tool_protected_from,
        policy,
        &mut decisions,
    );

    let saved: usize = decisions.values().map(|decision| decision.saved).sum();
    let required = decisions.values().any(|decision| decision.budget_required);
    if saved < policy.min_saving_chars && !(policy.pressure && required) {
        return HashMap::new();
    }
    decisions
}

/// Failures are reduced against their own budget, keeping head and tail of the
/// body and the failure status untouched.
fn decide_historical_errors(
    messages: &[Message],
    calls: &HashMap<String, ToolCall>,
    protected_from: usize,
    policy: &Policy,
    decisions: &mut HashMap<usize, Decision>,
) {
    if policy.error_budget_bytes == 0 || policy.error_excerpt_bytes < MIN_FAILURE_BYTES {
        return;
    }
    let mut failures: Vec<(usize, String, &str)> = Vec::new();
    let mut total_bytes = 0;
    for index in (0..protected_from.min(messages.len())).rev() {
        let message = &messages[index];
        if message.role != TOOL || !message.is_error {
            continue;
        }
        let Some(call) = call_for(message, calls) else {
            continue;
        };
        let Some(text) = plain_body(message) else {
            continue;
        };
        total_bytes += text.len();
        failures.push((index, call.name.clone(), text));
    }
    if total_bytes <= policy.error_budget_bytes {
        return;
    }
    let mut remaining = policy.error_budget_bytes * POST_REDUCTION_PERCENT / 100;
    for (position, (index, name, text)) in failures.iter().enumerate() {
        let share = remaining / (failures.len() - position);
        let target = policy.error_excerpt_bytes.min(share).max(MIN_FAILURE_BYTES);
        let replacement = failure_excerpt(name, text, target);
        if replacement.len() >= text.len() {
            remaining = remaining.saturating_sub(text.len());
            continue;
        }
        let saved = text.len() - replacement.len();
        let length = replacement.len();
        decisions.insert(
            *index,
            Decision {
                text: replacement,
                saved,
                budget_required: true,
            },
        );
        remaining = remaining.saturating_sub(length);
    }
}

/// Successful results are reduced newest first until the retained bytes fit the
/// post-reduction target.
fn decide_historical_results(
    messages: &[Message],
    calls: &HashMap<String, ToolCall>,
    protected_from: usize,
    policy: &Policy,
    decisions: &mut HashMap<usize, Decision>,
) {
    if policy.result_budget_bytes == 0 {
        return;
    }
    let mut retained = 0;
    let mut candidates: Vec<(usize, String, &str)> = Vec::new();
    for index in (0..protected_from.min(messages.len())).rev() {
        let message = &messages[index];
        if message.role != TOOL || message.is_error {
            continue;
        }
        let Some(call) = call_for(message, calls) else {
            continue;
        };
        let Some(text) = plain_body(message) else {
            continue;
        };
        if let Some(decision) = decisions.get(&index) {
            retained += decision.text.len();
            continue;
        }
        candidates.push((index, call.name.clone(), text));
    }
    let total = retained
        + candidates
            .iter()
            .map(|(_, _, text)| text.len())
            .sum::<usize>();
    if total <= policy.result_budget_bytes {
        return;
    }
    let target = policy.result_budget_bytes * POST_REDUCTION_PERCENT / 100;
    for (index, name, text) in candidates {
        if retained + text.len() <= target {
            retained += text.len();
            continue;
        }
        let replacement = result_marker(&name, text, policy.excerpt_cap());
        if replacement.len() >= text.len() {
            retained += text.len();
            continue;
        }
        let saved = text.len() - replacement.len();
        retained += replacement.len();
        decisions.insert(
            index,
            Decision {
                text: replacement,
                saved,
                budget_required: true,
            },
        );
    }
}

fn replacement_for(
    call: &ToolCall,
    index: usize,
    text: &str,
    by_path: &HashMap<String, Vec<PathEvent>>,
    last_todo: Option<usize>,
    policy: &Policy,
) -> Option<String> {
    match call.name.as_str() {
        "read" => {
            let path = clean_path(call)?;
            let later = later_event(by_path.get(&path)?, index, &read_span(call), true)?;
            Some(format!(
                "[pruned: this read of {path} is out of date; {later}]"
            ))
        }
        "edit" => {
            let path = clean_path(call)?;
            let later = later_event(by_path.get(&path)?, index, "", false)?;
            Some(format!(
                "[pruned: this edit result for {path} is out of date; {later}]"
            ))
        }
        "todo" => (last_todo.is_some_and(|latest| latest > index))
            .then(|| "[pruned: a later todo result replaces this one]".to_string()),
        "bash" => (text.len() > policy.bash_max_chars)
            .then(|| truncate_middle(text, policy.bash_head_chars, policy.bash_tail_chars)),
        "code_search" | "code_overview" | "ast_search" | "grep" | "glob" => {
            Some("[pruned: old search output; repeat this read-only search]".to_string())
        }
        _ => None,
    }
}

fn later_event(events: &[PathEvent], index: usize, span: &str, is_read: bool) -> Option<String> {
    for event in events {
        if event.index <= index {
            continue;
        }
        if event.kind != "read" {
            return Some("the file was changed later".to_string());
        }
        if is_read && event.span == span {
            return Some("the file was read again later".to_string());
        }
        if !is_read {
            return Some("the file was read again later".to_string());
        }
    }
    None
}

fn collect_calls(messages: &[Message]) -> HashMap<String, ToolCall> {
    let mut calls = HashMap::new();
    for message in messages {
        if message.role != ASSISTANT {
            continue;
        }
        for call in &message.tool_calls {
            if call.id.is_empty() {
                continue;
            }
            calls.insert(call.id.clone(), call.clone());
        }
    }
    calls
}

fn call_for<'a>(message: &Message, calls: &'a HashMap<String, ToolCall>) -> Option<&'a ToolCall> {
    let id = message.tool_call_id.as_deref()?;
    calls.get(id)
}

/// Only plain, untouched bodies may be rewritten: replay-sensitive content and
/// media stay as the provider produced them, and a body that already carries a
/// pruning notice is left alone so a later pass cannot shrink it twice.
fn plain_body(message: &Message) -> Option<&str> {
    if message.provider_data.is_some() || !message.images.is_empty() {
        return None;
    }
    let text = message.text.as_str();
    if text.is_empty() || already_pruned(text) {
        return None;
    }
    Some(text)
}

fn already_pruned(text: &str) -> bool {
    text.starts_with("[pruned:") || text.contains(super::PRUNE_MARKER)
}

fn clean_path(call: &ToolCall) -> Option<String> {
    let path = call.arguments.get("path")?.as_str()?;
    if path.is_empty() {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => continue,
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

fn read_span(call: &ToolCall) -> String {
    let offset = call.arguments.get("offset");
    let limit = call.arguments.get("limit");
    if offset.is_none() && limit.is_none() {
        return String::new();
    }
    format!("{}:{}", span_part(offset), span_part(limit))
}

fn span_part(value: Option<&impl std::fmt::Display>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "nil".to_string())
}

fn truncate_middle(text: &str, head: usize, tail: usize) -> String {
    let head_end = valid_cut(text, head);
    let mut tail_start = text.len().saturating_sub(tail);
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    format!(
        "{}\n\n[... tool result middle pruned ...]\n\n{}",
        &text[..head_end],
        &text[tail_start..]
    )
}

fn failure_excerpt(name: &str, text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let name = &name[..valid_cut(name, NAME_LIMIT)];
    let head = format!("[historical {name:?} failure; status unchanged; no resolution inferred]\n");
    let marker = "\n[... old failure body omitted ...]\n";
    let tail = "\n[recovery: the session journal keeps the full failure]";
    let body_bytes = limit.saturating_sub(head.len() + marker.len() + tail.len());
    let head_end = valid_cut(text, body_bytes * 2 / 3);
    let mut tail_start = text.len().saturating_sub(body_bytes / 3);
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    format!(
        "{head}{}{marker}{}{tail}",
        &text[..head_end],
        &text[tail_start..]
    )
}

fn result_marker(name: &str, text: &str, excerpt_bytes: usize) -> String {
    let name = &name[..valid_cut(name, NAME_LIMIT)];
    let marker = format!(
        "[pruned: old {name:?} result, {} bytes; status unchanged; the session journal keeps the full result]",
        text.len()
    );
    if excerpt_bytes == 0 {
        return marker;
    }
    let head_end = valid_cut(text, excerpt_bytes);
    format!("{marker}\n{}", &text[..head_end])
}

impl From<&crate::config::ContextPruneConfig> for Policy {
    /// `max_chars` stays the explicit compatibility ceiling for `bash` bodies;
    /// the defaults follow the reference port.
    fn from(config: &crate::config::ContextPruneConfig) -> Self {
        let mut policy = Self::default();
        if config.max_chars != crate::config::DEFAULT_PRUNE_MAX_CHARS {
            let limit = config
                .max_chars
                .clamp(MIN_RESULT_BUDGET_BYTES, MAX_RESULT_BUDGET_BYTES);
            policy.bash_max_chars = limit;
            policy.bash_head_chars = (limit / 2).max(1);
            policy.bash_tail_chars = (limit / 8).max(1);
        }
        policy
    }
}

fn valid_cut(text: &str, cut: usize) -> usize {
    let mut cut = cut.min(text.len());
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    cut
}
