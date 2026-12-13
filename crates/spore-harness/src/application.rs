mod catalog;
mod fallback;
pub mod interaction;
pub(crate) mod names;
mod providers;

use crate::{
    config::{Config, NO_MODEL_SELECTED},
    context::ContextManager,
    modules::Modules,
    sessions::Session,
};
use async_trait::async_trait;
use fallback::QuotaFallbackProvider;
use serde_json::{Value, json};
use spore_agent::{Agent, AgentError, AgentEvent, SessionStore, Turn};
use spore_models::{
    Message, ModelError, ModelEvent, ModelInfo, Provider, Reply, Request,
    oauth::SubscriptionProvider,
    scripted::{ScriptedProvider, Step},
};
use spore_policy::{
    ExecutionEnvironment, ExecutionError, ExecutionProfile, PermissionMode, ToolPolicy,
    guard::Guard, select_backend_with_worker,
};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Result of one operator-requested compaction. A `Nothing` outcome never
/// changed durable history and never called the provider.
#[derive(Clone, Debug)]
pub enum CompactionOutcome {
    Compacted {
        through: u64,
        active_from: u64,
        usage: Vec<spore_models::Usage>,
    },
    Nothing,
}

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("configuration: {0}")]
    Config(String),
    #[error("saved model catalog is invalid")]
    Catalog(#[source] serde_json::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error(transparent)]
    Execution(#[from] ExecutionError),
    #[error(transparent)]
    Agent(#[from] AgentError),
    /// A task panicked. The session value survived the panic barrier, so the
    /// connection continues with this error instead of ending.
    #[error("the task stopped unexpectedly; the session was kept")]
    Panicked,
}

impl AppError {
    /// A quota-shaped rejection ended the turn, so another route or account may
    /// serve a continuation. Local failures never count as quota.
    pub fn is_quota(&self) -> bool {
        match self {
            Self::Model(error) => quota_ended_model(error),
            Self::Agent(error) => quota_ended(error),
            _ => false,
        }
    }
}

/// Bounded directory and prefix scans shared by session listing and auto-resume.
const SESSION_SCAN_LIMIT: usize = 10_000;
const SESSION_LIST_PREFIX_BYTES: u64 = 64 * 1024;
/// Tail window for the newest accepted prompt. Activity lives at the end of a
/// long journal, so a prefix scan alone reports every old session as unknown.
const SESSION_LIST_TAIL_BYTES: u64 = 64 * 1024;
const AUTO_RESUME_CANDIDATES: usize = 20;
const AUTO_RESUME_PREFIX_BYTES: u64 = 4 * 1024 * 1024;
/// Detached replies are display-only, so their durable bound matches `pages`.
const MAX_BTW_REPLY: usize = 1024 * 1024;
/// Generated request documents are written outside the journal and remain bounded.
const MAX_REQUEST_REPLY: usize = 1024 * 1024;
/// One-shot instructions for completing a request template from recent context.
const REQUEST_INSTRUCTIONS: &str = "\n\nYou are drafting a detached request document from the conversation above and the request that follows. Complete every heading in the template below, keeping every heading and its order. Ground the content in the recent conversation and the request; do not invent facts, files, commands, or outcomes. Return only the completed Markdown document. Do not wrap the whole document in a code fence.\n\nTemplate:\n";

async fn send_event(events: &mpsc::Sender<AgentEvent>, event: AgentEvent) -> Result<(), AppError> {
    tokio::time::timeout(std::time::Duration::from_secs(3), events.send(event))
        .await
        .map_err(|_| io::Error::other("event consumer stalled"))?
        .map_err(|_| io::Error::other("event consumer disconnected"))?;
    Ok(())
}

pub struct SessionCandidate {
    pub id: String,
    pub path: PathBuf,
    pub modified: SystemTime,
}

impl SessionCandidate {
    fn modified_seconds(&self) -> u64 {
        self.modified
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }
}

fn complete_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split_inclusive(|byte| *byte == b'\n')
        .filter(|line| line.ends_with(b"\n"))
}

fn session_record(line: &[u8]) -> Option<Value> {
    serde_json::from_slice(line).ok()
}

fn session_header(bytes: &[u8]) -> Option<Value> {
    let record = session_record(complete_lines(bytes).next()?)?;
    (record["version"] == 1 && record["entry"]["type"] == "session").then_some(record)
}

fn is_message(record: &Value) -> bool {
    record["entry"]["type"] == "message" || record["type"] == "message"
}

/// Newest first across the canonical `sessions/` directory and legacy journals
/// at the state root. Individual unreadable entries are ignored rather than
/// failing the whole listing; the walk stays bounded. A valid canonical journal
/// shadows a same-identity legacy file.
pub(crate) fn session_candidates(state_dir: &Path) -> Vec<SessionCandidate> {
    all_session_candidates(state_dir)
        .into_iter()
        .filter(|candidate| !crate::trash::contains(state_dir, &candidate.id))
        .collect()
}

pub(crate) fn all_session_candidates(state_dir: &Path) -> Vec<SessionCandidate> {
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    for directory in crate::state::session_directories(state_dir) {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.take(SESSION_SCAN_LIMIT).filter_map(Result::ok) {
            if !entry.file_type().is_ok_and(|file_type| file_type.is_file()) {
                continue;
            }
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .filter(|id| valid_id(id))
            else {
                continue;
            };
            if seen.contains(id) {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            seen.insert(id.to_owned());
            candidates.push(SessionCandidate {
                id: id.to_owned(),
                path,
                modified: metadata.modified().unwrap_or(UNIX_EPOCH),
            });
        }
    }
    candidates.sort_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| right.id.cmp(&left.id))
    });
    candidates
}

fn open_session_readonly(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file: File = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("session is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("session permissions must be owner-only"));
        }
    }
    Ok(file)
}

fn read_session_prefix(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open_session_readonly(path)?
        .take(limit)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Bounded read of the last bytes of a journal. A partial first line is
/// dropped, so every returned line is a complete record.
fn read_session_tail(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    use std::io::{Seek, SeekFrom};
    let mut file = open_session_readonly(path)?;
    let length = file.metadata()?.len();
    let start = length.saturating_sub(limit);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes)?;
    if start > 0 {
        match bytes.iter().position(|byte| *byte == b'\n') {
            Some(index) => {
                bytes.drain(..=index);
            }
            None => bytes.clear(),
        }
    }
    Ok(bytes)
}

/// Pick the newest current-workspace session that already has a message.
/// Bad candidates are skipped and startup falls back to a fresh session.
fn auto_resume_session(config: &Config) -> Option<(String, Session)> {
    let workspace = json!(config.workspace);
    for candidate in session_candidates(&config.state_dir)
        .into_iter()
        .take(AUTO_RESUME_CANDIDATES)
    {
        let Ok(bytes) = read_session_prefix(&candidate.path, AUTO_RESUME_PREFIX_BYTES) else {
            continue;
        };
        let Some(header) = session_header(&bytes) else {
            continue;
        };
        if header["entry"]["workspace"] != workspace {
            continue;
        }
        if !complete_lines(&bytes)
            .skip(1)
            .filter_map(session_record)
            .any(|record| is_message(&record))
        {
            continue;
        }
        let Ok(session) = Session::open_active(&candidate.path) else {
            continue;
        };
        // Automatic startup resume still skips a session with an unfinished
        // tool call; an explicit resume closes that call instead of refusing.
        if session.require_complete_calls().is_err() {
            continue;
        }
        return Some((candidate.id, session));
    }
    None
}

pub struct Application {
    pub config: Config,
    /// Pin the project file list for this application, independent of cache expiry.
    project_snapshot: String,
    pub startup_steps: Vec<(&'static str, u64)>,
    /// Program used for backend workers; kept so a detached application can be
    /// opened with the same worker as this one.
    worker: PathBuf,
    read_only_host: bool,
    read_only_reason: Option<String>,
    /// Mode a session without its own record starts in. It follows the saved setting.
    default_mode: spore_policy::Mode,
    pub environment: Arc<dyn ExecutionEnvironment>,
    agent: Agent,
    provider: Arc<dyn Provider>,
    backend: Arc<dyn spore_policy::ExecutionBackend>,
    context: Arc<ContextManager>,
    session: Session,
    session_id: String,
    auto_resumed: bool,
    history: Vec<Message>,
    /// Resident bytes this process gained while it loaded the active journal and
    /// its derived history. Measured once per open or switch.
    records_rss_bytes: u64,
    modules: Modules,
    jobs: Option<crate::jobs::Manager>,
    workers: Option<Arc<crate::workers::Workers>>,
    delegation: Option<crate::delegation::Pool>,
    guard: Option<Arc<Guard>>,
    approval_policy: spore_policy::approval_policy::Mode,
    questions: crate::questions::Questions,
    approvals: crate::approvals::Approvals,
    tasks: Option<crate::tasks::Tasks>,
    model: spore_models::ModelInfo,
    skills: Vec<crate::resources::SkillSummary>,
    login: Option<interaction::PendingLogin>,
    /// Attachments for the next prompt. They are consumed by that turn.
    pending_images: Vec<spore_models::ImagePart>,
    images_notice_sent: bool,
    image_cache: crate::attachments::Cache,
    primary_provider: Option<spore_models::http::Kind>,
    primary_model: Option<String>,
    primary_endpoint: Option<String>,
    fallback_used: Option<Arc<AtomicUsize>>,
    fallback_routes: Vec<crate::default_models::DefaultModel>,
}
fn temporary_id() -> String {
    format!(
        "{:x}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        std::process::id()
    )
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
pub(crate) fn usage_values(record: &Value) -> Option<(u64, u64, u64, u64)> {
    if record["type"] != "usage" {
        return None;
    }
    let usage = &record["usage"];
    Some((
        usage["input_tokens"].as_u64().unwrap_or(0),
        usage["output_tokens"].as_u64().unwrap_or(0),
        usage["cache_read_tokens"].as_u64().unwrap_or(0),
        usage["cache_write_tokens"].as_u64().unwrap_or(0),
    ))
}
/// Auxiliary compaction and speculation requests are not conversation usage.
pub(crate) fn regular_usage(record: &Value) -> bool {
    record.get("source").and_then(Value::as_str).is_none()
}
#[cfg(test)]
pub(crate) fn usage_totals(records: &[Value]) -> (u64, u64, u64, u64) {
    records
        .iter()
        .filter(|record| regular_usage(record))
        .filter_map(usage_values)
        .fold((0, 0, 0, 0), |(input, output, read, write), next| {
            (
                input.saturating_add(next.0),
                output.saturating_add(next.1),
                read.saturating_add(next.2),
                write.saturating_add(next.3),
            )
        })
}
/// A checkpoint invalidates the previous request's measurement. Its local
/// estimate applies until the next regular provider request reports usage.
#[cfg(test)]
pub(crate) fn last_context_size(records: &[Value]) -> Option<(u64, bool)> {
    for record in records.iter().rev() {
        if record["type"] == "context_checkpoint_reset" {
            return None;
        }
        if record["type"] == "context_checkpoint" {
            return record["context_tokens"]
                .as_u64()
                .map(|tokens| (tokens, true));
        }
        if regular_usage(record)
            && let Some((input, _, read, write)) = usage_values(record)
        {
            let tokens = input.saturating_add(read).saturating_add(write);
            if tokens > 0 {
                return Some((tokens, false));
            }
        }
    }
    None
}

/// Latest measured regular prompt, used by historical page token deltas.
pub(crate) fn last_prompt_tokens(records: &[Value]) -> Option<u64> {
    records
        .iter()
        .filter(|record| regular_usage(record))
        .filter_map(usage_values)
        .map(|(input, _, read, write)| input.saturating_add(read).saturating_add(write))
        .rfind(|tokens| *tokens > 0)
}

/// Snapshot skill metadata is metadata only: never paths or reference text.
fn metadata_text(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|character| !character.is_control())
        .take(limit)
        .collect()
}
fn skills_metadata(skills: &[crate::resources::SkillSummary]) -> Vec<Value> {
    let mut skills: Vec<_> = skills.iter().collect();
    skills.sort_by(|left, right| left.name.cmp(&right.name));
    skills
        .into_iter()
        .map(|skill| {
            json!({
                "name": metadata_text(&skill.name, 64),
                "description": metadata_text(&skill.description, 256),
                "model_invocable": skill.model_invocable,
            })
        })
        .collect()
}

/// One construction path keeps runtime model switches identical to startup.
pub(crate) fn context_manager(provider: Arc<dyn Provider>, config: &Config) -> Arc<ContextManager> {
    Arc::new(
        ContextManager::new(provider)
            .with_context_prune(&config.context_prune)
            .with_compact_reserve_tokens(config.compact_reserve_tokens)
            .with_compact_threshold_percent(config.compact_threshold_percent)
            .with_compact_after_tokens(config.compact_after_tokens)
            .with_compact_background(config.compact_background)
            .with_compact_parallel_prepare(config.compact_parallel_prepare)
            .with_compact_keep_recent_tokens(config.compact_keep_recent_tokens)
            .with_compact_summary_tokens(config.compact_summary_tokens)
            .with_stale_tool_chars(config.stale_tool_chars),
    )
}

/// Inert provider used until an operator selects a live route. It never
/// performs I/O; a guarded turn fails before reaching `stream`.
pub struct UnconfiguredProvider;

#[async_trait]
impl Provider for UnconfiguredProvider {
    fn model(&self) -> ModelInfo {
        ModelInfo {
            id: "none".into(),
            context_tokens: 32_000,
            output_tokens: 4096,
            tools: false,
        }
    }

    async fn stream(
        &self,
        _request: Request,
        _events: mpsc::Sender<ModelEvent>,
        _cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        Err(ModelError::Invalid("no model selected".into()))
    }
}

fn route_provider(
    config: &Config,
    kind: spore_models::http::Kind,
    model: &str,
    endpoint: Option<String>,
) -> Result<Arc<dyn Provider>, AppError> {
    if kind.subscription() {
        let store = crate::state::credential_store(&config.state_dir);
        return Ok(Arc::new(
            SubscriptionProvider::new(kind, model.into(), store, endpoint)?
                .with_rotation(config.default_models.is_some() || config.provider_rotation)
                .with_reasoning(config.reasoning_effort)?,
        ));
    }
    let compatible_endpoint = (kind == spore_models::http::Kind::OpenAiCompatible)
        .then(|| interaction::compatible_endpoint(config))
        .flatten();
    let mut config = config.clone();
    config.provider = Some(kind);
    config.model = Some(model.into());
    config.endpoint = endpoint.or(compatible_endpoint);
    config.provider_rotation |= config.default_models.is_some();
    Ok(Arc::new(providers::ApiKeyProvider::new(config)?))
}

/// Build one stateless API route without an agent, history, or fallback chain.
pub fn api_proxy_provider(config: &Config, route: &str) -> Result<Arc<dyn Provider>, AppError> {
    let mut config = config.clone();
    let pinned = config.pinned_model.as_ref().map(|route| route.label());
    let route = pinned.as_deref().unwrap_or(route);
    if route != "current" {
        let selected = crate::roles::RoleRoute::parse(route).map_err(AppError::Config)?;
        if config.provider != Some(selected.provider) {
            config.endpoint = None;
        }
        config.provider = Some(selected.provider);
        config.model = Some(selected.model);
        config.reasoning_effort = None;
    }
    let kind = config
        .provider
        .ok_or_else(|| AppError::Config("select a model before enabling API requests".into()))?;
    if config.model_id().is_empty() {
        return Err(AppError::Config(
            "select a model before enabling API requests".into(),
        ));
    }
    if config.api_proxy.reasoning_level != "default" {
        config.reasoning_effort = Some(
            serde_json::from_value(serde_json::json!(config.api_proxy.reasoning_level))
                .map_err(|_| AppError::Config("Invalid proxy reasoning level".into()))?,
        );
    }
    config.default_models = None;
    route_provider(&config, kind, config.model_id(), config.endpoint.clone())
}

type ProviderBundle = (
    Arc<dyn Provider>,
    Option<Arc<AtomicUsize>>,
    Vec<crate::default_models::DefaultModel>,
);

fn provider(config: &Config) -> Result<ProviderBundle, AppError> {
    let mut config = config.clone();
    config.resolve_reasoning();
    if let Some(path) = &config.script {
        if config.reasoning_effort.is_some() {
            return Err(AppError::Config(
                "scripted providers do not support reasoning effort".into(),
            ));
        }
        let metadata = std::fs::metadata(path)?;
        if metadata.len() > 2 * 1024 * 1024 {
            return Err(AppError::Config("provider script exceeds 2 MiB".into()));
        }
        let steps: Vec<Step> = serde_json::from_slice(&std::fs::read(path)?)
            .map_err(|_| AppError::Config("invalid provider script".into()))?;
        return Ok((Arc::new(ScriptedProvider::new(steps)), None, vec![]));
    }
    if let Some(pinned) = &config.pinned_model {
        let endpoint = (config.provider == Some(pinned.provider))
            .then(|| config.endpoint.clone())
            .flatten();
        let primary = route_provider(&config, pinned.provider, &pinned.model, endpoint)?;
        return Ok((primary, None, vec![]));
    }
    let Some(kind) = config.provider else {
        return Ok((Arc::new(UnconfiguredProvider), None, vec![]));
    };
    let primary = route_provider(&config, kind, config.model_id(), config.endpoint.clone())?;
    let defaults = config.effective_default_models();
    let routes: Vec<_> = defaults.routes().map(|(_, route)| route.clone()).collect();
    let Some(current) = routes
        .iter()
        .position(|route| route.provider == kind && route.model == config.model_id())
    else {
        return Ok((primary, None, vec![]));
    };
    let mut providers = vec![primary];
    let mut available = vec![crate::default_models::DefaultModel {
        provider: kind,
        model: config.model_id().into(),
        thinking: config.reasoning_effort,
    }];
    let mut roles = vec![slot_name(&defaults, kind, config.model_id())];
    let mut thinkings = vec![config.reasoning_effort];
    for route in routes.into_iter().skip(current + 1) {
        if available
            .iter()
            .any(|prior| prior.provider == route.provider && prior.model == route.model)
            || !route_available(route.provider, &config.state_dir)
        {
            continue;
        }
        let thinking = crate::reasoning::resolve_reasoning_effort_for_endpoint(
            route.provider,
            &config.state_dir,
            &route.model,
            route.thinking,
            (route.provider == kind)
                .then_some(config.endpoint.as_deref())
                .flatten(),
        );
        let mut route_config = config.clone();
        route_config.reasoning_effort = thinking;
        let endpoint = (route.provider == kind)
            .then(|| config.endpoint.clone())
            .flatten();
        providers.push(route_provider(
            &route_config,
            route.provider,
            &route.model,
            endpoint,
        )?);
        available.push(crate::default_models::DefaultModel {
            provider: route.provider,
            model: route.model.clone(),
            thinking,
        });
        roles.push(slot_name(&defaults, route.provider, &route.model));
        thinkings.push(thinking);
    }
    if providers.len() == 1 {
        return Ok((providers.remove(0), None, vec![]));
    }
    let (provider, used) = QuotaFallbackProvider::chain(providers);
    let provider = provider
        .with_provider_ids(available.iter().map(|route| route.provider).collect())
        .with_roles(roles)
        .with_thinking(thinkings);
    Ok((Arc::new(provider), Some(used), available))
}
fn slot_name(
    defaults: &crate::default_models::DefaultModels,
    provider: spore_models::http::Kind,
    model: &str,
) -> &'static str {
    defaults
        .routes()
        .find(|(_, route)| route.provider == provider && route.model == model)
        .map(|(slot, _)| slot)
        .unwrap_or("route")
}

fn route_available(kind: spore_models::http::Kind, state_dir: &Path) -> bool {
    let environment = std::env::var(kind.api_key_variable()).ok();
    if !crate::model_discovery::configured(kind, state_dir, environment.as_deref()) {
        return false;
    }
    // A provider-reported exhausted window keeps the route out of rotation until
    // it resets, so startup and automatic switching pick a route that can serve
    // instead of spending a rejected request per cooldown.
    crate::state::credential_store(state_dir)
        .has_quota(kind.credential_id(), spore_models::auth::now())
        .unwrap_or(true)
}

fn quota_model(error: &ModelError) -> bool {
    match error {
        ModelError::Quota => true,
        ModelError::RetryExhausted { source, .. } => quota_model(source),
        _ => false,
    }
}

/// Quota-shaped failures that end the turn. A provider can report exhaustion as
/// an in-band rate-limit rejection after the stream opened, so that status also
/// counts. Those rejections may follow partial output, so they move the next
/// turn instead of replaying the request on another route.
fn quota_ended(error: &AgentError) -> bool {
    matches!(error, AgentError::Model(error) if quota_ended_model(error))
}

fn quota_ended_model(error: &ModelError) -> bool {
    match error {
        ModelError::Quota => true,
        ModelError::ProviderRejected { status, .. } => matches!(status, 402 | 429),
        ModelError::RetryExhausted { source, .. } => quota_ended_model(source),
        _ => false,
    }
}

/// The selected route could not serve the request at admission, so no model
/// output or tool effect exists to duplicate.
fn route_unavailable(error: &AgentError) -> bool {
    matches!(error, AgentError::Model(error) if error.is_route_unavailable())
}

/// Omit images from a local history copy when the selected route cannot carry
/// them. Returns the omitted count only when the user still needs one notice.
fn omit_unsupported_images(
    supported: bool,
    notice_sent: &mut bool,
    history: &mut [Message],
) -> Option<usize> {
    if supported {
        *notice_sent = false;
        return None;
    }
    let omitted = history
        .iter_mut()
        .map(|message| std::mem::take(&mut message.images).len())
        .sum();
    if omitted == 0 || *notice_sent {
        return None;
    }
    *notice_sent = true;
    Some(omitted)
}

fn omitted_images_notice(count: usize) -> String {
    format!(
        "{count} image attachment{} from earlier turns {} omitted because the selected route does not accept image input.",
        if count == 1 { "" } else { "s" },
        if count == 1 { "was" } else { "were" },
    )
}

/// The side completion answers from the conversation, so its history keeps prose
/// only. Tool calls and their outputs teach a model to keep calling tools even
/// though the side request advertises none, and DeepSeek models then emit their
/// raw tool-call envelope as text. The journal keeps the full seeded context; only
/// the request is filtered.
fn side_history(history: &[Message]) -> Vec<Message> {
    history
        .iter()
        .filter(|message| message.role != "tool")
        .filter(|message| !message.text.trim().is_empty() || !message.images.is_empty())
        .map(|message| {
            let mut message = message.clone();
            message.tool_calls.clear();
            message.tool_call_id = None;
            message.is_error = false;
            message.provider_data = None;
            message
        })
        .collect()
}

/// Consume the route index used by a completed request; zero means no fallback.
fn take_quota_fallback(flag: &Option<Arc<AtomicUsize>>) -> usize {
    flag.as_ref()
        .map_or(0, |used| used.swap(0, Ordering::SeqCst))
}

fn reset_quota_fallback(flag: &Option<Arc<AtomicUsize>>) {
    if let Some(used) = flag {
        used.store(0, Ordering::SeqCst);
    }
}

/// Detached side calls have no promotion sink here, so compaction resets the
/// flag on every exit instead of letting it redirect the next main turn.
struct ResetQuotaFallbackOnDrop(Option<Arc<AtomicUsize>>);

impl Drop for ResetQuotaFallbackOnDrop {
    fn drop(&mut self) {
        reset_quota_fallback(&self.0);
    }
}

/// Execution profile shared by every backend. The workspace remains a
/// writable bind at `/workspace`; `sandbox_network` only changes networking.
fn execution_profile(config: &Config, session: Option<&str>) -> ExecutionProfile {
    // A stored per-session choice wins over the configured backend.
    let backend = effective_backend(config, session);
    let inherit = backend == "none" && config.inherit_environment;
    // Backend none already runs shell commands on the host, so file tools may
    // reach host paths too. Read-only host inspection stays confined.
    let host_paths = backend == "none" && !config.read_only_host();
    let (mut environment, home) = if backend == "none" {
        (config.shell_environment.clone(), config.shell_home.clone())
    } else {
        // Host shell paths are not mounted into sandbox backends, and each
        // sandbox backend keeps its own non-inherited environment policy.
        (BTreeMap::new(), None)
    };
    for (key, value) in crate::git_identity::resolve(&config.workspace, &config.git).environment() {
        environment.insert(key.into(), value);
    }
    ExecutionProfile {
        workspace: config.workspace.clone(),
        read_only_roots: config.read_only_roots.clone(),
        inherit_environment: inherit,
        host_paths,
        // The visible home is a Bubblewrap mount, so other backends ignore it.
        read_only_home: backend == "bubblewrap" && config.sandbox_read_only_home,
        environment,
        shared_environment: config.shared_environment.clone(),
        home,
        // One directory per session owns every temporary directory created for
        // it, so `/storage clean` can delete the scratch with the session.
        scratch: session.map(|id| crate::state::shell_dir(&config.state_dir).join(id)),
        network: config.sandbox_network,
        quota: config.quota,
        // Two simple settings: a core count and a memory bound. Zero means no
        // limit. A value this host cannot enforce refuses the command.
        limits: spore_policy::limits::Limits::from_settings(
            config.sandbox_cpu_cores,
            config.sandbox_memory_mb,
        ),
        // The host measures the scratch of a session and ends a command that
        // passes this bound. Zero means no limit.
        scratch_limit_mb: config.sandbox_scratch_mb,
        writable_roots: config.writable_roots(),
        // The sandbox mounts the download folder read-only, so the guard asks
        // before an interpreter runs a file from it.
        download_dir: Some(config.download_dir()),
        deny_paths: config.deny_paths().0,
        deny_home: std::env::var_os("HOME").map(PathBuf::from),
        ..Default::default()
    }
}

/// Backend that runs for one session. A stored per-session choice wins over
/// `config.backend`, so two sessions can use different sandboxes.
fn effective_backend(config: &Config, session: Option<&str>) -> String {
    session
        .and_then(|id| crate::session_scope::backend(&config.state_dir, id))
        .unwrap_or_else(|| config.backend.clone())
}

/// Workspace-relative attachment labels. Absolute host paths, control
/// characters, and parent traversal are never shown.
fn visible_image_labels(message: &Message) -> Vec<&str> {
    message
        .images
        .iter()
        .filter_map(|image| image.source.as_deref())
        .filter(|source| {
            !source.is_empty()
                && source.len() <= 1024
                && !source.chars().any(char::is_control)
                && !source.starts_with('/')
                && !source.split('/').any(|part| part == "..")
        })
        .take(spore_models::MAX_IMAGES_PER_MESSAGE)
        .collect()
}

/// Compaction settings while a batch of changes is applied.
struct CompactionValues {
    reserve: usize,
    percent: usize,
    after: usize,
    background: bool,
    parallel: bool,
    keep_recent: usize,
    summary_tokens: usize,
}

impl CompactionValues {
    /// Apply one change. Other keys and values of the wrong type are ignored.
    fn apply(&mut self, key: &str, value: &serde_json::Value) {
        use crate::config::{
            MAX_COMPACT_AFTER_TOKENS, MAX_COMPACT_RESERVE_TOKENS, MAX_COMPACT_SUMMARY_TOKENS,
            MAX_COMPACT_THRESHOLD_PERCENT, MIN_COMPACT_THRESHOLD_PERCENT,
        };
        match key {
            "compact_reserve_tokens" => {
                if let Some(tokens) = value.as_u64() {
                    self.reserve = tokens.min(MAX_COMPACT_RESERVE_TOKENS as u64) as usize;
                }
            }
            "compact_threshold_percent" => {
                if let Some(value) = value.as_u64() {
                    self.percent = value.clamp(
                        MIN_COMPACT_THRESHOLD_PERCENT as u64,
                        MAX_COMPACT_THRESHOLD_PERCENT as u64,
                    ) as usize;
                }
            }
            "compact_after_tokens" => {
                if let Some(tokens) = value.as_u64() {
                    self.after = tokens.min(MAX_COMPACT_AFTER_TOKENS as u64) as usize;
                }
            }
            "compact_parallel_prepare" => {
                if let Some(enabled) = value.as_bool() {
                    self.parallel = enabled;
                }
            }
            "compact_background" => {
                if let Some(enabled) = value.as_bool() {
                    self.background = enabled;
                }
            }
            "compact_keep_recent_tokens" => {
                if let Some(tokens) = value.as_u64() {
                    self.keep_recent = tokens.min(MAX_COMPACT_AFTER_TOKENS as u64) as usize;
                }
            }
            "compact_summary_tokens" => {
                if let Some(tokens) = value.as_u64() {
                    self.summary_tokens = tokens.min(MAX_COMPACT_SUMMARY_TOKENS as u64) as usize;
                }
            }
            _ => {}
        }
    }
}

impl Application {
    /// Path of the worker program this application was opened with.
    pub fn worker(&self) -> &std::path::Path {
        &self.worker
    }

    /// Identifier of the session this application owns.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Copy the caller's conversation into this session so detached work starts
    /// from the same context instead of an empty transcript. Only model
    /// messages are copied: recovery, steering and page metadata belong to the
    /// source session and must not be duplicated. The last message is trimmed
    /// back to the newest completed answer, so a turn that is still in flight
    /// never leaks half-written tool traffic into the copy.
    pub fn seed_context(&mut self, messages: &[Message]) -> Result<usize, AppError> {
        let answered = messages
            .iter()
            .rposition(|message| message.role == "assistant" && message.tool_calls.is_empty())
            .map_or(0, |index| index + 1);
        let mut seeded = 0;
        for message in &messages[..answered] {
            self.session
                .append(json!({"type":"message","message":message}))?;
            seeded += 1;
        }
        Ok(seeded)
    }

    /// Select an available default unless a script or explicit override owns the route.
    fn select_available_default(
        config: &mut Config,
        defaults: &crate::default_models::DefaultModels,
    ) {
        if config.script.is_some() || config.default_model_override || config.pinned_model.is_some()
        {
            return;
        }
        let route = defaults
            .routes()
            .find(|(_, route)| route_available(route.provider, &config.state_dir))
            .or_else(|| defaults.routes().next())
            .map(|(_, route)| route);
        let Some(route) = route else {
            if config.default_models.is_some() {
                config.provider = None;
                config.model = None;
                config.reasoning_effort = None;
            }
            return;
        };
        let materialize_model = config.default_models.is_some()
            || config.model.is_some()
            || config.provider != Some(route.provider)
            || config.model_id() != route.model;
        if config.provider != Some(route.provider) {
            config.endpoint = None;
        }
        config.provider = Some(route.provider);
        if materialize_model {
            config.model = Some(route.model.clone());
        }
        config.reasoning_effort = route.thinking;
    }

    /// Choose the starting model route. Returns the primary provider, model,
    /// and endpoint that the configuration named before any override.
    fn select_route(
        config: &mut Config,
    ) -> (
        Option<spore_models::http::Kind>,
        Option<String>,
        Option<String>,
    ) {
        let defaults = config.effective_default_models();
        if config.default_models.is_none() {
            config.launch_default_models = Some(defaults.clone());
        }
        let first = (!config.default_model_override)
            .then(|| defaults.routes().next().map(|(_, route)| route))
            .flatten();
        let primary_provider = first.map(|route| route.provider).or(config.provider);
        let primary_model = first
            .map(|route| route.model.clone())
            .or_else(|| config.provider.map(|_| config.model_id().to_owned()));
        // The first default may belong to a different provider than the
        // configured endpoint. Never restore that endpoint onto the default.
        let primary_endpoint = (primary_provider == config.provider)
            .then(|| config.endpoint.clone())
            .flatten();
        if let Some(pinned) = &config.pinned_model {
            if config.provider != Some(pinned.provider) {
                config.endpoint = None;
            }
            config.provider = Some(pinned.provider);
            config.model = Some(pinned.model.clone());
        }
        // Known quota cooldowns are handled without making a billed probe.
        Self::select_available_default(config, &defaults);
        config.resolve_reasoning();
        (primary_provider, primary_model, primary_endpoint)
    }

    /// Open the resumed session, the newest session when auto-resume applies,
    /// or a new one. The flag tells whether auto-resume attached.
    fn open_session(
        config: &Config,
        resume: Option<&str>,
    ) -> Result<(String, Session, bool), AppError> {
        match resume {
            Some(id) => {
                if !valid_id(id) {
                    return Err(AppError::Config("invalid session identifier".into()));
                }
                if crate::trash::contains(&config.state_dir, id) {
                    return Err(AppError::Config(
                        "session is in trash; restore it with /session trash".into(),
                    ));
                }
                let path = crate::state::session_path(&config.state_dir, id);
                if !path.is_file() {
                    return Err(AppError::Config("session does not exist".into()));
                }
                Ok((id.to_owned(), Session::open_active(&path)?, false))
            }
            None if config.auto_resume && config.script.is_none() => {
                match auto_resume_session(config) {
                    Some((id, session)) => Ok((id, session, true)),
                    None => {
                        let (id, session) = names::create(&config.sessions_dir())?;
                        Ok((id, session, false))
                    }
                }
            }
            None => {
                let (id, session) = names::create(&config.sessions_dir())?;
                Ok((id, session, false))
            }
        }
    }

    /// Build the sandbox backend that the configuration names.
    fn build_backend(
        config: &Config,
        worker: PathBuf,
        backend_name: &str,
    ) -> Result<Box<dyn spore_policy::ExecutionBackend>, AppError> {
        if !matches!(backend_name, "bubblewrap" | "docker" | "podman") {
            return Ok(select_backend_with_worker(backend_name, worker)?);
        }
        let mut backend = spore_policy::bubblewrap::BubblewrapBackend::with_scan_limit(
            worker,
            config.sandbox_scan_limit,
        )?;
        if backend_name != "bubblewrap" {
            backend = backend.with_container(spore_policy::container::Runtime::new(
                backend_name,
                config
                    .container_image
                    .as_deref()
                    .ok_or_else(|| AppError::Config("container image is required".into()))?,
            )?);
        }
        Ok(Box::new(backend))
    }

    fn has_tool(config: &Config, name: &str) -> bool {
        config.tools.iter().any(|tool| tool == name)
    }

    fn launch_approval_mode(config: &Config) -> spore_policy::approval_policy::Mode {
        let preferred = if config.read_only_host {
            config.approval_policy
        } else {
            config.launch_approval_policy()
        };
        preferred.unwrap_or_else(|| crate::approval_policy::load(&config.state_dir))
    }

    fn initialize_session(config: Config, session: &mut Session) -> Result<Config, AppError> {
        if session.record_count() != 0 {
            let mut config = interaction::session_config(&config, session.records())?;
            config.resolve_reasoning();
            return Ok(config);
        }
        session.append(
            json!({"type":"session","workspace":config.workspace,"page_context_version":1}),
        )?;
        if config.script.is_none() && config.provider.is_some() {
            session.append(json!({"type":"model","provider":config.provider,"model":config.model_id(),"thinking":config.reasoning_effort,"pinned":config.pinned_model.is_some()}))?;
        }
        Ok(config)
    }

    fn configured_tools(
        config: &Config,
        tasks: &Option<crate::tasks::Tasks>,
        questions: &crate::questions::Questions,
        workers: &Option<Arc<crate::workers::Workers>>,
    ) -> Vec<Arc<dyn spore_agent::Tool>> {
        let mut tools: Vec<_> = spore_tools::builtins()
            .into_iter()
            .filter(|tool| config.tools.contains(&tool.definition().name))
            .collect();
        if config.read_only_host {
            tools.push(spore_tools::inspect());
        }
        if let Some(tasks) = tasks {
            tools.push(Arc::new(tasks.clone()));
        }
        if Self::has_tool(config, "ask_user_question") {
            tools.push(Arc::new(questions.clone()));
        }
        if Self::has_tool(config, "debugger") {
            tools.push(Arc::new(crate::debugger::Debugger::new(config.clone())));
        }
        if Self::has_tool(config, "browser") {
            tools.push(Arc::new(crate::browser::Browser::new(config.clone())));
        }
        if let Some(workers) = workers {
            tools.push(Arc::new(crate::workers::CodeWorker::new(workers.clone())));
        }
        if Self::has_tool(config, "lsp") {
            tools.push(Arc::new(crate::lsp::Lsp::new(config.clone())));
        }
        if Self::has_tool(config, "mcp") {
            tools.push(Arc::new(crate::mcp::Mcp::new(config.clone())));
        }
        if Self::has_tool(config, "resources") {
            tools.push(Arc::new(crate::resources::Resources::new(config.clone())));
        }
        for (name, search) in [("web_search", true), ("url_context", false)] {
            if Self::has_tool(config, name) {
                tools.push(Arc::new(crate::web::Web {
                    search,
                    enabled: config.web_network,
                }));
            }
        }
        tools
    }

    fn open_guard(
        config: &Config,
        approval_policy: spore_policy::approval_policy::Mode,
    ) -> Result<Option<Arc<Guard>>, AppError> {
        let guard = Guard::new(config.guard_policy()).map_err(AppError::Config)?;
        guard.set_approval_policy(if config.read_only_host {
            spore_policy::approval_policy::Mode::Strict
        } else {
            approval_policy
        });
        Ok(Some(Arc::new(guard)))
    }

    pub async fn open(
        mut config: Config,
        worker: PathBuf,
        resume: Option<&str>,
    ) -> Result<Self, AppError> {
        let mut started = std::time::Instant::now();
        let mut startup_steps = Vec::new();
        let mut mark = |name| {
            let now = std::time::Instant::now();
            startup_steps.push((name, now.duration_since(started).as_millis() as u64));
            started = now;
        };
        let worker_path = worker.clone();
        config.resolve_reasoning();
        config.validate().map_err(AppError::Config)?;
        config.prepare_state()?;
        // User approval preferences are independent of forced read-only tools.
        // The read-only guard retains strict enforcement below.
        let approval_policy = Self::launch_approval_mode(&config);
        // Build the guard after state preparation so relative workspace and
        // read-only roots are checked against their canonical paths.
        let guard = Self::open_guard(&config, approval_policy)?;
        let _ = crate::attachments::prune_session_images(&config.sessions_dir());
        mark("State and guard preparation");
        let (primary_provider, primary_model, primary_endpoint) = Self::select_route(&mut config);
        mark("Model route selection");
        // The session is reserved before the backend starts so the execution
        // profile can name the scratch directory that the session owns.
        let resident_before = crate::memory::rss_bytes(std::process::id()).unwrap_or(0);
        let (id, mut session, auto_resumed) = Self::open_session(&config, resume)?;
        mark("Session open");
        let default_mode = config.mode;
        let session_backend = effective_backend(&config, Some(&id));
        let backend: Arc<dyn spore_policy::ExecutionBackend> =
            Arc::from(Self::build_backend(&config, worker, &session_backend)?);
        let profile = execution_profile(&config, Some(&id));
        let environment = backend.create(profile.clone()).await?;
        mark("Execution environment");
        config = Self::initialize_session(config, &mut session)?;
        config.resolve_reasoning();
        let (provider, fallback_used, fallback_routes) = provider(&config)?;
        if session.records()[0]["workspace"] != json!(config.workspace) {
            return Err(AppError::Config(
                "session belongs to another workspace".into(),
            ));
        }
        mark("Provider setup");
        let history = session.history()?;
        let records_rss_bytes = crate::memory::rss_bytes(std::process::id())
            .unwrap_or(0)
            .saturating_sub(resident_before);
        mark("History load");
        let jobs = if Self::has_tool(&config, "jobs") {
            Some(crate::jobs::Manager::open(
                config.state_dir.clone(),
                &id,
                environment.clone(),
            )?)
        } else {
            None
        };
        let tasks = if Self::has_tool(&config, "todo") {
            Some(crate::tasks::Tasks::open(config.state_dir.clone(), &id)?)
        } else {
            None
        };
        let questions = crate::questions::Questions::new(&id);
        let workers = Self::has_tool(&config, "code_worker")
            .then(|| Arc::new(crate::workers::Workers::new(environment.clone())));
        let mut tools = Self::configured_tools(&config, &tasks, &questions, &workers);
        if let Some(jobs) = &jobs {
            tools.push(Arc::new(crate::jobs::JobTool::new(
                jobs.handle(),
                ToolPolicy::new(config.mode, config.tools.clone()),
            )));
        }
        let delegation = if config.delegation_enabled {
            let pool = crate::delegation::Pool::new(
                config.clone(),
                backend.clone(),
                provider.clone(),
                &id,
            )?;
            tools.push(Arc::new(crate::delegation::Delegate(pool.clone())));
            Some(pool)
        } else {
            None
        };
        let mut tools = crate::diagnostics::wrap(&config, tools);
        if let Some(jobs) = &jobs
            && Self::has_tool(&config, "checks")
        {
            let checks = crate::checks::Checks::new(config.clone(), jobs.handle());
            tools = crate::checks::wrap(&checks, tools);
            tools.push(Arc::new(checks));
        }
        let mut modules = Modules::shipped()?;
        let tools = modules.activate(&config.modules, &tools).await?;
        let tools = match crate::discovery::configure(tools, &config.effective_deferred_tools()) {
            Ok(tools) => tools,
            Err(error) => {
                if let Err(cleanup) = modules.shutdown().await {
                    return Err(spore_policy::ExecutionError::Failed(format!(
                        "{error}; module cleanup also failed: {cleanup}"
                    ))
                    .into());
                }
                return Err(error.into());
            }
        };
        let model = provider.model();
        let context = context_manager(provider.clone(), &config);
        let policy = ToolPolicy::new(config.mode, config.effective_tools())
            .with_guard(
                PermissionMode::Guarded,
                guard.as_ref().expect("guard").clone(),
            )
            .with_profile(Arc::new(spore_policy::approval_profile::Profile::open(
                &config.state_dir,
            )));
        let approvals = crate::approvals::Approvals::with_grants(
            &id,
            &json!({"mode":config.mode,"tools":config.effective_tools(),"backend":config.backend,"delegation_enabled":config.delegation_enabled,"max_subagents":config.max_subagents}),
            Arc::new(crate::approval_grants::open(
                &config.state_dir,
                &config.workspace,
            )),
        );
        let mut agent = Agent::new(provider.clone(), tools, environment.clone(), policy)?
            .with_retries(config.provider_retries)?
            .with_context(context.clone());
        agent.set_reasoning_trace(config.reasoning_trace);
        // Download tools require approval even when ordinary approvals are off.
        agent = agent.with_approvals(Arc::new(approvals.clone()));
        mark("Tools and modules");
        // Discovery failure degrades to no completion metadata; it never blocks
        // startup. Metadata is cached once and ordered for deterministic output.
        let mut skills = crate::resources::Resources::new(config.clone())
            .skills()
            .unwrap_or_default();
        skills.sort_by(|left, right| left.name.cmp(&right.name));
        let project_snapshot = crate::prompt::project_snapshot(&config.workspace);
        mark("Workspace context");
        let open = Self {
            project_snapshot,
            startup_steps,
            read_only_host: config.read_only_host(),
            read_only_reason: config.read_only_reason().map(str::to_owned),
            default_mode,
            config,
            worker: worker_path,
            environment,
            agent,
            provider,
            backend: backend.clone(),
            context,
            session,
            session_id: id,
            auto_resumed,
            history,
            records_rss_bytes,
            modules,
            jobs,
            workers,
            delegation,
            guard,
            approval_policy,
            questions,
            approvals,
            tasks,
            model,
            skills,
            login: None,
            pending_images: Vec::new(),
            images_notice_sent: false,
            image_cache: crate::attachments::Cache::new(),
            primary_provider,
            primary_model,
            primary_endpoint,
            fallback_used,
            fallback_routes,
        };
        // Startup holds every skill, module, and journal copy at once. The live
        // set is smaller, so return the peak pages before the first turn.
        crate::memory::release_free_memory();
        Ok(open)
    }

    /// Open an application that must never attach to a session another agent
    /// owns. Interactive launches pass `--auto-resume`, which makes `open`
    /// resume the newest session in the workspace; a detached side agent that
    /// did that would append its question and answer to the journal and page the
    /// primary agent is writing. `open_detached` always starts a new session.
    pub async fn open_detached(mut config: Config, worker: PathBuf) -> Result<Self, AppError> {
        config.auto_resume = false;
        Self::open(config, worker, None).await
    }

    /// Open a detached side application on an existing side session so a later
    /// `/btw` continues the same detached context. The session is named
    /// explicitly, so auto-resume still cannot attach to a primary journal.
    pub async fn open_detached_session(
        mut config: Config,
        worker: PathBuf,
        session: &str,
    ) -> Result<Self, AppError> {
        config.auto_resume = false;
        Self::open(config, worker, Some(session)).await
    }
    pub fn registered_tools(&self) -> Vec<String> {
        self.agent.registered_tools()
    }
    pub fn approvals(&self) -> crate::approvals::Approvals {
        self.approvals.clone()
    }
    pub fn steering(&self) -> Arc<spore_agent::steering::Steering> {
        self.agent.steering()
    }
    pub fn tasks(&self) -> Option<crate::tasks::Tasks> {
        self.tasks.clone()
    }
    pub fn questions(&self) -> crate::questions::Questions {
        self.questions.clone()
    }
    pub fn list_jobs(&self, session: Option<&str>) -> Result<Value, AppError> {
        let jobs = crate::jobs::list(&self.config.state_dir, session)?;
        Ok(json!({"jobs":jobs}))
    }
    pub fn list_agents(&self, session: Option<&str>) -> Result<Value, AppError> {
        let agents = crate::delegation::list(&self.config.state_dir, session)?;
        Ok(json!({"agents":agents}))
    }
    pub fn agent_detail(&self, session: &str, agent: &str) -> Result<Value, AppError> {
        let (summary, transcript) =
            crate::delegation::detail(&self.config.state_dir, session, agent)?;
        Ok(json!({"agent":summary,"transcript":transcript}))
    }
    pub fn job_handle(&self) -> Option<crate::jobs::Handle> {
        self.jobs.as_ref().map(crate::jobs::Manager::handle)
    }
    pub fn display_records(&self) -> &[Value] {
        self.session.records()
    }
    /// Reader for the archived records that `display_records` holds as stubs.
    pub fn display_archive(&self) -> Option<crate::sessions::ArchiveReader> {
        self.session.archive().cloned()
    }
    /// Bounded memory report of the active session. Read-only.
    pub fn memory_report(&self) -> Result<Value, AppError> {
        let journal = self
            .config
            .sessions_dir()
            .join(format!("{}.jsonl", self.session_id()));
        let records = self.session.records();
        let pages = crate::pages::page_bounds(records).len();
        let mut report = crate::memory::report(self.session_id(), &journal, records, pages);
        report["records_rss_bytes"] = json!(self.records_rss_bytes);
        // The peak never falls, so the report can show the worst moment as well
        // as the current size.
        if let Some(peak) = crate::memory::peak_rss_bytes(std::process::id()) {
            report["peak_rss_bytes"] = json!(peak);
        }
        Ok(report)
    }
    /// A writer for the session journal that stays usable while a turn owns
    /// this application. It stops working after the session changes.
    pub fn journal_handle(&self) -> crate::sessions::JournalHandle {
        self.session.handle()
    }
    /// Merge records a journal handle wrote while a turn owned the application.
    pub fn sync_journal(&mut self) {
        self.session.sync_external();
    }
    /// The approval guard. It stays usable while a turn owns the application.
    pub fn guard_handle(&self) -> Option<Arc<Guard>> {
        self.guard.clone()
    }
    /// The live tool policy of the agent. A host can tighten it during a turn.
    pub fn policy_handle(&self) -> Arc<std::sync::RwLock<spore_policy::ToolPolicy>> {
        self.agent.policy_handle()
    }
    /// The setting that stores a fallback route, and its new value. The key
    /// matches what `set_fallback` saves, so a deferred change persists the same
    /// way an immediate one does.
    pub fn fallback_setting(
        config: &Config,
        route: Option<&crate::roles::RoleRoute>,
    ) -> (String, Value) {
        match config.default_models.as_ref() {
            Some(defaults) => {
                let secondary = route.map(|route| {
                    let thinking = defaults
                        .secondary
                        .as_ref()
                        .filter(|prior| {
                            prior.provider == route.provider && prior.model == route.model
                        })
                        .and_then(|prior| prior.thinking);
                    crate::default_models::DefaultModel {
                        provider: route.provider,
                        model: route.model.clone(),
                        thinking,
                    }
                });
                ("default_models.secondary".into(), json!(secondary))
            }
            None => (
                "fallback".into(),
                route.map_or(Value::Null, |route| json!(route.label())),
            ),
        }
    }
    pub fn set_favorite(
        &mut self,
        update: spore_protocol::FavoriteUpdate,
    ) -> Result<Value, AppError> {
        if update.session != self.session_id {
            return Err(AppError::Config("stale favorite session identity".into()));
        }
        let archive = self.session.archive().cloned();
        let page = crate::pages::set_favorite_with_archive(
            &mut self.session,
            archive.as_ref(),
            update.prompt_id,
            update.favorite,
        )?;
        Ok(json!({"session_id":self.session_id,"page":page}))
    }
    /// Fork the current journal through one completed page and switch to the
    /// new branch. The source session remains untouched.
    pub async fn branch_session(
        &mut self,
        page: u64,
        label: Option<&str>,
    ) -> Result<Value, AppError> {
        // A stub never reaches a branch: the fork copies the original records.
        let records = self.session.full_records()?;
        let fork = crate::branching::fork_records(
            &self.config.state_dir,
            &self.session_id,
            &records,
            page,
            label,
        )?;
        drop(records);
        self.switch_session(Some(&fork.session)).await?;
        let mut snapshot = self.snapshot();
        snapshot["branch"] = json!({
            "session": fork.session,
            "source": fork.source,
            "page": fork.page,
            "prompt_id": fork.prompt_id,
            "records": fork.records,
            "label": fork.label,
            "tools_replayed": false,
        });
        Ok(snapshot)
    }

    /// Bounded session tree metadata. The caller supplies the visible journal
    /// so an active turn can still be inspected without reopening the lock.
    pub fn session_tree(&self, records: &[Value], active: bool) -> Result<Value, AppError> {
        Ok(crate::branching::tree(
            &self.config.state_dir,
            &self.session_id,
            records,
            active,
        )?)
    }

    /// Which configured slot the active route currently occupies. The footer
    /// uses this contract for its primary/fallback badge.
    pub fn route_role(&self) -> &'static str {
        if self.config.provider.is_none() {
            return "none";
        }
        if let Some(defaults) = &self.config.default_models {
            return defaults
                .routes()
                .find(|(_, route)| {
                    self.config.provider == Some(route.provider)
                        && self.config.model_id() == route.model
                })
                .map_or("custom", |(slot, _)| slot);
        }
        let primary = self.config.provider == self.primary_provider
            && Some(self.config.model_id()) == self.primary_model.as_deref()
            && self.config.endpoint == self.primary_endpoint;
        if primary {
            return "primary";
        }
        if let Some(fallback) = &self.config.fallback
            && self.config.provider == Some(fallback.provider)
            && self.config.model_id() == fallback.model
        {
            return "fallback";
        }
        "custom"
    }

    /// Build the main agent policy with the active approval guard.
    fn tool_policy(&self) -> spore_policy::ToolPolicy {
        let policy = spore_policy::ToolPolicy::new(self.config.mode, self.config.effective_tools());
        match &self.guard {
            Some(guard) => policy.with_guard(PermissionMode::Guarded, guard.clone()),
            None => policy,
        }
    }

    pub fn read_only_host(&self) -> bool {
        self.read_only_host
    }
    pub fn read_only_reason(&self) -> Option<&str> {
        self.read_only_reason.as_deref()
    }
    /// Apply an ASK/ACT policy change unless forced host inspection locks ASK.
    pub fn set_mode_checked(&mut self, mode: spore_policy::Mode) -> Result<(), String> {
        if self.read_only_host && mode == spore_policy::Mode::Act {
            return Err("read-only host inspection does not permit ACT mode".into());
        }
        self.set_mode(mode);
        Ok(())
    }
    /// Apply an ASK/ACT policy change to the running agent.
    pub fn set_mode(&mut self, mode: spore_policy::Mode) {
        self.config.mode = mode;
        self.default_mode = mode;
        self.agent.set_policy(self.tool_policy());
        if let Some(pool) = &self.delegation {
            pool.set_mode(mode);
        }
        // The mode belongs to the session. A failed write only loses the restore.
        let label = if mode == spore_policy::Mode::Act {
            "act"
        } else {
            "ask"
        };
        if !self.read_only_host {
            let _ = self.session.append(json!({"type":"mode","mode":label}));
        }
    }
    pub fn approval_policy(&self) -> spore_policy::approval_policy::Mode {
        self.approval_policy
    }
    pub fn set_approval_policy(
        &mut self,
        mode: spore_policy::approval_policy::Mode,
    ) -> Result<(), AppError> {
        crate::approval_policy::save(&self.config.state_dir, mode)?;
        if let Some(guard) = &self.guard {
            guard.set_approval_policy(if self.read_only_host {
                spore_policy::approval_policy::Mode::Strict
            } else {
                mode
            });
        }
        self.agent
            .set_approvals(Some(Arc::new(self.approvals.clone())));
        self.approval_policy = mode;
        Ok(())
    }
    /// Backend that created the running environment. The stored choice binds
    /// the next session, so the two can differ while a turn runs.
    pub fn environment_backend(&self) -> String {
        self.environment.isolation().backend
    }
    /// Backend that runs for this session.
    pub fn effective_backend(&self) -> String {
        effective_backend(&self.config, Some(&self.session_id))
    }
    /// Store the backend for the next session or resume. The running backend
    /// cannot change, because its environment is already created.
    pub fn set_sandbox(&mut self, backend: Option<&str>) -> Result<String, AppError> {
        crate::session_scope::write(&self.config.state_dir, &self.session_id, backend)?;
        Ok(self.effective_backend())
    }
    /// Toggle ADHD-friendly presentation rules for subsequent turns.
    /// Enable or disable delegated sub-agents for the running session.
    pub async fn set_delegation(&mut self, enabled: bool) -> Result<bool, AppError> {
        if enabled == self.config.delegation_enabled {
            return Ok(enabled);
        }
        if enabled {
            if self.config.max_subagents == 0 || self.config.max_subagents > 8 {
                return Err(AppError::Config(
                    "max_subagents must be 1 through 8 for delegation".into(),
                ));
            }
            let mut config = self.config.clone();
            config.delegation_enabled = true;
            let pool = crate::delegation::Pool::new(
                config,
                self.backend.clone(),
                self.provider.clone(),
                &self.session_id,
            )?;
            self.agent.set_tool(
                "delegate",
                Some(Arc::new(crate::delegation::Delegate(pool.clone()))),
            );
            self.config.delegation_enabled = true;
            self.delegation = Some(pool);
        } else {
            self.agent.set_tool("delegate", None);
            if let Some(pool) = self.delegation.take() {
                let _ = pool.shutdown().await;
            }
            self.config.delegation_enabled = false;
        }
        self.agent.set_policy(self.tool_policy());
        Ok(enabled)
    }
    pub fn set_adhd(&mut self, enabled: bool) {
        self.config.adhd = enabled;
    }

    /// Update the fallback slot for this session. Persistence is handled by the
    /// host command surface; this method only validates and applies it.
    pub fn set_fallback(&mut self, route: Option<crate::roles::RoleRoute>) -> Result<(), AppError> {
        if let Some(route) = &route {
            route.validate().map_err(AppError::Config)?;
        }
        let mut config = self.config.clone();
        let Some(defaults) = config.default_models.as_mut() else {
            if let Some(defaults) = self.config.launch_default_models.as_mut() {
                defaults.secondary =
                    route
                        .as_ref()
                        .map(|route| crate::default_models::DefaultModel {
                            provider: route.provider,
                            model: route.model.clone(),
                            thinking: self.config.reasoning_effort,
                        });
            }
            self.config.fallback = route;
            self.config.resolve_reasoning();
            return Ok(());
        };
        defaults.secondary = route.map(|route| {
            let thinking = defaults
                .secondary
                .as_ref()
                .filter(|prior| prior.provider == route.provider && prior.model == route.model)
                .and_then(|prior| prior.thinking);
            crate::default_models::DefaultModel {
                provider: route.provider,
                model: route.model,
                thinking,
            }
        });
        config.resolve_reasoning();
        if config.script.is_some() {
            self.config = config;
            return Ok(());
        }
        let (provider, fallback_used, fallback_routes) = provider(&config)?;
        let context = context_manager(provider.clone(), &config);
        self.model = provider.model();
        if let Some(pool) = &self.delegation {
            pool.set_provider(provider.clone());
        }
        self.agent.set_provider(provider, context.clone());
        self.context = context;
        self.config = config;
        // Each session keeps its own ASK/ACT mode.
        self.agent.set_policy(self.tool_policy());
        if let Some(pool) = &self.delegation {
            pool.set_mode(self.config.mode);
        }
        self.fallback_used = fallback_used;
        self.fallback_routes = fallback_routes;
        Ok(())
    }

    /// Refresh saved routes without replacing a valid session selection.
    pub fn apply_model_route_settings(&mut self, saved: &Config) -> Result<(), AppError> {
        if let Some(pool) = &self.delegation {
            pool.ensure_idle()?;
        }
        let mut config = self.config.clone();
        config.default_models = saved.default_models.clone();
        config.fallback = saved.fallback.clone();
        if config.script.is_some() {
            self.config = config;
            return Ok(());
        }
        let configured = config.provider.is_some_and(|kind| {
            let environment = std::env::var(kind.api_key_variable()).ok();
            crate::model_discovery::configured(kind, &config.state_dir, environment.as_deref())
        });
        if !configured && config.pinned_model.is_none() {
            let defaults = saved.effective_default_models();
            if let Some((_, route)) = defaults
                .routes()
                .find(|(_, route)| route_available(route.provider, &config.state_dir))
                .or_else(|| defaults.routes().next())
            {
                if config.provider != Some(route.provider) {
                    config.endpoint = None;
                }
                config.provider = Some(route.provider);
                config.model = Some(route.model.clone());
                config.reasoning_effort = route.thinking;
            }
        }
        config.resolve_reasoning();
        let (provider, fallback_used, fallback_routes) = provider(&config)?;
        let context = context_manager(provider.clone(), &config);
        if config.provider != self.config.provider || config.model != self.config.model {
            self.session.append(json!({
                "type": "model", "provider": config.provider, "model": config.model,
                "thinking": config.reasoning_effort, "pinned": config.pinned_model.is_some(),
            }))?;
        }
        self.model = provider.model();
        if let Some(pool) = &self.delegation {
            pool.set_provider(provider.clone());
        }
        self.agent.set_provider(provider.clone(), context.clone());
        self.provider = provider;
        self.context = context;
        self.config = config;
        self.fallback_used = fallback_used;
        self.fallback_routes = fallback_routes;
        Ok(())
    }

    /// The next default route that can serve. Explicit provider/model
    /// selections never advance automatically to another route.
    fn next_default_route(&self) -> Option<crate::default_models::DefaultModel> {
        if self.config.script.is_some() || self.config.pinned_model.is_some() {
            return None;
        }
        let defaults = self.config.effective_default_models();
        let routes: Vec<_> = defaults.routes().map(|(_, route)| route).collect();
        let skip = routes.iter().position(|route| {
            self.config.provider == Some(route.provider) && self.config.model_id() == route.model
        })? + 1;
        routes
            .into_iter()
            .skip(skip)
            .find(|route| {
                !(self.config.provider == Some(route.provider)
                    && self.config.model_id() == route.model)
                    && route_available(route.provider, &self.config.state_dir)
            })
            .cloned()
    }

    /// Move an unpinned session to the next default route.
    fn switch_to_fallback(&mut self) -> bool {
        let Some(route) = self.next_default_route() else {
            return false;
        };
        self.select_default_route(&route).is_ok()
    }

    /// Move back to a higher-priority route once it has quota again. Every turn
    /// starts by asking the configured primary, so the move is reported instead
    /// of leaving the session parked on a fallback forever.
    async fn maybe_promote_to_primary(&mut self, events: &mpsc::Sender<AgentEvent>) -> bool {
        if self.no_model_selected() || self.config.pinned_model.is_some() {
            return false;
        }
        let defaults = self.config.effective_default_models();
        let Some((slot, primary)) = defaults.routes().next() else {
            return false;
        };
        let on_primary = self.config.provider == Some(primary.provider)
            && self.config.model_id() == primary.model;
        if on_primary || !route_available(primary.provider, &self.config.state_dir) {
            return false;
        }
        let primary = primary.clone();
        let previous = self.route_role();
        if self.select_default_route(&primary).is_err() {
            return false;
        }
        let _ = events
            .send(AgentEvent::Notice {
                message: format!(
                    "{slot} route has quota again; switched from {previous} to {slot} ({}/{}).",
                    interaction::route_name(primary.provider),
                    primary.model
                ),
            })
            .await;
        true
    }

    /// Switch before a turn when the primary route no longer has a usable
    /// account. The turn then starts on the fallback instead of failing.
    async fn maybe_switch_to_fallback(&mut self, events: &mpsc::Sender<AgentEvent>) -> bool {
        let Some(primary) = self.config.provider else {
            return false;
        };
        if route_available(primary, &self.config.state_dir) {
            return false;
        }
        let Some(fallback) = self.next_default_route() else {
            return false;
        };
        if !self.switch_to_fallback() {
            return false;
        }
        let _ = events
            .send(AgentEvent::Notice {
                message: format!(
                    "Primary route is unavailable; switched to {}/{}.",
                    interaction::route_name(fallback.provider),
                    fallback.model
                ),
            })
            .await;
        true
    }

    /// Promote the configured fallback after a request actually used the
    /// secondary provider. The flag is consumed even when the switch fails, so
    /// a stale flag cannot redirect the next turn without a visible switch.
    async fn promote_quota_fallback(&mut self, events: &mpsc::Sender<AgentEvent>) {
        let index = take_quota_fallback(&self.fallback_used);
        if index == 0 {
            return;
        }
        let Some(fallback) = self.fallback_routes.get(index).cloned() else {
            return;
        };
        if let Err(error) = self.select_default_route(&fallback) {
            let _ = events
                .send(AgentEvent::Notice {
                    message: format!("Could not activate quota fallback: {error}"),
                })
                .await;
            return;
        }
        let _ = events
            .send(AgentEvent::Notice {
                message: format!(
                    "Quota exhausted; switched to {}/{}.",
                    interaction::route_name(fallback.provider),
                    fallback.model
                ),
            })
            .await;
    }

    /// Newest history messages a snapshot always carries.
    const SNAPSHOT_MESSAGES: usize = 16;
    /// Character budget for carrying the interaction that is still open.
    const SNAPSHOT_INTERACTION_CHARS: usize = 64 * 1024;
    /// Message cap for that extension; the JSON wrapper costs bytes too.
    const SNAPSHOT_INTERACTION_MESSAGES: usize = 512;
    /// Longest single message text a snapshot carries.
    const SNAPSHOT_MESSAGE_CHARS: usize = 4096;

    /// Non-secret id of the account the next request would use. Selection can
    /// move between accounts, so a turn compares this before and after.
    pub fn active_account_id(&self) -> Option<String> {
        let provider = self
            .config
            .provider
            .unwrap_or(spore_models::http::Kind::Codex)
            .credential_id();
        crate::state::credential_store(&self.config.state_dir)
            .active(provider, spore_models::auth::now())
            .ok()
            .flatten()
            .map(|account| account.id)
    }

    /// Indexes of the history messages that fit one protocol frame, oldest
    /// first. The newest messages and the open interaction are kept.
    fn snapshot_indexes(&self) -> Vec<usize> {
        let end = self.history.len();
        let prompt = self
            .history
            .iter()
            .rposition(|message| message.role == "user");
        let mut chosen: Vec<usize> = Vec::new();
        let mut carried = 0usize;
        for index in (0..end).rev() {
            let cost = self.history[index]
                .text
                .chars()
                .take(Self::SNAPSHOT_MESSAGE_CHARS)
                .count();
            let newest = chosen.len() < Self::SNAPSHOT_MESSAGES;
            let interaction = prompt.is_some_and(|prompt| index >= prompt)
                && chosen.len() < Self::SNAPSHOT_INTERACTION_MESSAGES
                && carried < Self::SNAPSHOT_INTERACTION_CHARS;
            if !newest && !interaction {
                break;
            }
            carried = carried.saturating_add(cost);
            chosen.push(index);
        }
        if let Some(prompt) = prompt
            && !chosen.contains(&prompt)
        {
            // The open interaction alone exceeds the budget. Keep its prompt
            // so the transcript still opens on what the user asked.
            chosen.push(prompt);
        }
        chosen.reverse();
        chosen
    }

    /// Render the chosen messages with their skill envelopes and image labels.
    fn snapshot_messages(&self, chosen: Vec<usize>) -> Vec<Value> {
        let mut messages = Vec::new();
        let mut skill_budget = 128 * 1024usize;
        for index in chosen {
            let message = &self.history[index];
            let mut text = message.text.clone();
            let mut skills = Vec::new();
            if message.role == "user" {
                let (remainder, parsed) = crate::resources::split_envelopes(&text);
                text = remainder;
                for (name, body) in parsed {
                    if skill_budget == 0 {
                        break;
                    }
                    let body: String = body.chars().take(skill_budget).collect();
                    skill_budget = skill_budget.saturating_sub(body.len());
                    skills.push(json!({"name":name,"text":body}));
                }
            }
            let images = visible_image_labels(message);
            messages.push(json!({"role":message.role,"text":text.chars().take(Self::SNAPSHOT_MESSAGE_CHARS).collect::<String>(),"is_error":message.is_error,"skills":skills,"images":images}));
        }
        messages
    }

    pub fn snapshot(&self) -> Value {
        // The snapshot has to stay inside one protocol frame, so it cannot
        // carry the whole transcript. It must still start at the prompt that
        // opened the current interaction: without it, jumping to the first
        // line of a reopened session stops in tool output and the question the
        // user asked is not in the client at all.
        let end = self.history.len();
        let chosen = self.snapshot_indexes();
        let truncated = chosen.len() < end;
        let messages = self.snapshot_messages(chosen);
        let (input_tokens, output_tokens, cache_read_tokens, cache_write_tokens) =
            self.session.usage_totals();
        let prompt_tokens = input_tokens
            .saturating_add(cache_read_tokens)
            .saturating_add(cache_write_tokens);
        let active_model = self.provider.model();
        let context_limit =
            (active_model.context_tokens > 0).then_some(active_model.context_tokens as u64);
        let compact_limit = self.context.compaction_limit();
        let context_used = self.session.last_context_size();
        let history_bytes = crate::memory::serialized_len(&self.history);
        let pages =
            crate::pages::index_with_archive(self.session.records(), self.session.archive());
        let inspection_tools = if self.read_only_host {
            json!(["read", "inspect"])
        } else {
            json!([])
        };
        let mut snapshot = json!({"page_count":pages.len(),"page":pages.last(),"session":self.session_id,"state_dir":self.config.state_dir,"auto_resumed":self.auto_resumed,"workspace":self.config.workspace,"provider":self.config.selected_provider().map(interaction::route_name),"account":self.active_account_id(),"model":self.config.model.clone(),"reasoning_effort":self.config.reasoning_effort,"raw_history_bytes":history_bytes,"usage":{"input_tokens":input_tokens,"output_tokens":output_tokens,"cache_read_tokens":cache_read_tokens,"cache_write_tokens":cache_write_tokens,"prompt_tokens":prompt_tokens},"quota":null,"resource_quota":self.environment.quota(),"mode":self.config.mode,"permission_mode":self.config.permission_mode.map(PermissionMode::as_str),"approval_policy":self.approval_policy.as_str(),"sandbox_next":self.effective_backend(),"sandbox_configured":self.config.backend,"isolation":self.environment.isolation(),"tools":self.config.effective_tools(),"adhd":self.config.adhd,"skills":skills_metadata(&self.skills),"delegation":{"enabled":self.config.delegation_enabled,"max_subagents":self.config.max_subagents,"agents":self.delegation.as_ref().map(|pool|pool.status()).unwrap_or_default()},"route_role":self.route_role(),"fallback":self.config.fallback.as_ref().map(|route|format!("{}/{}",interaction::route_name(route.provider),route.model)),"messages":messages,"history_entries":self.history.len(),"snapshot_truncated":truncated,"read_only_host":self.read_only_host,"mode_locked":self.read_only_host,"read_only_reason":self.read_only_reason,"inspection_tools":inspection_tools});
        snapshot["default_models"] = json!(self.config.effective_default_models());
        if let Some(defaults) = &self.config.default_models {
            snapshot["fallback"] = defaults
                .secondary
                .as_ref()
                .map(|route| {
                    json!(format!(
                        "{}/{}",
                        crate::roles::provider_name(route.provider),
                        route.model
                    ))
                })
                .unwrap_or(Value::Null);
        }
        snapshot["reasoning_efforts"] = json!(self.reasoning_levels());
        if let Some(limit) = context_limit {
            snapshot["context_limit"] = json!(limit);
        }
        snapshot["compact_policy"] = json!({
            "percent": self.config.compact_threshold_percent,
            "absolute": self.config.compact_after_tokens,
            "reserve": self.config.compact_reserve_tokens,
        });
        if compact_limit > 0 && compact_limit != usize::MAX {
            snapshot["compact_limit"] = json!(compact_limit);
        }
        if let Some((used, estimated)) = context_used {
            snapshot["context_used"] = json!(used);
            snapshot["context_estimated"] = json!(estimated);
            if let Some(limit) = context_limit {
                snapshot["context_percent"] = json!(used as f64 * 100.0 / limit as f64);
            }
        }
        snapshot
    }
    pub fn compact_next(&self) {
        self.context.compact_next();
    }
    /// Apply compaction changes to the running configuration and context manager.
    pub fn apply_compaction_settings(
        &mut self,
        changes: &std::collections::BTreeMap<String, serde_json::Value>,
    ) {
        let mut settings = CompactionValues {
            reserve: self.config.compact_reserve_tokens,
            percent: self.config.compact_threshold_percent,
            after: self.config.compact_after_tokens,
            background: self.config.compact_background,
            parallel: self.config.compact_parallel_prepare,
            keep_recent: self.context.recent_budget(),
            summary_tokens: self.context.summary_tokens(),
        };
        for (key, value) in changes {
            let value = if value.is_null() {
                spore_protocol::settings::default_value(key)
            } else {
                value.clone()
            };
            settings.apply(key, &value);
        }
        let CompactionValues {
            reserve,
            percent,
            after,
            background,
            parallel,
            keep_recent,
            summary_tokens,
        } = settings;
        self.config.compact_reserve_tokens = reserve;
        self.config.compact_threshold_percent = percent;
        self.config.compact_after_tokens = after;
        self.config.compact_background = background;
        self.config.compact_parallel_prepare = parallel;
        self.context.update_parallel_prepare(parallel);
        self.config.compact_keep_recent_tokens = keep_recent;
        self.config.compact_summary_tokens = summary_tokens;
        self.context
            .update_compaction(reserve, percent, after, background, keep_recent);
        self.context.update_summary_tokens(summary_tokens);
    }
    /// Apply saved storage bounds in this process, so an explicit cleanup uses
    /// them without waiting for the next start.
    pub fn apply_storage_settings(
        &mut self,
        changes: &std::collections::BTreeMap<String, serde_json::Value>,
    ) {
        for (key, value) in changes {
            let value = if value.is_null() {
                spore_protocol::settings::default_value(key)
            } else {
                value.clone()
            };
            match key.as_str() {
                "session_retention_days" => {
                    if let Some(days) = value.as_u64() {
                        self.config.session_retention_days = days;
                    }
                }
                "archived_tool_limit_kb" => {
                    if let Some(kilobytes) = value.as_u64() {
                        self.config.archived_tool_limit_kb = kilobytes;
                    }
                }
                _ => {}
            }
        }
    }
    /// Force one compaction now, independent of the normal threshold. Usage is
    /// persisted even when the returned summary is rejected. A failed attempt
    /// never changes durable history or writes a checkpoint.
    pub async fn compact_now(
        &mut self,
        cancel: CancellationToken,
    ) -> Result<CompactionOutcome, AppError> {
        let _fallback_reset = ResetQuotaFallbackOnDrop(self.fallback_used.clone());
        if self.no_model_selected() {
            return Err(AppError::Config(NO_MODEL_SELECTED.into()));
        }
        let mut system = crate::prompt::system_with_snapshot(&self.config, &self.project_snapshot)?;
        if self.config.delegation_enabled {
            system.push_str(&crate::delegation::instructions(self.config.max_subagents));
        }
        let request = spore_models::Request {
            system,
            messages: self.history.clone(),
            tools: vec![],
            max_output_tokens: self.model.output_tokens,
        };
        let (result, usage) = self.context.recover(request, cancel).await;
        for entry in &usage {
            self.session
                .append(json!({"type":"usage","source":"compaction","usage":entry}))?;
        }
        let prepared = match result {
            Ok(Some(prepared)) => prepared,
            Ok(None) => return Ok(CompactionOutcome::Nothing),
            Err(error) => return Err(error.into()),
        };
        let Some(checkpoint) = spore_agent::checkpoint_transition(
            self.session.records(),
            &self.history,
            &prepared.messages,
        )?
        else {
            return Ok(CompactionOutcome::Nothing);
        };
        prepared.check_budget(&self.model).map_err(|_| {
            AppError::Agent(AgentError::ContextRecovery {
                reason: "compacted request failed validation",
            })
        })?;
        self.session.append(json!({
            "type":"context_checkpoint",
            "through":checkpoint.through,
            "active_from":checkpoint.active_from,
            "summary":checkpoint.summary,
            "preserved_users":checkpoint.preserved_users,
            "context_tokens":prepared.estimated_tokens(),
        }))?;
        self.history = self.session.history()?;
        Ok(CompactionOutcome::Compacted {
            through: checkpoint.through,
            active_from: checkpoint.active_from,
            usage,
        })
    }
    /// Share the live execution controls, never conversation state or journals.
    pub fn exec_agent(&self) -> Arc<Agent> {
        Arc::new(self.agent.exec_handle())
    }

    /// Run without model lifecycle events or conversation/session mutations.
    pub async fn exec(
        &self,
        command: &str,
        events: mpsc::Sender<spore_protocol::EventKind>,
        cancel: CancellationToken,
    ) -> Result<String, AppError> {
        static NEXT_EXEC: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = format!(
            "exec-{}",
            NEXT_EXEC.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        crate::exec::run(id, self.exec_agent(), command, events, cancel)
            .await
            .map_err(AppError::from)
    }

    pub fn next_turn_id(&self) -> String {
        format!("{}-{}", self.session_id, self.session.record_count())
    }
    /// Load attachment paths with the workspace read policy. Returns the accepted count.
    /// Load attachments through the session cache. The file state decides freshness.
    fn load_cached(
        &mut self,
        paths: &[String],
    ) -> Result<Vec<spore_models::ImagePart>, spore_models::ModelError> {
        if paths.len() > spore_models::MAX_IMAGES_PER_MESSAGE {
            return Err(spore_models::ModelError::Invalid(
                "too many attachments for one message".into(),
            ));
        }
        let mut parts: Vec<spore_models::ImagePart> = Vec::new();
        let mut total = 0usize;
        for path in paths {
            if parts
                .iter()
                .any(|part| part.source.as_deref() == Some(path.as_str()))
            {
                continue;
            }
            let part = self
                .image_cache
                .load(&self.config, &self.session_id, path)?;
            total = total.saturating_add(part.bytes()?.len());
            if total > spore_models::MAX_TOTAL_IMAGE_BYTES {
                return Err(spore_models::ModelError::Invalid(
                    "attachments exceed the total size limit".into(),
                ));
            }
            parts.push(part);
        }
        Ok(parts)
    }

    pub fn attach_images(&mut self, paths: &[String]) -> Result<usize, AppError> {
        if paths.is_empty() {
            self.pending_images.clear();
            return Ok(0);
        }
        let images = self
            .load_cached(paths)
            .map_err(|error| AppError::Config(error.to_string()))?;
        let count = images.len();
        self.pending_images = images;
        Ok(count)
    }
    fn no_model_selected(&self) -> bool {
        self.config.provider.is_none() && self.config.script.is_none()
    }

    /// Pick the route that serves the next turn. Hosts call this before the
    /// turn starts so a route change reaches the footer first; running it
    /// again inside `prompt` is a no-op.
    pub async fn prepare_route(&mut self, events: &mpsc::Sender<AgentEvent>) {
        self.maybe_promote_to_primary(events).await;
        self.maybe_switch_to_fallback(events).await;
    }

    async fn report_admission_failure(events: &mpsc::Sender<AgentEvent>, text: String) {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            events.send(AgentEvent::Started).await?;
            events
                .send(AgentEvent::Finished {
                    text,
                    status: "failed".into(),
                    prompt_id: None,
                    elapsed_ms: None,
                })
                .await
        })
        .await;
    }

    async fn handle_quota_ending(
        &mut self,
        result: &Result<String, AgentError>,
        events: &mpsc::Sender<AgentEvent>,
    ) {
        if !result.as_ref().is_err_and(quota_ended) {
            if result.is_err() {
                reset_quota_fallback(&self.fallback_used);
            }
            return;
        }
        let ended = format!(
            "{}/{}",
            interaction::route_name(
                self.config
                    .provider
                    .unwrap_or(spore_models::http::Kind::Codex)
            ),
            self.config.model_id()
        );
        let message = if self.config.pinned_model.is_some() {
            reset_quota_fallback(&self.fallback_used);
            format!(
                "Quota ended for {ended}. The selected provider/model remains pinned. Select another provider/model explicitly to switch."
            )
        } else if self.switch_to_fallback() {
            format!(
                "Quota ended for {ended}. Switched to {}/{} for the next turn and the rest of this session.",
                interaction::route_name(
                    self.config
                        .provider
                        .unwrap_or(spore_models::http::Kind::Codex)
                ),
                self.config.model_id(),
            )
        } else {
            reset_quota_fallback(&self.fallback_used);
            format!("Quota ended for {ended}. No other listed model has quota.")
        };
        let _ = events.send(AgentEvent::Notice { message }).await;
    }

    fn record_turn_usage(&self, before: (u64, u64, u64, u64)) {
        let after = self.session.usage_totals();
        let input = after.0.saturating_sub(before.0);
        let output = after.1.saturating_sub(before.1);
        if input == 0 && output == 0 {
            return;
        }
        let provider = self
            .config
            .provider
            .unwrap_or(spore_models::http::Kind::Codex)
            .credential_id();
        let account = crate::state::credential_store(&self.config.state_dir)
            .active(provider, spore_models::auth::now())
            .ok()
            .flatten()
            .map(|account| account.id);
        let _ = crate::usage_history::UsageHistory::new(&self.config.state_dir).record(
            spore_models::auth::now(),
            provider,
            account.as_deref(),
            input,
            output,
        );
    }

    async fn retry_prompt_route(
        &mut self,
        history: &[Message],
        system: &mut String,
        events: &mpsc::Sender<AgentEvent>,
    ) -> bool {
        let current = self
            .config
            .provider
            .unwrap_or(spore_models::http::Kind::Codex);
        let previous = format!(
            "{}/{}",
            interaction::route_name(current),
            self.config.model_id()
        );
        if !self.switch_to_fallback() {
            return false;
        }
        self.history = history.to_vec();
        if let Ok(next) = crate::prompt::system_with_snapshot(&self.config, &self.project_snapshot)
        {
            *system = next;
        }
        let message = format!(
            "Route {previous} cannot serve this request; retried with {}/{}. Set auto_continue_on_quota to false to stop automatic route changes.",
            interaction::route_name(
                self.config
                    .provider
                    .unwrap_or(spore_models::http::Kind::Codex)
            ),
            self.config.model_id(),
        );
        let _ = events.send(AgentEvent::Notice { message }).await;
        true
    }

    pub async fn prompt(
        &mut self,
        text: &str,
        events: mpsc::Sender<AgentEvent>,
        cancel: CancellationToken,
    ) -> Result<String, AppError> {
        if self.no_model_selected() {
            Self::report_admission_failure(&events, NO_MODEL_SELECTED.into()).await;
            return Err(AppError::Config(NO_MODEL_SELECTED.into()));
        }
        self.prepare_route(&events).await;
        let prepared = self.session.recover_context_checkpoint().and_then(|_| {
            self.session.history().and_then(|history| {
                crate::prompt::system_with_snapshot(&self.config, &self.project_snapshot)
                    .map(|system| (history, system))
            })
        });
        let (mut history, mut system) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                // Even admission failures must release the client's active turn.
                Self::report_admission_failure(&events, error.to_string()).await;
                return Err(error.into());
            }
        };
        if let Some(omitted) = omit_unsupported_images(
            self.provider.supports_images(),
            &mut self.images_notice_sent,
            &mut history,
        ) {
            let _ = events
                .send(AgentEvent::Notice {
                    message: omitted_images_notice(omitted),
                })
                .await;
        }
        if self
            .session
            .records()
            .iter()
            .rev()
            .take_while(|record| {
                record["type"] != "usage" && record["type"] != "context_checkpoint"
            })
            .any(|record| record["type"] == "context_checkpoint_reset")
        {
            self.context.use_full_context_once();
            send_event(&events, AgentEvent::Notice {
                message: "Invalid context checkpoint ignored. Continuing in a new interaction with the original conversation; completed tools will not be replayed.".into(),
            }).await?;
        }
        let (prompt, skills) =
            crate::resources::expand_mentions_with_history(&self.config, text, &history);
        self.history = history;
        if self.config.delegation_enabled {
            system.push_str(&crate::delegation::instructions(self.config.max_subagents));
        }
        self.agent.steering().begin(&self.next_turn_id())?;
        self.agent
            .attach_images(std::mem::take(&mut self.pending_images));
        // Skill events precede the turn so the client can mint one section per
        // loaded skill before output starts. A closed display receiver never
        // aborts the prompt.
        let skill_events = events.clone();
        for skill in skills {
            let _ = skill_events
                .send(AgentEvent::Skill {
                    name: skill.name,
                    content: skill.text,
                })
                .await;
        }
        let before = self.session.usage_totals();
        let notice_events = events.clone();
        let prepared_history = self.history.clone();
        let mut retried = false;
        let result = loop {
            let outcome = self
                .agent
                .run(
                    Turn {
                        system: &system,
                        prompt: &prompt,
                        history: &mut self.history,
                        store: &mut self.session,
                    },
                    events.clone(),
                    cancel.clone(),
                )
                .await;
            // A route that rejects at admission produced no output and no tool
            // effects, so one replay on the next default route is safe.
            if !retried
                && self.config.auto_continue_on_quota
                && outcome.as_ref().is_err_and(route_unavailable)
                && !cancel.is_cancelled()
                && self
                    .retry_prompt_route(&prepared_history, &mut system, &notice_events)
                    .await
            {
                retried = true;
                continue;
            }
            break outcome;
        };
        self.handle_quota_ending(&result, &notice_events).await;
        // Record one bounded local-dashboard interaction for the tokens this
        // turn actually billed. Attribution uses the route/account selected at
        // turn start; a failed history write never fails the turn.
        self.record_turn_usage(before);
        if result.is_ok() && self.config.provider == Some(spore_models::http::Kind::OpenCodeGo) {
            // A completed Go turn is evidence that the account is active; make
            // the next /model listing reconcile the discovered catalog.
            let _ = crate::model_discovery::invalidate(
                &self.config.state_dir,
                spore_models::http::Kind::OpenCodeGo,
            );
        }
        if cancel.is_cancelled()
            && let Some(pool) = &self.delegation
        {
            pool.cancel_all().await?;
        }
        if result.is_ok() {
            self.promote_quota_fallback(&notice_events).await;
        }
        // The turn no longer borrows journal records. Release bodies covered by
        // a new checkpoint before a long-lived session becomes idle again.
        if let Err(error) = self.session.archive_idle() {
            let _ = notice_events
                .send(AgentEvent::Notice {
                    message: format!(
                        "Idle archive update failed; original records retained: {error}"
                    ),
                })
                .await;
        }
        Ok(result?)
    }
    /// One detached side completion over a read-only copy of the conversation.
    /// A new side session is seeded from the main context; continuing one sees
    /// its earlier side exchanges as well. The side session owns exactly one
    /// detached thread page: a continuation extends that page instead of
    /// opening another one. It never mutates model history, checkpoints, or the
    /// visible turn state.
    pub async fn btw(
        &mut self,
        text: &str,
        events: mpsc::Sender<AgentEvent>,
        cancel: CancellationToken,
    ) -> Result<String, AppError> {
        let text = text.trim();
        let result = async {
            send_event(&events, AgentEvent::Started).await?;
            if self.no_model_selected() {
                return Err(AppError::Config(NO_MODEL_SELECTED.into()));
            }
            if text.is_empty() || text.len() > 262_144 {
                return Err(AppError::Agent(AgentError::Stopped(
                    "prompt must contain 1..262144 bytes".into(),
                )));
            }
            let system = crate::prompt::side_system(&self.config);
            let mut full = self.session.history()?;
            full.extend(self.session.detached_messages());
            let mut history = side_history(&full);
            if let Some(omitted) = omit_unsupported_images(
                self.provider.supports_images(),
                &mut self.images_notice_sent,
                &mut history,
            ) {
                send_event(
                    &events,
                    AgentEvent::Notice {
                        message: omitted_images_notice(omitted),
                    },
                )
                .await?;
            }
            let (prompt, skills) =
                crate::resources::expand_mentions_with_history(&self.config, text, &history);
            for skill in skills {
                send_event(
                    &events,
                    AgentEvent::Skill {
                        name: skill.name,
                        content: skill.text,
                    },
                )
                .await?;
            }
            let reply = self
                .agent
                .side_complete(
                    &system,
                    &history,
                    &prompt,
                    &mut self.session,
                    &events,
                    &cancel,
                    "btw",
                )
                .await?;
            if reply.text.len() > MAX_BTW_REPLY {
                return Err(AppError::Agent(AgentError::Stopped(
                    "side completion reply exceeds 1 MiB".into(),
                )));
            }
            self.session
                .append(json!({"type":"btw_message","prompt":prompt,"reply":reply.text}))?;
            // The last detached page is the thread this exchange just extended.
            let pages =
                crate::pages::index_with_archive(self.session.records(), self.session.archive());
            let page = pages
                .iter()
                .rev()
                .find(|page| page.detached)
                .ok_or_else(|| {
                    AppError::Agent(AgentError::Stopped(
                        "detached thread page was not indexed".into(),
                    ))
                })?;
            let prompt_id = page.prompt_id;
            send_event(
                &events,
                AgentEvent::BtwSaved {
                    prompt_id,
                    index: page.index,
                    total: pages.len(),
                },
            )
            .await?;
            Ok((reply.text, prompt_id))
        }
        .await;
        match result {
            Ok((reply, prompt_id)) => {
                self.promote_quota_fallback(&events).await;
                let _ = send_event(
                    &events,
                    AgentEvent::Finished {
                        text: reply.clone(),
                        status: "completed".into(),
                        prompt_id: Some(prompt_id),
                        elapsed_ms: None,
                    },
                )
                .await;
                Ok(reply)
            }
            Err(error) => {
                reset_quota_fallback(&self.fallback_used);
                let status = if cancel.is_cancelled() {
                    "cancelled"
                } else {
                    "failed"
                };
                let text = match &error {
                    AppError::Config(message) if message == NO_MODEL_SELECTED => {
                        NO_MODEL_SELECTED.to_owned()
                    }
                    _ => String::new(),
                };
                let _ = send_event(
                    &events,
                    AgentEvent::Finished {
                        text,
                        status: status.into(),
                        prompt_id: None,
                        elapsed_ms: None,
                    },
                )
                .await;
                Err(error)
            }
        }
    }
    /// Generate one detached FEAT/BUG document from a bounded slice of the
    /// current conversation. The request never joins model history, pages, or
    /// checkpoints; only the request file and a usage record are durable.
    pub async fn request(
        &mut self,
        text: &str,
        events: mpsc::Sender<AgentEvent>,
        cancel: CancellationToken,
    ) -> Result<String, AppError> {
        let text = text.trim();
        let result = async {
            send_event(&events, AgentEvent::Started).await?;
            if self.no_model_selected() {
                return Err(AppError::Config(NO_MODEL_SELECTED.into()));
            }
            if text.is_empty() || text.len() > 262_144 {
                return Err(AppError::Agent(AgentError::Stopped(
                    "prompt must contain 1..262144 bytes".into(),
                )));
            }
            let kind = crate::request::RequestKind::detect(text);
            let mut system =
                crate::prompt::system_with_snapshot(&self.config, &self.project_snapshot)?;
            system.push_str(REQUEST_INSTRUCTIONS);
            system.push_str(kind.template());
            let history = crate::request::recent_context(&self.session.history()?);
            let reply = self
                .agent
                .side_complete(
                    &system,
                    &history,
                    text,
                    &mut self.session,
                    &events,
                    &cancel,
                    "request",
                )
                .await?;
            if reply.text.len() > MAX_REQUEST_REPLY {
                return Err(AppError::Agent(AgentError::Stopped(
                    "request completion reply exceeds 1 MiB".into(),
                )));
            }
            let body = crate::request::with_version_header(&reply.text);
            let title = crate::request::extract_title(&body)
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| text.to_owned());
            let path = crate::request::write_document(&self.config.state_dir, kind, &title, &body)?;
            let saved = path.display().to_string();
            let message = format!("Request saved to {saved}");
            send_event(
                &events,
                AgentEvent::Notice {
                    message: message.clone(),
                },
            )
            .await?;
            Ok((saved, message))
        }
        .await;
        match result {
            Ok((path, message)) => {
                self.promote_quota_fallback(&events).await;
                let _ = send_event(
                    &events,
                    AgentEvent::Finished {
                        text: message,
                        status: "completed".into(),
                        prompt_id: None,
                        elapsed_ms: None,
                    },
                )
                .await;
                Ok(path)
            }
            Err(error) => {
                reset_quota_fallback(&self.fallback_used);
                let status = if cancel.is_cancelled() {
                    "cancelled"
                } else {
                    "failed"
                };
                let text = match &error {
                    AppError::Config(message) if message == NO_MODEL_SELECTED => {
                        NO_MODEL_SELECTED.to_owned()
                    }
                    _ => String::new(),
                };
                let _ = send_event(
                    &events,
                    AgentEvent::Finished {
                        text,
                        status: status.into(),
                        prompt_id: None,
                        elapsed_ms: None,
                    },
                )
                .await;
                Err(error)
            }
        }
    }
    fn configure_new_session_route(&self, config: &mut Config) {
        let defaults = self.config.effective_default_models();
        if let Some((_, route)) = defaults
            .routes()
            .find(|(_, route)| route_available(route.provider, &config.state_dir))
            .or_else(|| defaults.routes().next())
        {
            config.provider = Some(route.provider);
            config.model = Some(route.model.clone());
            config.reasoning_effort = route.thinking;
            config.default_model_override = false;
        }
        config.endpoint = if config.provider == self.primary_provider {
            self.primary_endpoint.clone()
        } else {
            None
        };
    }

    async fn select_session_tools(&mut self, selected: &str) -> Result<(), AppError> {
        let task_transition = self
            .tasks
            .as_ref()
            .map(|tasks| tasks.prepare(selected))
            .transpose()?;
        if let Some(jobs) = &self.jobs {
            jobs.select(selected).await?;
        }
        if let Some(workers) = &self.workers {
            workers.shutdown().await;
        }
        if let Some(delegation) = &self.delegation {
            delegation.select_session(selected).await?;
        }
        if let (Some(tasks), Some(next)) = (&self.tasks, task_transition) {
            tasks.commit(next)?;
        }
        self.questions.select(selected)?;
        self.approvals.select(selected)?;
        self.agent.reset_tool_session();
        Ok(())
    }

    /// Soft-delete only the owned session, then move to a fresh session.
    pub async fn delete_session(&mut self) -> Result<(), AppError> {
        if self.read_only_host {
            return Err(AppError::Config(
                "read-only host inspection does not allow session deletion".into(),
            ));
        }
        let deleted = self.session_id.clone();
        crate::trash::mark(&self.config.state_dir, &deleted)?;
        if let Err(error) = self.switch_session(None).await {
            crate::trash::unmark(&self.config.state_dir, &deleted)?;
            return Err(error);
        }
        Ok(())
    }

    pub async fn switch_session(&mut self, id: Option<&str>) -> Result<(), AppError> {
        let resident_before = crate::memory::rss_bytes(std::process::id());
        let (selected, mut session) = match id {
            Some(id) => {
                if !valid_id(id) {
                    return Err(AppError::Config("invalid session identifier".into()));
                }
                if crate::trash::contains(&self.config.state_dir, id) {
                    return Err(AppError::Config(
                        "session is in trash; restore it with /session trash".into(),
                    ));
                }
                if id == self.session_id {
                    return Ok(());
                }
                let path = crate::state::session_path(&self.config.state_dir, id);
                if !path.is_file() {
                    return Err(AppError::Config("session does not exist".into()));
                }
                (id.to_owned(), Session::open_active(&path)?)
            }
            None => names::create(&self.config.sessions_dir())?,
        };
        if session.record_count() == 0 {
            session.append(json!({"type":"session","workspace":self.config.workspace,"page_context_version":1}))?;
        }
        if session.records()[0]["workspace"] != json!(self.config.workspace) {
            return Err(AppError::Config(
                "session belongs to another workspace".into(),
            ));
        }
        let history = session.history()?;
        let records_rss_bytes = resident_before.map_or(0, |before| {
            crate::memory::rss_bytes(std::process::id())
                .map(|now| now.saturating_sub(before))
                .unwrap_or(0)
        });
        // Validate the destination route before changing the active session.
        let mut base = self.config.clone();
        base.mode = self.default_mode;
        let mut config = interaction::session_config(&base, session.records())?;
        if id.is_none() && config.script.is_none() {
            self.configure_new_session_route(&mut config);
        }
        config.resolve_reasoning();
        let (provider, fallback_used, fallback_routes) = provider(&config)?;
        if id.is_none() && config.script.is_none() {
            session.append(json!({
                "type": "model", "provider": config.provider, "model": config.model,
                "thinking": config.reasoning_effort, "pinned": false,
            }))?;
        }
        let context = context_manager(provider.clone(), &config);
        self.select_session_tools(&selected).await?;
        self.session = session;
        self.session_id = selected;
        self.history = history;
        self.records_rss_bytes = records_rss_bytes;
        // The replaced session and its history are gone. Return that heap now,
        // because one journal can hold a large part of the resident set.
        crate::memory::release_free_memory();
        self.model = provider.model();
        if let Some(pool) = &self.delegation {
            pool.set_provider(provider.clone());
        }
        self.agent.set_provider(provider.clone(), context.clone());
        self.provider = provider;
        self.context = context;
        self.config = config;
        self.fallback_used = fallback_used;
        self.fallback_routes = fallback_routes;
        Ok(())
    }
    pub async fn shutdown(&mut self) -> Result<(), AppError> {
        self.cancel_login().await;
        if let Some(workers) = &self.workers {
            workers.shutdown().await;
        }
        let delegation = match &self.delegation {
            Some(pool) => pool.shutdown().await,
            None => Ok(()),
        };
        let jobs = if let Some(jobs) = &self.jobs {
            jobs.shutdown().await
        } else {
            Ok(())
        };
        let questions = self.questions.close();
        let approvals = self.approvals.close();
        let execution = self.environment.shutdown().await;
        let modules = self.modules.shutdown().await;
        jobs?;
        delegation?;
        questions?;
        approvals?;
        execution?;
        modules?;
        Ok(())
    }
}

#[cfg(test)]
mod execution_profile_tests {
    use super::*;

    #[test]
    fn environment_file_reaches_both_backend_profiles_without_entering_saved_config() {
        for backend in ["none", "bubblewrap"] {
            let root = tempfile::tempdir().unwrap();
            let workspace = root.path().join("work");
            let state_dir = root.path().join("state");
            std::fs::create_dir_all(&workspace).unwrap();
            crate::state::ensure_layout(&state_dir).unwrap();
            std::fs::write(state_dir.join("environment.env"), "SONAR_TOKEN=test-token").unwrap();
            let mut config = Config {
                workspace,
                state_dir,
                backend: backend.into(),
                ..Default::default()
            };
            config.prepare_state().unwrap();
            let profile = execution_profile(&config, None);
            assert_eq!(profile.shared_environment["SONAR_TOKEN"], "test-token");
            let saved = serde_json::to_string(&config).unwrap();
            assert!(!saved.contains("test-token"));
            assert!(!saved.contains("shared_environment"));
        }
    }

    #[test]
    fn default_config_enables_network_without_changing_the_workspace() {
        let config = Config::default();
        let profile = execution_profile(&config, None);
        assert!(profile.network, "Bubblewrap networking is on by default");
        assert_eq!(profile.workspace, config.workspace);
        assert_eq!(profile.read_only_roots, config.read_only_roots);
    }

    #[test]
    fn every_session_owns_its_scratch_root() {
        let config = Config::default();
        let profile = execution_profile(&config, Some("Ab3dE9xZ"));
        assert_eq!(
            profile.scratch,
            Some(config.state_dir.join("shell").join("Ab3dE9xZ")),
            "the profile names the session's own scratch directory"
        );
        assert_eq!(execution_profile(&config, None).scratch, None);
    }

    #[test]
    fn none_backend_uses_the_configured_shell_environment_and_home() {
        let home = PathBuf::from("/tmp/trusted-shell-home");
        let mut config = Config {
            backend: "none".into(),
            delegation_enabled: false,
            inherit_environment: false,
            shell_home: Some(home.clone()),
            git: crate::git_identity::GitIdentity {
                name: Some("Agent User".into()),
                email: Some("agent@example.test".into()),
            },
            ..Default::default()
        };
        config
            .shell_environment
            .insert("PATH".into(), "/usr/bin".into());
        config
            .shell_environment
            .insert("GOPATH".into(), "/tmp/go".into());
        let profile = execution_profile(&config, None);
        assert_eq!(profile.environment["PATH"], "/usr/bin");
        assert_eq!(profile.environment["GOPATH"], "/tmp/go");
        assert_eq!(profile.environment["GIT_AUTHOR_NAME"], "Agent User");
        assert_eq!(
            profile.environment["GIT_COMMITTER_EMAIL"],
            "agent@example.test"
        );
        assert!(!profile.inherit_environment);
        assert_eq!(profile.home, Some(home));
        // Inheritance is on by default for the host backend only.
        let default_none = Config {
            backend: "none".into(),
            delegation_enabled: false,
            ..Default::default()
        };
        assert!(execution_profile(&default_none, None).inherit_environment);
        assert!(execution_profile(&default_none, None).host_paths);
        assert!(profile.host_paths);
    }

    #[test]
    fn a_stored_session_backend_wins_over_the_configured_one() {
        let root = tempfile::tempdir().unwrap();
        let config = Config {
            backend: "none".into(),
            state_dir: root.path().join("state"),
            sandbox_read_only_home: true,
            ..Default::default()
        };
        // Session A stores the sandbox; session B keeps the configured backend.
        crate::session_scope::write(&config.state_dir, "A1b2C3d4", Some("bubblewrap")).unwrap();
        let sandboxed = execution_profile(&config, Some("A1b2C3d4"));
        assert!(!sandboxed.inherit_environment, "the host is not inherited");
        assert!(
            !sandboxed.host_paths,
            "only the none backend keeps host paths"
        );
        assert!(
            sandboxed.read_only_home,
            "the visible home follows the backend"
        );
        let plain = execution_profile(&config, Some("E5f6G7h8"));
        assert!(plain.inherit_environment);
        assert!(plain.host_paths);
        assert!(!plain.read_only_home);
        // A session with no stored choice and no session id both use the config.
        assert!(execution_profile(&config, None).inherit_environment);
    }

    #[test]
    fn read_only_home_maps_to_the_execution_profile() {
        let config = Config {
            sandbox_read_only_home: true,
            ..Default::default()
        };
        assert!(execution_profile(&config, None).read_only_home);
    }

    #[test]
    fn read_only_home_applies_only_to_bubblewrap() {
        let config = Config {
            backend: "none".into(),
            sandbox_read_only_home: true,
            delegation_enabled: false,
            ..Default::default()
        };
        assert!(config.validate().is_ok());
        assert!(!execution_profile(&config, None).read_only_home);
        let config = Config {
            backend: "bubblewrap".into(),
            sandbox_read_only_home: true,
            ..Default::default()
        };
        assert!(config.validate().is_ok());
        assert!(execution_profile(&config, None).read_only_home);
    }

    #[test]
    fn sandbox_backends_never_receive_host_shell_paths_or_environment() {
        for backend in ["bubblewrap", "docker", "podman"] {
            let mut config = Config {
                backend: backend.into(),
                shell_home: Some(PathBuf::from("/tmp/trusted-shell-home")),
                git: crate::git_identity::GitIdentity {
                    name: Some("Agent User".into()),
                    email: Some("agent@example.test".into()),
                },
                ..Default::default()
            };
            config
                .shell_environment
                .insert("PATH".into(), "/usr/bin".into());
            let profile = execution_profile(&config, None);
            assert_eq!(profile.environment.len(), 4, "{backend}");
            assert!(!profile.environment.contains_key("PATH"), "{backend}");
            assert_eq!(profile.environment["GIT_AUTHOR_NAME"], "Agent User");
            assert_eq!(
                profile.environment["GIT_AUTHOR_EMAIL"],
                "agent@example.test"
            );
            assert!(!profile.inherit_environment, "{backend}");
            assert!(!profile.host_paths, "{backend}");
            assert!(profile.home.is_none(), "{backend}");
        }
    }
}

#[cfg(test)]
mod quota_fallback_tests {
    use super::*;
    use spore_models::{
        auth::{Credential, Secret},
        http::Kind,
    };

    #[test]
    fn only_admission_rejections_qualify_for_one_route_retry() {
        let invalid = |message: &str| AgentError::Model(ModelError::Invalid(message.into()));
        assert!(route_unavailable(&invalid(spore_models::NO_API_KEY)));
        assert!(route_unavailable(&invalid(
            spore_models::SUBSCRIPTION_ROUTE
        )));
        assert!(route_unavailable(&invalid(spore_models::NO_MODEL_LIST)));
        assert!(route_unavailable(&AgentError::Model(
            ModelError::ProviderRejected {
                status: 401,
                message: "request rejected".into(),
                retry_after: None,
            }
        )));
        assert!(route_unavailable(&AgentError::Model(
            ModelError::RetryExhausted {
                attempts: 2,
                source: Box::new(ModelError::Invalid(spore_models::NO_API_KEY.into())),
            }
        )));
        assert!(!route_unavailable(&AgentError::Model(ModelError::Quota)));
        assert!(!route_unavailable(&invalid("request rejected (tools)")));
        assert!(!route_unavailable(&AgentError::Model(
            ModelError::Provider("ordinary failure".into())
        )));
    }

    #[test]
    fn the_wrapper_is_installed_only_when_the_secondary_route_is_available() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = root.path().join("state");
        crate::state::ensure_private_dir(&state_dir).unwrap();
        crate::state::credential_store(&state_dir)
            .add_account(
                Kind::OpenAi.credential_id(),
                Credential::ApiKey {
                    key: Secret::new("test-key"),
                },
                Some("primary".into()),
            )
            .unwrap();
        let mut config = Config {
            state_dir,
            provider: Some(Kind::OpenAi),
            model: Some("primary-model".into()),
            fallback: Some(crate::roles::RoleRoute {
                provider: Kind::OpenAi,
                model: "secondary-model".into(),
            }),
            ..Default::default()
        };

        let (_, used, _) = provider(&config).unwrap();
        assert!(used.is_some());

        config.fallback = None;
        let (_, used, _) = provider(&config).unwrap();
        assert!(used.is_none());
    }

    #[test]
    fn a_flag_from_a_side_turn_is_consumed_once_and_does_not_leak() {
        let used = Arc::new(AtomicUsize::new(2));
        let slot = Some(used.clone());

        assert_eq!(take_quota_fallback(&slot), 2);
        assert_eq!(used.load(Ordering::SeqCst), 0);
        assert_eq!(take_quota_fallback(&slot), 0);

        used.store(3, Ordering::SeqCst);
        reset_quota_fallback(&slot);
        assert_eq!(take_quota_fallback(&slot), 0);
    }
}

#[cfg(test)]
mod usage_totals_tests {
    use super::*;

    #[test]
    fn journal_usage_totals_include_cache_and_use_the_latest_regular_prompt() {
        let records = vec![
            json!({"type":"usage","usage":{"input_tokens":10,"output_tokens":2,"cache_read_tokens":3,"cache_write_tokens":4}}),
            json!({"type":"usage","source":"compaction","usage":{"input_tokens":100,"output_tokens":9,"cache_read_tokens":50,"cache_write_tokens":25}}),
            json!({"type":"usage","usage":{"input_tokens":7,"output_tokens":1,"cache_read_tokens":2,"cache_write_tokens":1}}),
        ];
        assert_eq!(usage_totals(&records), (17, 3, 5, 5));
        assert_eq!(last_context_size(&records), Some((10, false)));
    }

    #[test]
    fn committed_context_replaces_stale_usage_until_a_regular_request_is_measured() {
        let mut records = vec![
            json!({"type":"usage","usage":{"input_tokens":300_000}}),
            json!({"type":"usage","source":"compaction","usage":{"input_tokens":350_000}}),
            json!({"type":"context_checkpoint","context_tokens":3_000}),
        ];
        assert_eq!(last_context_size(&records), Some((3_000, true)));
        records
            .push(json!({"type":"usage","source":"speculation","usage":{"input_tokens":400_000}}));
        assert_eq!(last_context_size(&records), Some((3_000, true)));
        records
            .push(json!({"type":"usage","usage":{"input_tokens":4_000,"cache_read_tokens":200}}));
        assert_eq!(last_context_size(&records), Some((4_200, false)));
        records.push(json!({"type":"context_checkpoint"}));
        assert_eq!(
            last_context_size(&records),
            None,
            "old checkpoints must not revive stale measurements"
        );
    }

    #[test]
    fn absent_usage_has_no_invented_context_measurement() {
        let records = vec![json!({"type":"session"})];
        assert_eq!(usage_totals(&records), (0, 0, 0, 0));
        assert_eq!(last_context_size(&records), None);
    }
}

#[cfg(test)]
mod skills_metadata_tests {
    use super::*;
    use crate::resources::SkillSummary;

    #[test]
    fn metadata_is_sanitized_bounded_ordered_and_path_free() {
        let long = "x".repeat(300);
        let skills = vec![
            SkillSummary {
                name: "zeta".into(),
                description: format!("Zeta\u{1b}[2J\tbody {long}"),
                path: "/private/skills/zeta/SKILL.md".into(),
                model_invocable: false,
            },
            SkillSummary {
                name: "alpha".into(),
                description: "Alpha\nbody".into(),
                path: "/private/skills/alpha/SKILL.md".into(),
                model_invocable: true,
            },
        ];
        let value = json!(skills_metadata(&skills));
        assert_eq!(
            value,
            json!([
                {"name":"alpha","description":"Alphabody","model_invocable":true},
                {"name":"zeta","description":metadata_text(&format!("Zeta\u{1b}[2J\tbody {long}"), 256),"model_invocable":false}
            ])
        );
        let zeta = value[1]["description"].as_str().unwrap();
        assert_eq!(zeta.chars().count(), 256);
        assert!(!zeta.contains('\u{1b}'));
        assert!(zeta.starts_with("Zeta[2Jbody "));
        assert!(!value.to_string().contains("/private"));
        assert!(value[0].get("path").is_none());
        assert!(value[0].get("text").is_none());
        assert_eq!(json!(skills_metadata(&[])), json!([]));
    }
}

#[cfg(test)]
mod worker_lifecycle_tests {
    use super::*;
    use spore_policy::session::Runtime;

    #[tokio::test]
    async fn workers_are_reset_on_valid_session_changes_and_explicit_shutdown() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("work");
        std::fs::create_dir(&workspace).unwrap();
        let config = Config {
            workspace: workspace.clone(),
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            tools: vec!["code_worker".into()],
            ..Default::default()
        };
        let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
            .await
            .unwrap();
        // Only this host test explicitly opts out of isolation for a fixture shell.
        let environment = spore_policy::select_backend("none")
            .unwrap()
            .create(ExecutionProfile {
                workspace,
                allow_unsandboxed: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let workers = Arc::new(crate::workers::Workers::new(environment.clone()));
        app.environment = environment;
        app.workers = Some(workers.clone());
        workers
            .run(
                "main",
                Runtime::Sh,
                "VALUE=41",
                2000,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(app.switch_session(Some("missing-session")).await.is_err());
        assert_eq!(workers.status("main").await["live"], true);
        app.switch_session(None).await.unwrap();
        assert_eq!(workers.status("main").await["live"], false);
        let output = workers
            .run(
                "main",
                Runtime::Sh,
                "echo ${VALUE-unset}",
                2000,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(output["stdout"], "unset\n");
        app.shutdown().await.unwrap();
        assert_eq!(workers.status("main").await["live"], false);
        assert!(
            workers
                .run("main", Runtime::Sh, "true", 2000, CancellationToken::new())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn session_switch_replaces_and_releases_the_owned_context_manager() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("work");
        std::fs::create_dir(&workspace).unwrap();
        let config = Config {
            workspace,
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            ..Default::default()
        };
        let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
            .await
            .unwrap();
        let previous = app.context.clone();
        let released = Arc::downgrade(&previous);
        app.switch_session(None).await.unwrap();
        assert!(!Arc::ptr_eq(&previous, &app.context));
        drop(previous);
        assert!(
            released.upgrade().is_none(),
            "the replaced context manager must not survive the session switch"
        );
        app.shutdown().await.unwrap();
    }

    /// Build a message for snapshot window tests.
    fn snapshot_message(role: &str, text: &str) -> Message {
        Message {
            role: role.into(),
            text: text.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            is_error: false,
            images: Vec::new(),
            provider_data: None,
        }
    }

    #[tokio::test]
    async fn the_snapshot_window_starts_at_the_prompt_that_opened_the_turn() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("work");
        std::fs::create_dir(&workspace).unwrap();
        let config = Config {
            workspace,
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            ..Default::default()
        };
        let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
            .await
            .unwrap();
        // Older turns stay out of the window; the open interaction does not.
        for index in 0..30 {
            app.history
                .push(snapshot_message("tool", &format!("older output {index}")));
        }
        app.history
            .push(snapshot_message("user", "the question I asked"));
        for index in 0..200 {
            app.history
                .push(snapshot_message("tool", &format!("current output {index}")));
        }

        let snapshot = app.snapshot();
        let messages = snapshot["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 201, "the whole open interaction is carried");
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[0]["text"], "the question I asked");
        assert_eq!(snapshot["snapshot_truncated"], true);

        // A session that fits is carried whole and claims no truncation.
        app.history = vec![
            snapshot_message("user", "a short question"),
            snapshot_message("assistant", "a short answer"),
        ];
        let snapshot = app.snapshot();
        assert_eq!(snapshot["messages"].as_array().unwrap().len(), 2);
        assert_eq!(snapshot["snapshot_truncated"], false);
        app.shutdown().await.unwrap();
    }
}

#[cfg(test)]
mod context_wiring_tests {
    use super::*;
    use crate::config::{ContextPruneConfig, DEFAULT_KEEP_RECENT_TOKENS};
    use spore_agent::ContextPass;
    use spore_models::{
        Message, Reply, Request, ToolCall,
        scripted::{ScriptedProvider, Step},
    };

    fn history(text: &str) -> Vec<Message> {
        history_with("read", text)
    }

    fn history_with(name: &str, text: &str) -> Vec<Message> {
        let mut call = Message::user("old");
        call.role = "assistant".into();
        call.tool_calls.push(ToolCall {
            id: "old-call".into(),
            name: name.into(),
            arguments: json!({"path":"old"}),
        });
        vec![
            Message::user("old task"),
            call,
            Message::tool("old-call", text, false),
            Message::user("previous task"),
            Message::user("current task"),
        ]
    }

    fn request(messages: Vec<Message>) -> Request {
        Request {
            system: "test".into(),
            messages,
            tools: vec![],
            max_output_tokens: 10,
        }
    }

    #[test]
    fn defaults_custom_limits_and_the_stale_override_reach_the_manager() {
        let default = context_manager(Arc::new(ScriptedProvider::new(vec![])), &Config::default());
        let view = default
            .model_view(request(history(&"x".repeat(5_000))))
            .unwrap();
        // A lone result below the accumulated budgets is left whole.
        assert_eq!(view.messages[2].text.chars().count(), 5_000);

        let custom = context_manager(
            Arc::new(ScriptedProvider::new(vec![])),
            &Config {
                context_prune: ContextPruneConfig {
                    enabled: true,
                    max_chars: 512,
                },
                ..Default::default()
            },
        );
        let view = custom
            .model_view(request(history(&"x".repeat(5_000))))
            .unwrap();
        // `max_chars` is the explicit ceiling for `bash` bodies only, so this read
        // result still comes through whole.
        assert_eq!(view.messages[2].text.chars().count(), 5_000);

        let mut disabled_config = Config {
            context_prune: ContextPruneConfig {
                enabled: false,
                max_chars: 4_096,
            },
            ..Default::default()
        };
        let original = history(&"x".repeat(5_000));
        let disabled = context_manager(Arc::new(ScriptedProvider::new(vec![])), &disabled_config);
        let view = disabled.model_view(request(original.clone())).unwrap();
        assert_eq!(view.messages, original);

        disabled_config.stale_tool_chars = Some(256);
        let override_manager =
            context_manager(Arc::new(ScriptedProvider::new(vec![])), &disabled_config);

        // The override wins over `context_prune` and caps `bash` bodies, so the
        // placeholder for an old `bash` result shrinks once it leaves the recent window.
        let bash = |older: bool| {
            let mut messages = history_with("bash", &"y".repeat(4_000));
            if older {
                for index in 0..8 {
                    messages.push(Message::user(format!("recent {index}")));
                }
            }
            messages
        };
        let view = override_manager.model_view(request(bash(false))).unwrap();
        assert_eq!(view.messages[2].text.chars().count(), 4_000);
        let view = override_manager.model_view(request(bash(true))).unwrap();
        assert!(view.messages[2].text.chars().count() < 4_000);

        // The override has no ceiling for `read`, so that body stays whole.
        let mut stale_read = history(&"x".repeat(5_000));
        for index in 0..8 {
            stale_read.push(Message::user(format!("recent {index}")));
        }
        let view = override_manager.model_view(request(stale_read)).unwrap();
        assert_eq!(view.messages[2].text.chars().count(), 5_000);
    }

    #[tokio::test]
    async fn live_compaction_settings_update_config_and_the_running_manager() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("work");
        std::fs::create_dir(&workspace).unwrap();
        let script = root.path().join("script.json");
        std::fs::write(&script, b"[]").unwrap();
        let config = Config {
            workspace,
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            script: Some(script),
            ..Default::default()
        };
        let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
            .await
            .unwrap();
        let changes: std::collections::BTreeMap<String, serde_json::Value> =
            serde_json::from_value(json!({
                "compact_reserve_tokens": 20_000,
                "compact_threshold_percent": 75,
                "compact_after_tokens": 12_000,
                "compact_background": true,
                "model": "ignored",
            }))
            .unwrap();
        app.apply_compaction_settings(&changes);
        assert_eq!(app.config.compact_reserve_tokens, 20_000);
        assert_eq!(app.config.compact_threshold_percent, 75);
        assert_eq!(app.config.compact_after_tokens, 12_000);
        assert!(app.config.compact_background);
        assert_eq!(
            app.context.compaction_settings(),
            (20_000, 75, 12_000, true, DEFAULT_KEEP_RECENT_TOKENS)
        );
        let rebuilt = context_manager(Arc::new(ScriptedProvider::new(vec![])), &app.config);
        let (reserve, percent, after, background, keep_recent) = rebuilt.compaction_settings();
        assert_eq!(
            (reserve, percent, after, background, keep_recent),
            (20_000, 75, 12_000, true, DEFAULT_KEEP_RECENT_TOKENS)
        );
        assert_eq!(
            crate::context::compaction_limit(100_000, reserve, percent, after),
            12_000
        );
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn configured_reserve_reaches_the_compaction_trigger() {
        let request = request(vec![
            Message::user("x".repeat(512)),
            Message::user("current task"),
        ]);
        let plain = Arc::new(ScriptedProvider::new(vec![]));
        let default = context_manager(plain.clone(), &Config::default());
        let (prepared, usage) = default
            .prepare(request.clone(), CancellationToken::new())
            .await;
        assert_eq!(prepared.unwrap().messages, request.messages);
        assert!(usage.is_empty());
        assert!(plain.requests().is_empty());

        let summary = Arc::new(ScriptedProvider::new(vec![Step {
            reply: Reply {
                text: "summary text".into(),
                ..Default::default()
            },
            ..Default::default()
        }]));
        let manager = context_manager(
            summary.clone(),
            &Config {
                compact_reserve_tokens: 31_900,
                ..Default::default()
            },
        );
        let (prepared, usage) = manager.prepare(request, CancellationToken::new()).await;
        let prepared = prepared.unwrap();
        assert_eq!(prepared.messages.len(), 3);
        assert!(prepared.messages[0].text.contains("summary text"));
        assert_eq!(prepared.messages[2].text, "current task");
        assert_eq!(usage.len(), 1);
        assert_eq!(summary.requests().len(), 1);
    }
}

#[cfg(test)]
mod side_history_tests {
    use super::*;
    use spore_models::{Message, ToolCall};

    #[test]
    fn side_history_keeps_prose_and_drops_tool_traffic() {
        let mut call = Message::user("");
        call.role = "assistant".into();
        call.tool_calls.push(ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            arguments: json!({"command":"ls"}),
        });
        let history = vec![
            Message::user("question"),
            call,
            Message::tool("c1", "tool output", false),
            Message::assistant_text("answer"),
        ];
        let side = side_history(&history);
        assert_eq!(
            side.iter()
                .map(|message| message.role.as_str())
                .collect::<Vec<_>>(),
            ["user", "assistant"]
        );
        assert_eq!(side[1].text, "answer");
        assert!(side.iter().all(|message| message.tool_calls.is_empty()));
    }
}

#[cfg(test)]
mod image_capability_tests {
    use super::*;

    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01];

    fn image() -> spore_models::ImagePart {
        spore_models::ImagePart::new("image/png", PNG, Some("shot.png")).unwrap()
    }

    #[test]
    fn unsupported_history_images_are_stripped_and_announced_once() {
        let mut notice_sent = false;
        let mut history = vec![
            Message::user("look").with_image(image()),
            Message::user("two").with_image(image()).with_image(image()),
        ];

        assert_eq!(
            omit_unsupported_images(false, &mut notice_sent, &mut history),
            Some(3)
        );
        assert!(notice_sent);
        assert!(history.iter().all(|message| message.images.is_empty()));
        assert_eq!(history[0].text, "look");
        assert_eq!(history[1].text, "two");

        // New images are still omitted, but the user is not told twice.
        history[0].images.push(image());
        assert_eq!(
            omit_unsupported_images(false, &mut notice_sent, &mut history),
            None
        );
        assert!(history[0].images.is_empty());
    }

    #[test]
    fn a_supported_route_keeps_images_and_rearms_the_notice() {
        let mut notice_sent = true;
        let mut history = vec![Message::user("look").with_image(image())];

        assert_eq!(
            omit_unsupported_images(true, &mut notice_sent, &mut history),
            None
        );
        assert!(!notice_sent);
        assert_eq!(history[0].images.len(), 1);
        assert_eq!(history[0].text, "look");
    }

    #[tokio::test]
    async fn an_empty_attachment_list_clears_pending_images() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("work");
        std::fs::create_dir(&workspace).unwrap();
        let config = Config {
            workspace,
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            ..Default::default()
        };
        let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
            .await
            .unwrap();
        let session = app.session_id.clone();
        let images = app.config.sessions_dir().join(&session).join("images");
        std::fs::create_dir_all(images.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&images).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for directory in [images.parent().unwrap(), images.as_path()] {
                std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
                    .unwrap();
            }
        }
        let name = format!("{}.png", "a".repeat(64));
        std::fs::write(images.join(&name), PNG).unwrap();
        let label = format!("spore-session://{session}/{name}");

        assert_eq!(app.attach_images(&[label]).unwrap(), 1);
        assert_eq!(app.pending_images.len(), 1);
        assert_eq!(app.attach_images(&[]).unwrap(), 0);
        assert!(app.pending_images.is_empty());

        app.shutdown().await.unwrap();
    }
}

#[cfg(test)]
mod quota_error_tests {
    use super::*;

    #[test]
    fn typed_quota_and_rate_limit_rejections_continue_but_local_failures_do_not() {
        assert!(AppError::Model(ModelError::Quota).is_quota());
        assert!(
            AppError::Model(ModelError::RetryExhausted {
                attempts: 3,
                source: Box::new(ModelError::Quota),
            })
            .is_quota()
        );
        assert!(AppError::Agent(AgentError::Model(ModelError::Quota)).is_quota());
        assert!(
            AppError::Agent(AgentError::Model(ModelError::ProviderRejected {
                status: 429,
                message: "provider rejected the request".into(),
                retry_after: None,
            }))
            .is_quota()
        );
        assert!(!AppError::Model(ModelError::Provider("pay the bill".into())).is_quota());
        assert!(!AppError::Config("no model".into()).is_quota());
        assert!(
            !AppError::Model(ModelError::RetryExhausted {
                attempts: 3,
                source: Box::new(ModelError::Provider("ordinary failure".into())),
            })
            .is_quota()
        );
    }

    #[test]
    fn in_band_rate_limit_ends_the_turn_but_other_rejections_do_not() {
        let rejected = |status| {
            AgentError::Model(ModelError::ProviderRejected {
                status,
                message: "provider rejected the request".into(),
                retry_after: None,
            })
        };
        assert!(quota_ended(&rejected(429)));
        assert!(quota_ended(&rejected(402)));
        assert!(quota_ended(&AgentError::Model(ModelError::Quota)));
        assert!(quota_ended(&AgentError::Model(
            ModelError::RetryExhausted {
                attempts: 3,
                source: Box::new(ModelError::ProviderRejected {
                    status: 429,
                    message: "provider rejected the request".into(),
                    retry_after: None,
                }),
            }
        )));
        assert!(!quota_ended(&rejected(401)));
        assert!(!quota_ended(&rejected(500)));
        assert!(!quota_ended(&AgentError::Model(ModelError::Provider(
            "ordinary failure".into()
        ))));
        assert!(!quota_ended(&AgentError::Stopped("cancelled".into())));
    }
}
