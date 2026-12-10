//! Headless agent orchestration.

pub mod continuation;
mod engine;
pub mod journal;
pub mod steering;
pub use engine::{
    Agent, AgentError, AgentEvent, ContextCheckpoint, Turn, checkpoint_transition,
    complete_context_groups,
};

use async_trait::async_trait;
use serde_json::Value;
use spore_models::{ModelError, Request, ToolCall, ToolDefinition};
use spore_policy::{ExecutionEnvironment, ExecutionError};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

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

#[async_trait]
pub trait ContextPass: Send + Sync {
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
    /// Prepare an optional summary before the compaction trigger. Failure never fails a turn.
    /// Returned usage is billed context and must stay visible.
    async fn speculate(
        &self,
        _request: &Request,
        _cancel: CancellationToken,
    ) -> (Result<(), ModelError>, Vec<spore_models::Usage>) {
        (Ok(()), vec![])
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
    async fn speculate_with_events(
        &self,
        request: &Request,
        cancel: CancellationToken,
        _events: mpsc::Sender<AgentEvent>,
    ) -> (Result<(), ModelError>, Vec<spore_models::Usage>) {
        self.speculate(request, cancel).await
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
