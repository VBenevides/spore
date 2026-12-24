//! Native backend composition. Policy, credentials and sandbox selection stay in the host.
use crate::config::Config;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use spore_agent::{
    AgentEvent, BackgroundCompaction, BackgroundCompactionResult, ContextPass, PreparedCompaction,
    native::pi,
};
use spore_models::{Message, ModelError, ModelEvent, Provider, Reply, Request, auth::Secret};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub fn assets(config: &Config) -> Result<Value, String> {
    let cwd = if config.backend == "none" {
        config.workspace.display().to_string()
    } else {
        "/workspace".into()
    };
    let tools: Vec<_> = config
        .effective_tools()
        .iter()
        .filter(|name| {
            config.mode == spore_policy::Mode::Act
                || matches!(name.as_str(), "read" | "search" | "ast_search" | "inspect")
        })
        .cloned()
        .collect();
    Ok(pi::assets(&cwd, &tools))
}
pub fn manifest(config: &Config) -> Result<Value, String> {
    let mut manifest = config.agent_backend.resolved();
    static HOST_HASH: OnceLock<String> = OnceLock::new();
    manifest["host_source_sha256"] = json!(HOST_HASH.get_or_init(|| {
        let mut hash = Sha256::new();
        for source in [
            include_str!("../../spore-agent/src/engine.rs"),
            include_str!("../../spore-agent/src/native.rs"),
            include_str!("../../spore-agent/src/pi.rs"),
            include_str!("../../spore-agent/src/pi_contract.json"),
            include_str!("../../spore-tools/src/lib.rs"),
            include_str!("../../spore-tools/src/interface.rs"),
            include_str!("../../spore-tools/src/native.rs"),
            include_str!("../../spore-models/src/http.rs"),
            include_str!("prompt.rs"),
            include_str!("context.rs"),
            include_str!("secrets.rs"),
            include_str!("native.rs"),
        ] {
            hash.update(source.as_bytes());
        }
        format!("{:x}", hash.finalize())
    }));
    if config.agent_backend.uses_pi() {
        let data = assets(config)?;
        manifest["pi_contract_sha256"] = json!(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&data).map_err(|_| "Invalid Spore contract.")?)
        ));
        manifest["implementation"] = json!("rust-pi-v1");
        manifest["node_required"] = json!(false);
        manifest["pi_sdk_ignored"] = json!(config.agent_backend.pi_sdk.is_some());
        manifest["pi_source_sha256"] = data["source_sha256"].clone();
        manifest["loop_runtime"] = json!(if config.agent_backend.source("agent_loop")
            == spore_agent::native::Source::Pi
        {
            "spore-slim loop (Rust), no Node or SDK runtime"
        } else {
            "spore-agent.Engine"
        });
        manifest["session_state"] = json!(if config.agent_backend.source("agent_loop")
            == spore_agent::native::Source::Pi
        {
            "Rust provider projection in host journal; history-prefix verified on restore"
        } else {
            "spore session journal"
        });
        manifest["retry_owner"] = json!(if config.agent_backend.source("agent_loop")
            == spore_agent::native::Source::Pi
        {
            "spore-slim loop, single provider_retries budget, exponential backoff"
        } else {
            "Spore"
        });
        manifest["context_owner"] = json!(if config.agent_backend.source("context")
            != spore_agent::native::Source::Pi
        {
            "Spore"
        } else if config.agent_backend.source("agent_loop") == spore_agent::native::Source::Pi {
            "spore-slim background compaction, shared host thresholds and retention"
        } else {
            "spore-slim context pass, shared host thresholds and retention"
        });
        manifest["host_adapters"] = json!([
            "authorization",
            "approvals",
            "sandbox",
            "verified_edits",
            "text_only_tools"
        ]);
    }
    Ok(manifest)
}
pub fn full_prompt(config: &Config) -> Result<String, String> {
    assets(config)?["system"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "The embedded Spore system prompt is unavailable.".into())
}
pub fn section(config: &Config, name: &str) -> Result<String, String> {
    assets(config)?["sections"][name]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("The embedded Spore section {name} is unavailable."))
}

pub fn context(
    config: &Config,
    provider: Arc<dyn Provider>,
    spore: Arc<dyn ContextPass>,
) -> Result<Arc<dyn spore_agent::ContextPass>, String> {
    if config.agent_backend.source("context") == spore_agent::native::Source::Pi {
        let mut context = Context::new(config, provider)?;
        if spore.compaction_policy().is_some() {
            context.policy = spore;
        }
        Ok(Arc::new(context))
    } else {
        Ok(spore)
    }
}

/// Use the already-selected provider token and endpoint. Account selection and
/// credential refresh stay with the caller. Never read Pi auth or change routes.
pub async fn stream(
    config: &Config,
    key: Secret,
    request: Request,
    context_window: usize,
    events: mpsc::Sender<ModelEvent>,
    cancel: CancellationToken,
    disable_reasoning: bool,
) -> Result<Reply, ModelError> {
    use spore_models::http::Kind;
    let kind = config.provider.unwrap_or(Kind::Codex);
    request.check_images()?;
    let provider = spore_models::http::HttpProvider::new(
        kind,
        config.model_id(),
        key,
        config.endpoint.as_deref(),
        None,
    )?
    .with_limits(context_window, request.max_output_tokens)?
    .with_reasoning_replay(config.reasoning_trace)
    .with_pi_compatibility()?;
    let provider = if disable_reasoning {
        provider.without_reasoning()
    } else {
        provider.with_reasoning(config.reasoning_effort)?
    };
    provider.stream(request, events, cancel).await
}

/// Pi's cut-point and summary functions execute in Rust. The host keeps
/// durable history and applies compaction as a provider-only view, never as an
/// authorization grant or a replay of tools.
pub struct Context {
    provider: Arc<dyn Provider>,
    policy: Arc<dyn ContextPass>,
    view: Mutex<Option<(Vec<spore_models::Message>, Vec<spore_models::Message>)>>,
    compacted: std::sync::atomic::AtomicBool,
}
impl Context {
    pub fn new(config: &Config, provider: Arc<dyn Provider>) -> Result<Self, String> {
        Ok(Self {
            policy: crate::application::context_manager(provider.clone(), config),
            provider,
            view: Mutex::new(None),
            compacted: std::sync::atomic::AtomicBool::new(false),
        })
    }
    async fn prepare_view(
        &self,
        request: Request,
        cancel: CancellationToken,
        force: bool,
    ) -> (Result<Request, ModelError>, Vec<spore_models::Usage>) {
        let mut usage = Vec::new();
        let result = async {
            request.check_images()?;
            let info = self.provider.model();
            let visible = <Self as spore_agent::ContextPass>::model_view(self, request.clone())?;
            self.compacted
                .store(false, std::sync::atomic::Ordering::Relaxed);
            if cancel.is_cancelled() {
                return Err(ModelError::Cancelled);
            }
            let policy = self
                .policy
                .compaction_policy()
                .expect("host compaction policy");
            if !force && !policy.should_compact(&visible) {
                return Ok(request);
            }
            let Some(plan) = pi::Compaction::prepare_with_limit(
                &visible.messages,
                policy.keep_recent_tokens,
                info.output_tokens,
                policy.summary_tokens,
            ) else {
                return Ok(request);
            };
            let mut summaries = Vec::new();
            let provider = self
                .provider
                .without_reasoning()
                .unwrap_or_else(|| self.provider.clone());
            for summary in &plan.requests {
                let reply = pi::summary_reply(
                    provider.clone(),
                    summary.clone(),
                    cancel.clone(),
                    &mut usage,
                )
                .await?;
                summaries.push(reply.text);
            }
            if cancel.is_cancelled() {
                return Err(ModelError::Cancelled);
            }
            let messages = plan.finish(&visible.messages, &summaries);
            *self.view.lock().map_err(|_| {
                ModelError::Provider("The Spore context view is unavailable.".into())
            })? = Some((request.messages.to_vec(), messages));
            self.compacted
                .store(true, std::sync::atomic::Ordering::Relaxed);
            self.policy.reset_compaction_measurement();
            Ok(request)
        }
        .await;
        (result, usage)
    }
}
#[async_trait::async_trait]
impl spore_agent::ContextPass for Context {
    fn compaction_policy(&self) -> Option<spore_agent::CompactionPolicy> {
        self.policy.compaction_policy()
    }
    fn observe(&self, usage: &spore_models::Usage) {
        self.policy.observe(usage);
    }
    fn reset_compaction_measurement(&self) {
        self.policy.reset_compaction_measurement();
    }
    fn compaction_requested_now(&self) -> bool {
        self.policy.compaction_requested_now()
    }
    fn parallel_compaction(&self) -> bool {
        true
    }
    fn start_background_compaction(
        &self,
        request: Request,
        split: usize,
        cancel: CancellationToken,
        _events: mpsc::Sender<AgentEvent>,
    ) -> Option<BackgroundCompaction> {
        if split == 0 || split >= request.messages.len() {
            return None;
        }
        let visible = <Self as spore_agent::ContextPass>::model_view(self, request.clone()).ok()?;
        let suffix_len = request.messages.len() - split;
        let visible_split = visible.messages.len().checked_sub(suffix_len)?;
        if visible_split == 0 {
            return None;
        }
        let policy = <Self as spore_agent::ContextPass>::compaction_policy(self)?;
        if !policy.should_compact(&visible) {
            return None;
        }
        let prefix = visible.messages[..visible_split].to_vec();
        let plan = pi::Compaction::prepare_with_limit(
            &prefix,
            policy.keep_recent_tokens,
            self.provider.model().output_tokens,
            policy.summary_tokens,
        )?;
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
                    let reply = pi::summary_reply(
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
                Ok(Some(PreparedCompaction {
                    prefix: compacted,
                    summary: summaries.last().cloned().unwrap_or_default(),
                }))
            }
            .await;
            let _ = tx.send(BackgroundCompactionResult { result, usage });
        });
        Some(BackgroundCompaction::new(rx, cancel))
    }
    fn background_compaction_is_durable(&self) -> bool {
        false
    }
    fn commit_ephemeral_compaction(
        &self,
        prepared: PreparedCompaction,
        live_history: &[Message],
        interaction_start: usize,
    ) -> Result<(), ModelError> {
        let mut messages = prepared.prefix;
        messages.extend_from_slice(&live_history[interaction_start..]);
        *self
            .view
            .lock()
            .map_err(|_| ModelError::Provider("The Spore context view is unavailable.".into()))? =
            Some((live_history.to_vec(), messages));
        self.compacted
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.policy.reset_compaction_measurement();
        Ok(())
    }
    fn model_view(&self, mut request: Request) -> Result<Request, ModelError> {
        if let Some((original, mut messages)) = self
            .view
            .lock()
            .map_err(|_| ModelError::Provider("The Spore context view is unavailable.".into()))?
            .clone()
        {
            if request.messages.len() < original.len()
                || serde_json::to_value(&request.messages[..original.len()]).ok()
                    != serde_json::to_value(&original).ok()
            {
                return Err(ModelError::Invalid(
                    "The Spore context view does not match durable history.".into(),
                ));
            }
            messages.extend_from_slice(&request.messages[original.len()..]);
            request.messages = messages.into();
        }
        Ok(request)
    }
    async fn apply(
        &self,
        request: Request,
        cancel: CancellationToken,
    ) -> Result<Request, ModelError> {
        self.prepare_view(request, cancel, false).await.0
    }
    async fn prepare(
        &self,
        request: Request,
        cancel: CancellationToken,
    ) -> (Result<Request, ModelError>, Vec<spore_models::Usage>) {
        self.prepare_view(request, cancel, false).await
    }
    async fn recover(
        &self,
        request: Request,
        cancel: CancellationToken,
    ) -> (
        Result<Option<Request>, ModelError>,
        Vec<spore_models::Usage>,
    ) {
        let (result, usage) = self.prepare_view(request, cancel, true).await;
        (
            result.map(|request| {
                self.compacted
                    .load(std::sync::atomic::Ordering::Relaxed)
                    .then_some(request)
            }),
            usage,
        )
    }
}
