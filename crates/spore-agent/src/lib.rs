//! Headless agent orchestration.

pub mod continuation;
mod engine;
pub mod journal;
pub mod native;
pub mod steering;
pub use engine::{
    Agent, AgentError, AgentEvent, ContextCheckpoint, Turn, active_preserved_users,
    checkpoint_transition, complete_context_groups, loaded_compaction_history,
};

use async_trait::async_trait;
use serde_json::Value;
use spore_models::{ModelError, Request, ToolCall, ToolDefinition, Usage};
use spore_policy::{ExecutionEnvironment, ExecutionError};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Active slim context view and the projection identity that restores it.
/// The view is the provider-visible projection, not the full journal.
#[derive(Clone, Debug)]
pub struct SlimContext {
    pub identity: serde_json::Value,
    pub view: Vec<spore_models::Message>,
}

/// A compacted prefix built from an immutable history snapshot. The current
/// interaction stays in the live history and is appended when the checkpoint
/// commits.
pub struct PreparedCompaction {
    pub prefix: Vec<spore_models::Message>,
    pub summary: String,
}

/// Billed usage and the optional prepared prefix reported by a background
/// summary task. Usage is present even when the summary fails or is cancelled.
pub struct BackgroundCompactionResult {
    pub result: Result<Option<PreparedCompaction>, ModelError>,
    pub usage: Vec<Usage>,
}

/// Owned background summary work. Dropping an unfinished job cancels it.
pub struct BackgroundCompaction {
    receiver: Option<oneshot::Receiver<BackgroundCompactionResult>>,
    cancel: CancellationToken,
}

impl BackgroundCompaction {
    pub fn new(
        receiver: oneshot::Receiver<BackgroundCompactionResult>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            receiver: Some(receiver),
            cancel,
        }
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub async fn wait(mut self) -> BackgroundCompactionResult {
        let result = match self.receiver.as_mut() {
            Some(receiver) => receiver.await,
            None => {
                return BackgroundCompactionResult {
                    result: Err(ModelError::Invalid(
                        "background compaction was already consumed".into(),
                    )),
                    usage: vec![],
                };
            }
        };
        self.receiver = None;
        match result {
            Ok(result) => result,
            Err(_) => BackgroundCompactionResult {
                result: Err(ModelError::Invalid(
                    "background compaction task stopped before reporting".into(),
                )),
                usage: vec![],
            },
        }
    }
}

impl Drop for BackgroundCompaction {
    fn drop(&mut self) {
        if self.receiver.is_some() {
            self.cancel.cancel();
        }
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn definition(&self) -> ToolDefinition;
    /// Controls schema advertisement only. Tool policy still owns authorization.
    fn exposed(&self) -> bool {
        true
    }
    /// One short line for the dynamic `<tools>` prompt section. When absent,
    /// the first sentence of the tool description is used.
    fn prompt_snippet(&self) -> Option<&'static str> {
        None
    }
    fn reset_session(&self) {}
    fn read_only(&self) -> bool;
    /// Opt in to concurrent execution with adjacent read-only calls from the
    /// same assistant turn. The engine ignores this for mutating tools and
    /// treats every other call as an ordering barrier. Implementations must be
    /// safe to run at the same time as other parallel-safe tools: no
    /// observable mutation, no unsynchronized shared state, and no reliance on
    /// sibling results.
    fn parallel_safe(&self) -> bool {
        false
    }
    /// Opt in to starting during response streaming. Only effect-free,
    /// read-only tools should return true; adoption still repeats preflight
    /// and requires identical arguments.
    fn early_start(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        arguments: Value,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError>;
}

/// Render bounded discovery metadata without changing full declarations or source text.
pub fn short_description(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return "No description provided.".into();
    }
    if text.chars().count() <= 200 {
        text
    } else {
        format!("{}…", text.chars().take(199).collect::<String>().trim_end())
    }
}

/// Resolve a tool's short metadata independently of its full schema.
pub fn tool_description(tool: &dyn Tool) -> String {
    let definition = tool.definition();
    let text = tool
        .prompt_snippet()
        .filter(|text| !text.trim().is_empty())
        .unwrap_or_else(|| {
            definition
                .description
                .split_once(". ")
                .map_or(definition.description.as_str(), |(first, _)| first)
        });
    short_description(text)
}

/// Host-owned hook around tool execution. Hooks run in registration order
/// before a call and after its result is finalized. They cannot grant
/// authorization or change the tool result; `before_tool_call` may fail closed.
#[async_trait]
pub trait ToolHook: Send + Sync {
    async fn before_tool_call(&self, _call: &ToolCall) -> Result<(), ExecutionError> {
        Ok(())
    }
    async fn after_tool_call(&self, _call: &ToolCall, _result: &str, _is_error: bool) {}
}

#[async_trait]
pub trait ApprovalGate: Send + Sync {
    async fn request(
        &self,
        call: &spore_models::ToolCall,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<Value, ExecutionError>;

    /// Contextual approval for a guard `Ask`. Gates that do not understand
    /// guard context fall back to the uniform request path.
    async fn request_with_context(
        &self,
        call: &spore_models::ToolCall,
        context: &spore_policy::guard::GuardAsk,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<Value, ExecutionError> {
        let _ = context;
        self.request(call, events, cancel).await
    }
}

#[async_trait]
pub trait FeatureModule: Send + Sync {
    fn name(&self) -> &'static str;
    /// Host contract version. Unsupported versions are rejected before activation.
    fn contract_version(&self) -> u32 {
        1
    }
    /// Declarative capabilities, not execution grants.
    fn capabilities(&self) -> Vec<&'static str> {
        vec!["tools"]
    }
    fn tools(&self) -> Vec<Arc<dyn Tool>>;
    async fn activate(&self) -> Result<(), ExecutionError>;
    async fn shutdown(&self) -> Result<(), ExecutionError>;
}

pub trait SessionStore: Send {
    fn records(&self) -> &[Value];
    /// Total journal records, including archived entries. Callers that need
    /// only an identity or boundary must not request archived record bodies.
    fn record_count(&self) -> usize {
        self.records().len()
    }
    fn append(&mut self, record: Value) -> Result<(), std::io::Error>;
}

/// Live host compaction policy shared by every loop and context implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactionPolicy {
    pub trigger_tokens: usize,
    pub keep_recent_tokens: usize,
    pub summary_tokens: usize,
    /// Context left by the last normal reply, including cached input and output.
    pub measured_context_tokens: Option<usize>,
}
impl CompactionPolicy {
    pub fn should_compact(&self, request: &Request) -> bool {
        self.measured_context_tokens
            .unwrap_or_else(|| request.estimated_tokens())
            >= self.trigger_tokens
    }
}

#[async_trait]
pub trait ContextPass: Send + Sync {
    /// Return the effective host policy. None preserves standalone context-pass behavior.
    fn compaction_policy(&self) -> Option<CompactionPolicy> {
        None
    }
    /// A committed projection changes the context level and invalidates old usage.
    fn reset_compaction_measurement(&self) {}
    /// Derive an ephemeral provider view without changing durable history.
    fn model_view(&self, request: Request) -> Result<Request, ModelError> {
        Ok(request)
    }
    async fn apply(
        &self,
        request: Request,
        cancel: CancellationToken,
    ) -> Result<Request, ModelError>;
    /// Report the provider's measured prompt usage for the request it answered.
    /// The measurement describes that exact view, so it replaces any local estimate
    /// of the conversation until the next request or a level change.
    fn observe(&self, _usage: &spore_models::Usage) {}
    /// Return whether a one-shot manual or full-context request is pending.
    /// Such a request keeps its synchronous preparation semantics.
    fn compaction_requested_now(&self) -> bool {
        false
    }
    /// Return whether this context pass can run automatic compaction while the
    /// current interaction continues.
    fn parallel_compaction(&self) -> bool {
        false
    }
    /// Start background compaction of the immutable prefix before `split`.
    /// `None` means no compaction is needed or the pass uses synchronous
    /// preparation.
    fn start_background_compaction(
        &self,
        _request: Request,
        _split: usize,
        _cancel: CancellationToken,
        _events: mpsc::Sender<AgentEvent>,
    ) -> Option<BackgroundCompaction> {
        None
    }
    /// Start background compaction with the journal records that describe the
    /// loaded context. A pass without a record-aware policy uses its usual path.
    fn start_background_compaction_for_records(
        &self,
        request: Request,
        _records: &[Value],
        split: usize,
        cancel: CancellationToken,
        events: mpsc::Sender<AgentEvent>,
    ) -> Option<BackgroundCompaction> {
        self.start_background_compaction(request, split, cancel, events)
    }
    /// Apply a summary after its checkpoint committed.
    fn commit_compaction_summary(&self, _summary: &str) {}
    /// Return whether background compaction replaces durable history.
    /// Ephemeral projections keep the full journal and update only their view.
    fn background_compaction_is_durable(&self) -> bool {
        true
    }
    /// Commit an ephemeral background compaction with the complete live
    /// interaction suffix that started at `interaction_start`.
    fn commit_ephemeral_compaction(
        &self,
        _prepared: PreparedCompaction,
        _live_history: &[spore_models::Message],
        _interaction_start: usize,
    ) -> Result<(), ModelError> {
        Err(ModelError::Invalid(
            "this context pass does not support ephemeral background compaction".into(),
        ))
    }
    /// Validate the merged request before a background checkpoint commits.
    fn validate_compacted_request(&self, _request: &Request) -> Result<(), ModelError> {
        Ok(())
    }
    /// Return per-call summary usage, including completed summaries before failure.
    async fn prepare(
        &self,
        request: Request,
        cancel: CancellationToken,
    ) -> (Result<Request, ModelError>, Vec<spore_models::Usage>) {
        (self.apply(request, cancel).await, vec![])
    }
    /// Prepare context with transient progress events. Context passes that do
    /// not report summary activity retain their existing behavior.
    async fn prepare_with_events(
        &self,
        request: Request,
        cancel: CancellationToken,
        _events: mpsc::Sender<AgentEvent>,
    ) -> (Result<Request, ModelError>, Vec<spore_models::Usage>) {
        self.prepare(request, cancel).await
    }
    /// Prepare context with the journal records for the loaded history.
    async fn prepare_with_events_for_records(
        &self,
        request: Request,
        _records: &[Value],
        cancel: CancellationToken,
        events: mpsc::Sender<AgentEvent>,
    ) -> (Result<Request, ModelError>, Vec<spore_models::Usage>) {
        self.prepare_with_events(request, cancel, events).await
    }
    async fn recover_with_events(
        &self,
        request: Request,
        cancel: CancellationToken,
        _events: mpsc::Sender<AgentEvent>,
    ) -> (
        Result<Option<Request>, ModelError>,
        Vec<spore_models::Usage>,
    ) {
        self.recover(request, cancel).await
    }
    /// Force compaction with the journal records for the loaded history.
    async fn recover_with_events_for_records(
        &self,
        request: Request,
        _records: &[Value],
        cancel: CancellationToken,
        events: mpsc::Sender<AgentEvent>,
    ) -> (
        Result<Option<Request>, ModelError>,
        Vec<spore_models::Usage>,
    ) {
        self.recover_with_events(request, cancel, events).await
    }
    /// Force one compaction after a provider context-limit rejection. This runs
    /// even when the normal threshold is not crossed. `None` means that no older
    /// interaction remains to compact. Returned usage is billed context and must
    /// stay visible. The caller checks the recovered request budget.
    async fn recover(
        &self,
        _request: Request,
        _cancel: CancellationToken,
    ) -> (
        Result<Option<Request>, ModelError>,
        Vec<spore_models::Usage>,
    ) {
        (Ok(None), vec![])
    }
}

#[cfg(test)]
mod description_tests {
    use super::short_description;

    #[test]
    fn short_description_boundaries_unicode_whitespace_and_fallback() {
        for n in [199, 200, 201] {
            let input = "界".repeat(n);
            let output = short_description(&input);
            assert_eq!(output.chars().count(), n.min(200));
            if n <= 200 {
                assert_eq!(output, input);
            } else {
                assert!(output.ends_with('…'));
            }
        }
        assert_eq!(short_description(" a\n\rb\t c "), "a b c");
        assert_eq!(short_description(" \t\n"), "No description provided.");
    }
}
