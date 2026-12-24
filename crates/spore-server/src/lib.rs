pub mod api_proxy;
mod extensions;
mod history;
pub mod opencode_go_login;
use serde_json::{Value, json};
use spore_agent::AgentEvent;
use spore_harness::application::{
    AppError, Application, CompactionJob, CompactionOutcome, CompactionReport,
};
use spore_harness::config::Config;
use spore_protocol::{
    Command, EVENT_QUEUE_CAPACITY, Event, EventKind, FavoriteUpdate, Page, RequestIds, VERSION,
    decode_request, notification, result,
};
use std::{
    future::Future,
    io,
    panic::AssertUnwindSafe,
    path::PathBuf,
    pin::Pin,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

/// Set by the restart path in the binary so a replacement server greets the
/// client that is waiting for it. See `serve`.
pub const RESTARTED_MARKER: &str = "SPORE_SERVER_RESTARTED";

/// The one prompt the host sends on the user's behalf after a quota failure
/// moved the route to another account.
const AUTO_CONTINUE_PROMPT: &str = spore_agent::continuation::RECOVERY_CONTINUATION_PROMPT;
/// One event tells the client why a guarded task ended without a result.
const PANIC_NOTICE: &str =
    "The task stopped unexpectedly; the session was kept. Continue or retry the request.";

/// The largest protocol frame that `read_frame` accepts. A larger frame is a
/// contract violation, not a payload to buffer.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Run one task call behind a panic barrier.
///
/// `prompt`, `btw`, `request`, and the other task calls borrow the
/// `Application` with `&mut self`. The value therefore stays outside the panic
/// boundary and returns to the caller with an error result, so a panic needs no
/// journal reopen path. A panic sends one failure event, then the task ends.
async fn guarded<S: Send + 'static, T, F>(
    mut state: S,
    events: Option<mpsc::Sender<AgentEvent>>,
    run: F,
) -> (S, Result<T, AppError>)
where
    F: for<'a> FnOnce(&'a mut S) -> Pin<Box<dyn Future<Output = Result<T, AppError>> + Send + 'a>>,
{
    use futures_util::FutureExt;
    let outcome = AssertUnwindSafe(run(&mut state)).catch_unwind().await;
    match outcome {
        Ok(result) => (state, result),
        Err(_) => {
            if let Some(events) = events {
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    events.send(AgentEvent::Finished {
                        text: PANIC_NOTICE.into(),
                        status: "failed".into(),
                        prompt_id: None,
                        elapsed_ms: None,
                    }),
                )
                .await;
            }
            (state, Err(AppError::Panicked))
        }
    }
}

/// Whether a finished turn earns another automatic continuation: the turn must
/// have failed on a typed quota rejection, the setting must be on, the account
/// must have moved from one known account to a different one, and the chain must
/// not return to an account it already continued into. An account that
/// disappeared cannot continue.
fn auto_continue_account_changed(
    quota: bool,
    enabled: bool,
    previous: Option<&str>,
    current: Option<&str>,
    continued: &[String],
) -> bool {
    quota
        && enabled
        && matches!((previous, current), (Some(previous), Some(current)) if previous != current)
        && current.is_some_and(|current| !continued.iter().any(|used| used == current))
}

pub async fn read_frame<R: AsyncBufRead + Unpin>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut frame = vec![];
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if frame.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unterminated protocol frame",
                ))
            };
        }
        let end = available.iter().position(|b| *b == b'\n');
        let count = end.map_or(available.len(), |i| i + 1);
        frame.extend_from_slice(&available[..count]);
        reader.consume(count);
        if frame.len() > MAX_FRAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "protocol frame exceeds the size limit",
            ));
        }
        if end.is_some() {
            return Ok(Some(frame));
        }
    }
}
/// One queued protocol frame. `flushed` lets a caller wait until the bytes are
/// in the output stream, which a process replacement depends on.
struct Frame {
    value: Value,
    flushed: Option<oneshot::Sender<()>>,
    /// Saved history. It is masked without a new workspace scan, which would
    /// delay each page change.
    history: bool,
}
async fn send(tx: &mpsc::Sender<Frame>, value: Value) -> io::Result<()> {
    queue(tx, value, false).await
}
async fn send_history(tx: &mpsc::Sender<Frame>, value: Value) -> io::Result<()> {
    queue(tx, value, true).await
}
async fn queue(tx: &mpsc::Sender<Frame>, value: Value, history: bool) -> io::Result<()> {
    tokio::time::timeout(
        Duration::from_secs(3),
        tx.send(Frame {
            value,
            flushed: None,
            history,
        }),
    )
    .await
    .map_err(|_| io::Error::other("protocol consumer stalled"))?
    .map_err(|_| io::Error::other("protocol writer disconnected"))
}
/// Queue a frame and wait until it left the writer, so a following process
/// replacement cannot discard it.
async fn send_flushed(tx: &mpsc::Sender<Frame>, value: Value) -> io::Result<()> {
    let (flushed, wait) = oneshot::channel();
    tokio::time::timeout(
        Duration::from_secs(3),
        tx.send(Frame {
            value,
            flushed: Some(flushed),
            history: false,
        }),
    )
    .await
    .map_err(|_| io::Error::other("protocol consumer stalled"))?
    .map_err(|_| io::Error::other("protocol writer disconnected"))?;
    tokio::time::timeout(Duration::from_secs(3), wait)
        .await
        .map_err(|_| io::Error::other("protocol writer stalled"))?
        .map_err(|_| io::Error::other("protocol writer disconnected"))
}
fn read_only_snapshot(snapshot: &Value) -> bool {
    snapshot["read_only_host"] == true
}
fn host_is_read_only(application: Option<&Application>, snapshot: &Value) -> bool {
    application.is_some_and(|app| app.read_only_host()) || read_only_snapshot(snapshot)
}
/// Settings are ordinary user configuration, so read-only host inspection
/// keeps them editable. Starting the proxy listener stays locked because it
/// begins serving provider work.
fn proxy_action_allowed(read_only: bool, action: &spore_protocol::api_proxy::Action) -> bool {
    !read_only || !matches!(action, spore_protocol::api_proxy::Action::Enable)
}
struct Running {
    task: JoinHandle<(Application, Result<String, AppError>)>,
    cancel: CancellationToken,
    turn: String,
    started: Instant,
    /// Only a composer prompt can be withdrawn. Generated continuation, goal,
    /// and job prompts never are.
    withdrawable: bool,
    /// Set by a cancel request inside the window. Completion still decides
    /// whether a model or tool effect makes withdrawal unsafe.
    withdraw_prompt: bool,
}

/// A prompt cancelled inside this window is withdrawn when no model or tool
/// effect is recorded. Five seconds covers an immediate correction.
const PROMPT_WITHDRAW_WINDOW: Duration = Duration::from_secs(5);

fn inside_prompt_withdraw_window(started: Instant, now: Instant) -> bool {
    now.saturating_duration_since(started) <= PROMPT_WITHDRAW_WINDOW
}

/// Withdraw a cancelled prompt only when the turn failed under cancellation.
/// Both completion paths call this so a prompt that finishes just before the
/// next request is not left in context.
fn withdraw_cancelled_prompt(
    withdraw_prompt: bool,
    cancel: &CancellationToken,
    app: &mut Application,
    result: &Result<String, AppError>,
) -> Option<u64> {
    if !(withdraw_prompt && result.is_err() && cancel.is_cancelled()) {
        return None;
    }
    match app.withdraw_last_prompt() {
        Ok(prompt_id) => prompt_id,
        Err(error) => {
            eprintln!("The cancelled prompt was not withdrawn: {error}");
            None
        }
    }
}
enum CompactionTask {
    Running(JoinHandle<(CompactionJob, Result<CompactionReport, AppError>)>),
    Completed(Result<CompactionReport, AppError>),
}
struct Compacting {
    task: CompactionTask,
    cancel: CancellationToken,
    id: String,
    started: Instant,
}
struct Authenticating {
    task: JoinHandle<(Application, Result<Value, AppError>)>,
    cancel: CancellationToken,
    id: Option<String>,
    attempt: Option<String>,
    /// The task requests a device code. A later task waits for the approval.
    start: bool,
}

/// A request that waits outside the loop, so that turn events continue.
enum Lookup {
    Usage(Result<Vec<spore_protocol::UsageAccount>, AppError>),
    ProxyStopped {
        id: String,
        stopped: Result<(), &'static str>,
    },
    /// A finished reply to one request.
    Reply(Value),
    Settings {
        id: String,
        snapshot: Result<spore_protocol::settings::Snapshot, String>,
    },
    JobsStopped {
        session_id: String,
        stopped: io::Result<()>,
    },
}

/// Run slow disk, process or network work and reply when it ends.
fn offload(
    lookups: &mut tokio::task::JoinSet<Lookup>,
    id: String,
    work: impl FnOnce() -> Result<Value, String> + Send + 'static,
) {
    lookups.spawn(async move {
        let outcome = tokio::task::spawn_blocking(work)
            .await
            .unwrap_or_else(|error| Err(format!("request failed: {error}")));
        Lookup::Reply(match outcome {
            Ok(value) => result(&id, value),
            Err(error) => spore_protocol::error(Some(&id), -32000, &error),
        })
    });
}

/// Apply a selection only when the primary application is idle. Keeping this
/// shared with immediate changes preserves validation and session persistence.
fn apply_selection(
    app: &mut Application,
    _settings: &spore_harness::settings_store::Store,
    command: &Command,
) -> Result<(), AppError> {
    match command {
        Command::SelectAccount {
            provider,
            account_id,
        } => app.select_account(provider, account_id),
        Command::SelectModel { provider, model } => app.select_model(provider, model),
        _ => unreachable!("only model and account selections can be deferred"),
    }
}

fn apply_pending_selections(
    app: &mut Application,
    settings: &spore_harness::settings_store::Store,
    selections: &mut std::collections::VecDeque<Command>,
) -> Result<(), AppError> {
    while let Some(command) = selections.pop_front() {
        apply_selection(app, settings, &command)?;
    }
    Ok(())
}

/// A runtime setting that changed while a turn owned the application. The
/// value is already saved. The application takes it when the turn ends.
enum Toggle {
    Adhd(bool),
    Mode(spore_policy::Mode),
    ApprovalPolicy(spore_policy::approval_policy::Mode),
    Delegation(bool),
    Fallback(Option<spore_harness::roles::RoleRoute>),
}

/// Bounded queue for writes received while manual compaction runs. The idle
/// application stays unchanged until the active interaction and compaction
/// finish.
const MAX_QUEUED_COMPACTION_WRITES: usize = 64;

enum PendingCompactionWrite {
    Settings(spore_protocol::settings::Update),
    Favorite(spore_protocol::FavoriteUpdate),
    ApprovalPolicy(spore_policy::approval_policy::Mode),
    GoalSet(String),
    GoalClear,
    GoalPause,
    GoalResume,
    GoalSave(String),
    GoalSelect(String),
    GoalUpdate(String, String),
    GoalDelete(String),
    Mode(spore_policy::Mode),
    Adhd(bool),
    Delegation(bool),
    Fallback(Option<spore_harness::roles::RoleRoute>),
    Yolo(bool),
    Tasks(spore_protocol::tasks::Update),
    Selection(Command),
    Thinking(Option<String>),
}

impl PendingCompactionWrite {
    fn queued_reply(&self) -> Value {
        let mut reply = json!({
            "queued": true,
            "deferred": true,
            "message": "Queued for after compaction and the current interaction finish."
        });
        match self {
            Self::Favorite(update) => {
                reply["session_id"] = json!(update.session);
                reply["prompt_id"] = json!(update.prompt_id);
                reply["favorite"] = json!(update.favorite);
            }
            Self::ApprovalPolicy(mode) => reply["approval_policy"] = json!(mode.as_str()),
            Self::GoalSet(objective) => reply["objective"] = json!(objective),
            Self::GoalClear => reply["cleared"] = json!(true),
            Self::Mode(mode) => {
                reply["mode"] = json!(if *mode == spore_policy::Mode::Act {
                    "act"
                } else {
                    "ask"
                })
            }
            Self::Adhd(enabled) => reply["adhd"] = json!(enabled),
            Self::Delegation(enabled) => reply["enabled"] = json!(enabled),
            Self::Fallback(route) => {
                reply["fallback"] = route
                    .as_ref()
                    .map_or(Value::Null, |route| json!(route.label()))
            }
            Self::Yolo(on) => reply["yolo"] = json!(on),
            _ => {}
        }
        reply
    }
}

fn compaction_session_change(command: &Command) -> bool {
    matches!(
        command,
        Command::NewSession
            | Command::Resume { .. }
            | Command::BranchSession { .. }
            | Command::RewindSession { .. }
            | Command::DeleteSession { .. }
            | Command::RestoreSession { .. }
            | Command::SetSandbox {
                backend: Some(_),
                ..
            }
            | Command::SetSandbox { reset: true, .. }
    )
}

/// Read-only commands stay available while manual compaction runs.
fn compaction_read_only(command: &Command) -> bool {
    matches!(
        command,
        Command::Cancel
            | Command::LoginCancel
            | Command::State
            | Command::Shutdown
            | Command::GoalStatus
            | Command::GoalList
            | Command::PermissionList
            | Command::ApprovalProfile
            | Command::Prompt { .. }
            | Command::Btw { .. }
            | Command::Request { .. }
            | Command::Exec { .. }
            | Command::Steer(..)
            | Command::ApproveTool { .. }
            | Command::AnswerQuestion(..)
            | Command::ReadInteraction { .. }
            | Command::ReadFavorite { .. }
            | Command::ReadTasks { .. }
            | Command::ApplySettings(_)
            | Command::GetSettings
            | Command::Usage
            | Command::Stats
            | Command::Jobs { .. }
            | Command::ListJobs { .. }
            | Command::ListAgents { .. }
            | Command::AgentDetail { .. }
            | Command::JobOutput { .. }
            | Command::ListSessions
            | Command::ListSessionTrash
            | Command::SessionTree { .. }
            | Command::ListModels
            | Command::ListAccounts { .. }
            | Command::ApiProxy(_)
            | Command::SetApprovalPolicy { mode: None }
            | Command::SetSandbox {
                backend: None,
                reset: false
            }
    )
}

/// Save one setting while a turn owns the application. The store needs only
/// the saved configuration, so the turn is not involved.
fn save_during_turn(
    store: &spore_harness::settings_store::Store,
    config: &Config,
    key: &str,
    value: Value,
) -> Result<(), String> {
    let revision = store
        .snapshot(config)
        .map_err(|error| error.to_string())?
        .revision;
    let update = spore_protocol::settings::Update {
        revision,
        changes: std::collections::BTreeMap::from([(key.to_owned(), value)]),
    };
    store
        .apply(&update)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Give the idle application every setting that changed during the turn, in
/// the order the user sent them. Returns one message for each change that failed.
async fn apply_toggles(app: &mut Application, toggles: &mut Vec<Toggle>) -> Vec<String> {
    let mut failures = Vec::new();
    for toggle in toggles.drain(..) {
        let outcome = match toggle {
            Toggle::Adhd(enabled) => {
                app.set_adhd(enabled);
                Ok(())
            }
            Toggle::Mode(mode) => app.set_mode_checked(mode),
            Toggle::ApprovalPolicy(mode) => app
                .set_approval_policy(mode)
                .map_err(|error| error.to_string()),
            Toggle::Delegation(enabled) => app
                .set_delegation(enabled)
                .await
                .map(|_| ())
                .map_err(|error| error.to_string()),
            Toggle::Fallback(route) => app.set_fallback(route).map_err(|error| error.to_string()),
        };
        if let Err(reason) = outcome {
            failures.push(reason);
        }
    }
    failures
}

/// Merge a saved settings update into the one the next interaction applies.
/// Later values win, and restart keys accumulate so one replacement process
/// picks all of them up.
fn defer_saved_settings(
    pending: &mut Option<spore_protocol::settings::Update>,
    restart: &mut Option<Vec<String>>,
    update: &spore_protocol::settings::Update,
) {
    let mut keys = spore_protocol::settings::restart_keys(&update.changes);
    if update
        .changes
        .get("pinned_model")
        .is_some_and(Value::is_null)
    {
        keys.retain(|key| key != "pinned_model");
    }
    if !keys.is_empty() {
        let merged = restart.get_or_insert_with(Vec::new);
        for key in keys {
            if !merged.contains(&key) {
                merged.push(key);
            }
        }
    }
    match pending {
        Some(existing) => {
            existing.revision = update.revision;
            existing.changes.extend(update.changes.clone());
        }
        None => *pending = Some(update.clone()),
    }
}

/// Put saved settings into the idle application. The store already holds the
/// values; this updates the config and policy that the next turn reads, so a
/// running turn keeps the configuration it started with.
fn apply_saved_settings(
    app: &mut Application,
    changes: &std::collections::BTreeMap<String, Value>,
    api_proxy: &mut api_proxy::control::Control,
    settings_store: &spore_harness::settings_store::Store,
) -> Result<(), String> {
    if let Some(value) = changes.get("mode") {
        let mode = if value.as_str() == Some("act") {
            spore_policy::Mode::Act
        } else {
            spore_policy::Mode::Ask
        };
        app.set_mode(mode);
    }
    app.apply_compaction_settings(changes);
    app.apply_storage_settings(changes);
    for name in spore_protocol::extensions::NAMES {
        if let Some(value) = changes.get(&format!("extensions.{name}")) {
            let enabled = value.as_bool().unwrap_or(true);
            match name {
                "typst" => app.config.extensions.typst = enabled,
                "ouro" => app.config.extensions.ouro = enabled,
                _ => unreachable!("closed extension catalog"),
            }
        }
    }
    // A pin lives in the session journal too. Drop the session pin here, or the
    // resumed session puts the cleared model back.
    if let Some(value) = changes.get("pinned_model") {
        let pinned = value
            .as_str()
            .and_then(|label| spore_harness::roles::RoleRoute::parse(label).ok());
        let unpinned = pinned.is_none();
        app.set_session_pin(pinned)
            .map_err(|error| error.to_string())?;
        if unpinned {
            app.refresh_route_after_unpin()
                .map_err(|error| error.to_string())?;
        }
    }
    if changes.keys().any(|key| {
        key.starts_with("default_models.") || matches!(key.as_str(), "provider" | "fallback")
    }) {
        let saved = spore_harness::config::Config::load(&spore_harness::state::config_path(
            &app.config.state_dir,
        ))
        .map_err(|error| error.to_string())?;
        app.apply_model_route_settings(&saved)
            .map_err(|error| error.to_string())?;
    }
    api_proxy.reload(&mut app.config, settings_store)
}

async fn publish_selection_state(
    app: &Application,
    snapshot: &mut Value,
    tx: &mpsc::Sender<Frame>,
    sequence: &mut u64,
) -> io::Result<()> {
    *snapshot = app.snapshot();
    *sequence += 1;
    send(
        tx,
        notification(&Event {
            sequence: *sequence,
            turn_id: None,
            kind: EventKind::State {
                snapshot: snapshot.clone().into(),
            },
        }),
    )
    .await?;
    let kind = match app.list_accounts(None) {
        Ok(accounts) => EventKind::AccountsState { accounts },
        Err(error) => EventKind::Notice {
            message: format!(
                "Selection applied, but account metadata could not be refreshed: {error}"
            ),
        },
    };
    *sequence += 1;
    send(
        tx,
        notification(&Event {
            sequence: *sequence,
            turn_id: None,
            kind,
        }),
    )
    .await
}

struct LoopState {
    application: Option<Application>,
    running: Option<Running>,
    /// Account the running turn started on, so a quota failure can tell whether
    /// selection actually moved to another account.
    turn_account: Option<String>,
    /// Accounts already continued into for the current user prompt. Each move
    /// adds one, so the chain stops before it revisits an account.
    continued_accounts: Vec<String>,
    compacting: Option<Compacting>,
    compaction_events: Option<mpsc::Receiver<AgentEvent>>,
    authenticating: Option<Authenticating>,
    login_id: Option<String>,
    /// Config and worker used to open the detached side application on demand.
    side_config: Config,
    side_worker: PathBuf,
    secrets: std::sync::Arc<spore_harness::secrets::SecretFilter>,
    /// Detached side agent. It owns its own session, so a `/btw` question never
    /// waits for the turn that owns the main application.
    side: Option<Application>,
    side_running: Option<Running>,
    /// Writer for the session journal that stays usable while a turn owns the
    /// application. Refreshed whenever the application returns.
    journal: Option<spore_harness::sessions::JournalHandle>,
    /// Shared handles that let the server tighten the running turn. The approval
    /// guard and the tool policy live behind `Arc`, so a turn that owns the
    /// application still sees a change.
    guard: Option<std::sync::Arc<spore_policy::guard::Guard>>,
    policy: Option<std::sync::Arc<std::sync::RwLock<spore_policy::ToolPolicy>>>,
    /// Time of the last trim after a read from disk, in nanoseconds since the
    /// server started. A scroll session must not trim on every request.
    last_trim: std::sync::atomic::AtomicU64,
    /// When the server started. It turns `last_trim` into a clock reading.
    started: std::time::Instant,
}

impl LoopState {
    fn new(application: Application) -> Self {
        Self {
            side_config: application.config.clone(),
            side_worker: application.worker().to_path_buf(),
            secrets: application.secret_filter(),
            side: None,
            side_running: None,
            journal: Some(application.journal_handle()),
            guard: application.guard_handle(),
            policy: Some(application.policy_handle()),
            application: Some(application),
            running: None,
            turn_account: None,
            continued_accounts: Vec::new(),
            compacting: None,
            compaction_events: None,
            authenticating: None,
            login_id: None,
            last_trim: std::sync::atomic::AtomicU64::new(0),
            started: std::time::Instant::now(),
        }
    }
    /// Return free pages after a read from disk, at most once per window. A
    /// running turn is never trimmed, because its own buffers are live.
    fn trim_after_read(&self) {
        if self.running.is_some() || self.compacting.is_some() {
            return;
        }
        spore_harness::memory::release_free_memory_throttled(
            &self.last_trim,
            self.started.elapsed(),
        );
    }
    /// Time of the last trim, for the throttled-trim tests.
    #[cfg(test)]
    fn trim_clock(&self) -> &std::sync::atomic::AtomicU64 {
        &self.last_trim
    }
    /// Take the detached side application for a new or continued side turn.
    /// Without a named session, every detached question owns a fresh session, so
    /// the previous one is released rather than reused. A named session reuses
    /// the cached application when it owns that session; otherwise the journal is
    /// reopened explicitly. A cached application for another session is dropped.
    /// Opening is independent of the main application, so this works while a turn
    /// owns it.
    async fn take_side(&mut self, session: Option<&str>) -> Result<Application, AppError> {
        let Some(session) = session else {
            self.side = None;
            let mut app =
                Application::open_detached(self.side_config.clone(), self.side_worker.clone())
                    .await?;
            app.share_secret_filter(self.secrets.clone())?;
            return Ok(app);
        };
        if self.side_matches(session) {
            return self
                .side
                .take()
                .ok_or_else(|| AppError::Config("detached session is unavailable".into()));
        }
        self.side = None;
        let mut app = Application::open_detached_session(
            self.side_config.clone(),
            self.side_worker.clone(),
            session,
        )
        .await?;
        app.share_secret_filter(self.secrets.clone())?;
        Ok(app)
    }
    fn side_matches(&self, session: &str) -> bool {
        self.side
            .as_ref()
            .is_some_and(|side| side.session_id() == session)
    }
    fn put_side(&mut self, side: Application) {
        self.side = Some(side);
    }
    fn side_running(&self) -> Option<&Running> {
        self.side_running.as_ref()
    }
    fn take_side_running(&mut self) -> Option<Running> {
        self.side_running.take()
    }
    fn set_side_running(&mut self, running: Running) {
        self.side_running = Some(running);
    }
    /// Refusal text used when a command needs the idle application but the
    /// application is inside a running task. Callers may replace it with a
    /// command-specific message.
    const UNAVAILABLE: &'static str = "wait for the active turn before using this command";
    fn application(&self) -> Option<&Application> {
        self.application.as_ref()
    }
    fn application_mut(&mut self) -> Option<&mut Application> {
        self.application.as_mut()
    }
    /// Borrow the idle application mutably, or report that a task owns it.
    fn idle_mut(&mut self) -> Result<&mut Application, &'static str> {
        self.application.as_mut().ok_or(Self::UNAVAILABLE)
    }
    /// Take the idle application, or report that a task owns it.
    fn take_idle(&mut self) -> Result<Application, &'static str> {
        self.application.take().ok_or(Self::UNAVAILABLE)
    }
    fn take_application(&mut self) -> Option<Application> {
        self.application.take()
    }
    fn set_application(&mut self, mut application: Application) {
        // Records a handle wrote during the turn join the application's list
        // before anything reads it.
        application.sync_journal();
        self.journal = Some(application.journal_handle());
        self.guard = application.guard_handle();
        self.policy = Some(application.policy_handle());
        self.application = Some(application);
    }
    fn running(&self) -> Option<&Running> {
        self.running.as_ref()
    }
    fn take_running(&mut self) -> Option<Running> {
        self.running.take()
    }
    fn set_running(&mut self, running: Running) {
        self.running = Some(running);
    }
}

/// What the server must know about the session while a turn owns the
/// application: how many records the journal holds and its page list. The
/// records themselves stay in the application and on disk. Reads that happen
/// during a turn load them from disk, so the server never keeps a second copy.
struct HistoryCache {
    /// Records the confirmed journal holds.
    len: usize,
    pages: Vec<Page>,
}

impl HistoryCache {
    #[cfg(test)]
    fn new(records: &[Value]) -> Self {
        Self {
            len: records.len(),
            pages: spore_harness::pages::index(records),
        }
    }

    fn from_app(app: &Application) -> Self {
        let archive = app.display_archive();
        Self {
            len: app.display_records().len(),
            pages: spore_harness::pages::index_with_archive(
                app.display_records(),
                archive.as_ref(),
            ),
        }
    }

    /// Mirror the application's journal.
    fn replace_from(&mut self, app: &Application) {
        *self = Self::from_app(app);
    }

    fn len(&self) -> usize {
        self.len
    }

    fn pages(&self) -> &[Page] {
        &self.pages
    }

    /// A user prompt became durable. It opens one page after the last page.
    fn add_prompt(&mut self, prompt_id: u64, archived: Option<bool>) {
        self.len += 1;
        self.pages.push(Page {
            prompt_id,
            index: self.pages.len(),
            archived,
            favorite: false,
            detached: false,
        });
    }

    /// A checkpoint became durable. Every earlier page is archived.
    fn add_checkpoint(&mut self, through: u64) {
        self.len += 1;
        for page in self.pages.iter_mut().filter(|page| !page.detached) {
            page.archived = Some(page.prompt_id <= through);
        }
    }

    /// A favorite record became durable.
    fn add_favorite(&mut self, prompt_id: u64, favorite: bool) {
        self.len += 1;
        if let Some(page) = self
            .pages
            .iter_mut()
            .find(|page| page.prompt_id == prompt_id)
        {
            page.favorite = favorite;
        }
    }
}

/// The journal records the confirmed cache covers, read from disk. A turn keeps
/// appending, so the read stops at the records the cache counts. The archived
/// part comes back as stubs with a reader for the originals.
fn confirmed_records(
    state_dir: &str,
    session: &str,
    cache: &HistoryCache,
) -> std::io::Result<(Vec<Value>, Option<spore_harness::sessions::ArchiveReader>)> {
    let (mut records, archive) =
        spore_harness::sessions::read_live_lite(std::path::Path::new(state_dir), session)?;
    records.truncate(cache.len());
    Ok((records, archive))
}

/// The records a display read needs. An idle application lends its own. While a
/// turn owns it, the confirmed records come from disk and live for one reply.
fn display_records_for<'a>(
    app: Option<&'a Application>,
    state_dir: &str,
    session: &str,
    cache: &HistoryCache,
) -> std::io::Result<(
    std::borrow::Cow<'a, [Value]>,
    Option<spore_harness::sessions::ArchiveReader>,
)> {
    match app {
        Some(app) => Ok((
            std::borrow::Cow::Borrowed(app.display_records()),
            app.display_archive(),
        )),
        None => {
            let (records, archive) = confirmed_records(state_dir, session, cache)?;
            Ok((std::borrow::Cow::Owned(records), archive))
        }
    }
}

/// Save a favorite while a turn owns the application. The check runs on the
/// confirmed records, and the write goes through the shared journal handle.
fn favorite_during_turn(
    journal: Option<&spore_harness::sessions::JournalHandle>,
    cache: &mut HistoryCache,
    state_dir: &str,
    update: &FavoriteUpdate,
) -> Result<Value, String> {
    let journal = journal.ok_or("session unavailable")?;
    let (records, archive) =
        confirmed_records(state_dir, &update.session, cache).map_err(|error| error.to_string())?;
    spore_harness::pages::validate_metadata_with_archive(&records, archive.as_ref())
        .map_err(|error| error.to_string())?;
    let mut page = spore_harness::pages::index_with_archive(&records, archive.as_ref())
        .into_iter()
        .find(|page| page.prompt_id == update.prompt_id)
        .ok_or("prompt identity does not exist")?;
    if page.favorite != update.favorite {
        let record =
            json!({"type":"page_favorite","prompt_id":update.prompt_id,"favorite":update.favorite});
        journal.append(record).map_err(|error| error.to_string())?;
        cache.add_favorite(update.prompt_id, update.favorite);
        page.favorite = update.favorite;
    }
    Ok(json!({"session_id":update.session,"page":page}))
}

fn login_notification(attempt: &str, status: &str, message: &str) -> Value {
    json!({"jsonrpc":"2.0","method":"login","params":{"login_id":attempt,"status":status,"message":message}})
}
/// What the footer names: the route that serves the next turn. A silent change
/// leaves it naming a provider and model that no longer answer.
fn route_identity(snapshot: &Value) -> (Value, Value, Value, Value) {
    (
        snapshot["provider"].clone(),
        snapshot["model"].clone(),
        snapshot["route_role"].clone(),
        snapshot["account"].clone(),
    )
}

/// Choose the route and account for the next turn, then publish the footer
/// state before the turn starts. Waiting for the turn to end would leave the
/// footer naming a route that no longer answers.
async fn announce_route(
    app: &mut Application,
    events: &mpsc::Sender<AgentEvent>,
    snapshot: &mut Value,
    tx: &mpsc::Sender<Frame>,
    sequence: &mut u64,
) -> io::Result<()> {
    let previous = snapshot.clone();
    app.prepare_route(events).await;
    let current = app.snapshot();
    if route_changed(&previous, &current) {
        publish_selection_state(app, snapshot, tx, sequence).await?;
    } else {
        *snapshot = current;
    }
    Ok(())
}

/// True when the refreshed snapshot describes a different route than `previous`.
fn route_changed(previous: &Value, snapshot: &Value) -> bool {
    route_identity(previous) != route_identity(snapshot)
}

/// Terminal marker a goal turn ends with: `true` for completion, `false` for a
/// reported blocker, plus its argument. Only a line of its own counts, so the
/// contract text quoted inside an answer is not mistaken for a marker.
fn terminal_control_line(text: &str) -> Option<&str> {
    let mut fence: Option<(char, usize)> = None;
    let mut terminal = None;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let first = line.chars().next()?;
        let count = line.chars().take_while(|ch| *ch == first).count();
        if let Some((delimiter, length)) = fence {
            if first == delimiter && count >= length && line[count..].trim().is_empty() {
                fence = None;
            }
            terminal = None;
        } else if matches!(first, '`' | '~') && count >= 3 {
            fence = Some((first, count));
            terminal = None;
        } else {
            terminal = Some(line);
        }
    }
    terminal
}

fn goal_marker(text: &str) -> Option<(bool, String)> {
    let line = terminal_control_line(text)?;
    let (complete, argument) = match line.strip_prefix("GOAL_COMPLETE:") {
        Some(argument) => (true, argument),
        None => (false, line.strip_prefix("GOAL_BLOCKED:")?),
    };
    let argument = argument
        .trim()
        .chars()
        .take(spore_harness::goals::MAX_OUTPUT_CHARS)
        .collect();
    Some((complete, argument))
}

/// What one finished turn means for the active goal.
#[derive(Debug, PartialEq, Eq)]
enum GoalStep {
    /// The objective was met, with the result the turn reported.
    Complete(String),
    /// The turn reported a blocker; the goal stops with that reason.
    Blocked(String),
    /// A budget ran out.
    Budget(String),
    /// The turn failed or was cancelled, so the goal waits for the user.
    Pause(String),
    /// The goal is still open: start its next turn.
    Continue(String),
}

/// Advance an active goal by one finished turn. `None` means no goal is active,
/// so an ordinary turn stays an ordinary turn.
fn goal_step(
    goals: &spore_harness::goals::Goals,
    text: &str,
    turn_status: &str,
    tokens: u64,
) -> io::Result<Option<GoalStep>> {
    use spore_harness::goals::Status;
    let Some(goal) = goals.load()? else {
        return Ok(None);
    };
    if goal.status != Status::Active {
        return Ok(None);
    }
    if let Some(reason) = terminal_control_line(text)
        .and_then(|line| line.strip_prefix("GOAL_PAUSED:"))
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
    {
        let accounted = goals.record_turn(tokens)?;
        if accounted.status == Status::Stopped {
            return Ok(Some(GoalStep::Budget(
                accounted
                    .stop_reason
                    .unwrap_or_else(|| "goal budget exhausted".into()),
            )));
        }
        goals.pause()?;
        return Ok(Some(GoalStep::Pause(format!(
            "user-requested pause: {}",
            clip_bytes(reason, 200)
        ))));
    }
    if let Some(step) = goal_reported_step(goals, text)? {
        return Ok(Some(step));
    }
    // A failed or cancelled turn is not evidence about the goal. Retrying it
    // automatically would loop on the same failure, so the goal waits.
    if turn_status != "completed" {
        goals.pause()?;
        return Ok(Some(GoalStep::Pause(turn_status.to_owned())));
    }
    let goal = goals.record_turn(tokens)?;
    if goal.status == Status::Stopped {
        return Ok(Some(GoalStep::Budget(
            goal.stop_reason
                .unwrap_or_else(|| "goal budget exhausted".into()),
        )));
    }
    Ok(Some(GoalStep::Continue(continuation_prompt(
        &goal.objective,
    ))))
}

/// The goal an explicit terminal marker in `text` settles. Only a marker on a
/// line of its own counts, and only for an active goal.
fn goal_reported_step(
    goals: &spore_harness::goals::Goals,
    text: &str,
) -> io::Result<Option<GoalStep>> {
    use spore_harness::goals::Status;
    let Some((complete, argument)) = goal_marker(text).filter(|(_, argument)| !argument.is_empty())
    else {
        return Ok(None);
    };
    match goals.load()? {
        Some(goal) if goal.status == Status::Active => {}
        _ => return Ok(None),
    }
    if complete {
        let argument = clip_bytes(&argument, spore_harness::goals::MAX_OUTPUT_CHARS);
        goals.complete(std::slice::from_ref(&argument))?;
        return Ok(Some(GoalStep::Complete(argument)));
    }
    // The goal store caps a stop reason at 200 bytes. A longer reason must not
    // leave the goal active, or the idle fallback would restart it forever.
    let argument = clip_bytes(&argument, 200);
    goals.stop(&argument)?;
    Ok(Some(GoalStep::Blocked(argument)))
}

/// The longest prefix of `text` that fits `limit` bytes and ends on a character boundary.
fn clip_bytes(text: &str, limit: usize) -> String {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].trim_end().to_owned()
}

/// The message that tells the user how a goal turn ended.
fn goal_notice(step: GoalStep) -> String {
    match step {
        GoalStep::Complete(output) => format!("Goal complete: {output}"),
        GoalStep::Blocked(reason) => format!("Goal blocked: {reason}"),
        GoalStep::Budget(reason) => format!("Goal stopped: {reason}"),
        GoalStep::Pause(status) => {
            format!("Goal paused after a {status} turn; /goal resume continues it.")
        }
        // Continuing is a prompt, not a notice; this arm is never rendered.
        GoalStep::Continue(_) => String::new(),
    }
}

fn session_goals(
    state_dir: &std::path::Path,
    snapshot: &Value,
) -> io::Result<spore_harness::goals::Goals> {
    let session = snapshot["session"]
        .as_str()
        .filter(|session| !session.is_empty())
        .ok_or_else(|| io::Error::other("the session identity is unavailable"))?;
    spore_harness::goals::Goals::for_session(state_dir.to_path_buf(), session)
}

/// Notice for a turn that is retried automatically: it settles the goal only
/// when it reports an outcome outright, because the work runs again.
fn goal_reported_notice(app: &Application, text: &str) -> Option<String> {
    let goals =
        spore_harness::goals::Goals::for_session(app.config.state_dir.clone(), app.session_id())
            .ok()?;
    match goal_reported_step(&goals, text) {
        Ok(Some(step)) => Some(goal_notice(step)),
        Ok(None) => None,
        Err(error) => Some(format!("Goal not advanced: {error}")),
    }
}

/// The records a decision about one input reads. An idle application lends its
/// own, so no copy is made.
fn display_records<'a>(state: &'a LoopState, snapshot: &Value) -> std::borrow::Cow<'a, [Value]> {
    if let Some(app) = state.application() {
        return std::borrow::Cow::Borrowed(app.display_records());
    }
    let state_dir = snapshot["state_dir"].as_str().unwrap_or_default();
    let session = snapshot["session"].as_str().unwrap_or_default();
    spore_harness::sessions::read_live_lite(std::path::Path::new(state_dir), session)
        .map(|(records, _)| std::borrow::Cow::Owned(records))
        .unwrap_or_else(|_| std::borrow::Cow::Owned(Vec::new()))
}

/// Record in the journal that this question received its answer, so a resumed
/// session never answers it again.
fn record_question_answer(state: &LoopState, session: &str, question_id: &str) {
    let Some(journal) = state.journal.as_ref() else {
        return;
    };
    let record = spore_harness::acks::question_record(session, question_id);
    if let Err(error) = journal.append(record) {
        eprintln!("spore-server: question acknowledgment was not recorded: {error}");
    }
}

/// Prompt that hands an unfinished goal back for its next turn.
fn idle_goal_prompt(app: &Application) -> Option<String> {
    let goals =
        spore_harness::goals::Goals::for_session(app.config.state_dir.clone(), app.session_id())
            .ok()?;
    match goals.load() {
        Ok(Some(goal)) if goal.status == spore_harness::goals::Status::Active => {
            Some(continuation_prompt(&goal.objective))
        }
        _ => None,
    }
}

fn continuation_prompt(objective: &str) -> String {
    format!(
        "Continue following the goal.\n\n\
         Objective: {objective}\n\n\
         The previous turn ended, but the objective is not complete. Do not stop to ask \
         for confirmation, and do not end the turn because one step finished. Pick up the \
         next unfinished step, verify it, keep the tree clean, and continue working.\n\n\
         Context-window pressure, a large scope, and unfinished coverage are not blockers. \
         Save progress, evidence, and the next step in a durable checkpoint. The host compacts \
         context automatically and continues active goals across turns. No model-callable \
         compaction tool is required. Resume from the checkpoint after compaction. Do not \
         confuse the context window with the cumulative goal token budget. Preserve goal \
         budgets and security controls. Report an actual compaction failure with its observed \
         error, not a predicted lack of context. A blocked subtask does not block independent \
         work. Record its blocker and continue other authorized steps. Emit GOAL_BLOCKED only \
         when no further authorized progress is possible.\n\n\
         If the user asks to stop, pause, or finish this iteration and then stop, honor the request. Answer the message and save a checkpoint. End with `GOAL_PAUSED: <reason>` on the final line. Do not pause for quoted examples or requests to continue.\n\n\
         When the goal is complete or genuinely blocked, end with one marker line of its own:\n\n\
         - `GOAL_COMPLETE: <durable result>` - the objective is met. Put the concrete output \
         in the argument: what changed, which checks passed, which commit.\n\
         - `GOAL_BLOCKED: <reason>` - only for a real blocker: missing access, approval, \
         credentials, hardware, or a decision only the user can make. Say what is needed to \
         unblock it.\n\n\
         If work remains and nothing blocks it, emit neither marker. The goal controller \
         starts the next turn automatically, counts it against the token budget, and keeps \
         going until the objective is complete, the budget runs out, or you report a blocker."
    )
}

/// How one finished turn leaves the active goal: the notice that says what
/// happened, and the prompt that starts the next goal turn when one is due.
fn goal_follow(
    app: &Application,
    text: &str,
    status: &str,
    previous: &Value,
    snapshot: &Value,
) -> (Option<String>, Option<String>) {
    let tokens = snapshot["usage"]["output_tokens"]
        .as_u64()
        .unwrap_or(0)
        .saturating_sub(previous["usage"]["output_tokens"].as_u64().unwrap_or(0));
    let goals =
        spore_harness::goals::Goals::for_session(app.config.state_dir.clone(), app.session_id())
            .ok();
    let Some(goals) = goals else {
        return (
            Some("Goal not advanced: session identity is invalid".into()),
            None,
        );
    };
    match goal_step(&goals, text, status, tokens) {
        Ok(Some(GoalStep::Continue(prompt))) => (None, Some(prompt)),
        Ok(Some(step)) => (Some(goal_notice(step)), None),
        // A goal that cannot be advanced must say so, or the user sees a goal
        // that quietly stops moving. It also pauses: an active goal would be
        // restarted by the idle fallback and fail the same way again.
        Err(error) => {
            let _ = goals.pause();
            (Some(format!("Goal not advanced and paused: {error}")), None)
        }
        Ok(None) => (None, None),
    }
}

/// Whether the event describes the application's own session rather than the
/// answer it produced. The detached side agent owns a separate session, so these
/// events must not be replayed into the client reading the main one. `BtwSaved`
/// is not session scoped: it carries the page the detached answer was written
/// to, which the client needs in order to tell the two pages apart.
fn session_scoped(event: &AgentEvent) -> bool {
    matches!(
        event,
        AgentEvent::PromptSaved { .. }
            | AgentEvent::ContextCommitted { .. }
            | AgentEvent::ContextSize { .. }
            | AgentEvent::SteeringApplied { .. }
            | AgentEvent::SteeringRejected { .. }
    )
}
fn protocol_activity(activity: spore_models::RequestActivity) -> spore_protocol::RequestActivity {
    use spore_models::RequestActivity as Source;
    use spore_protocol::RequestActivity as Target;
    match activity {
        Source::WaitingForModel => Target::WaitingForModel,
        Source::Thinking => Target::Thinking,
        Source::Retrying => Target::Retrying,
        Source::SwitchingAccount => Target::SwitchingAccount,
        Source::SwitchingModel => Target::SwitchingModel,
    }
}

/// First `limit` characters of a string argument.
fn clipped(value: &Value, limit: usize) -> Option<String> {
    value
        .as_str()
        .map(|text| text.chars().take(limit).collect())
}

/// Only bounded display-only preview fields and allowlisted numeric/identity
/// fields cross this event surface, never arbitrary arguments. Write/edit text
/// is truncated for rendering and is not the full tool input.
fn display_arguments(arguments: &Value) -> Value {
    let mut forwarded = json!({
        "command": clipped(&arguments["command"], 2048),
        "path": clipped(&arguments["path"], 2048),
        "action": clipped(&arguments["action"], 32),
        "id": clipped(&arguments["id"], 64),
        "session": clipped(&arguments["session"], 128),
        "timeout_ms": arguments["timeout_ms"].as_u64(),
        "wait_ms": arguments["wait_ms"].as_u64(),
        "offset": arguments["offset"].as_u64(),
        "limit": arguments["limit"].as_u64(),
        "content": clipped(&arguments["content"], 32768),
        "old_text": clipped(&arguments["old_text"], 32768),
        "new_text": clipped(&arguments["new_text"], 32768),
        "task": clipped(&arguments["task"], 32768),
        "query": clipped(&arguments["query"], 128),
        "load": clipped(&arguments["load"], 128)
    });
    let mut edits = Vec::new();
    let mut remaining = 32768usize;
    if let Some(items) = arguments["edits"].as_array() {
        let valid = items
            .iter()
            .filter_map(|item| Some((item["old_text"].as_str()?, item["new_text"].as_str()?)));
        for (old_text, new_text) in valid.take(64) {
            if remaining == 0 {
                break;
            }
            let old_text: String = old_text.chars().take(remaining.min(8192)).collect();
            remaining -= old_text.chars().count();
            let new_text: String = new_text.chars().take(remaining.min(8192)).collect();
            remaining -= new_text.chars().count();
            edits.push(json!({"old_text": old_text, "new_text": new_text}));
        }
    }
    if !edits.is_empty() {
        forwarded["edits"] = Value::Array(edits);
    }
    forwarded
}
async fn forward(
    tx: &mpsc::Sender<Frame>,
    event: AgentEvent,
    turn: &str,
    sequence: &mut u64,
) -> io::Result<()> {
    *sequence += 1;
    let kind = match event {
        AgentEvent::ApprovalRequested { request } => match serde_json::from_value(request) {
            Ok(request) => EventKind::ToolApprovalRequested { request },
            Err(_) => EventKind::Notice {
                message: "approval request was malformed".into(),
            },
        },
        AgentEvent::Notice { message } => EventKind::Notice { message },
        AgentEvent::Started => EventKind::TurnStarted,
        AgentEvent::Route {
            provider,
            model,
            role,
            thinking,
            context_tokens,
        } => EventKind::Route {
            provider,
            model,
            role,
            thinking,
            context_tokens,
        },
        AgentEvent::RequestActivity { activity } => EventKind::RequestActivity {
            activity: protocol_activity(activity),
        },
        AgentEvent::ContextCompaction { active, stage } => {
            EventKind::ContextCompaction { active, stage }
        }
        AgentEvent::CompactionReport {
            elapsed_ms,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            reused,
            fallback,
            discarded,
        } => EventKind::CompactionReport {
            elapsed_ms,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            reused,
            fallback,
            discarded,
        },
        AgentEvent::ContextSize { tokens } => EventKind::ContextSize {
            tokens,
            estimated: true,
        },
        AgentEvent::Elapsed { elapsed_ms } => EventKind::TurnElapsed { elapsed_ms },
        AgentEvent::SteeringApplied {
            id,
            text,
            prompt_id,
        } => EventKind::SteeringApplied {
            id,
            text,
            prompt_id,
        },
        AgentEvent::SteeringRejected { id } => EventKind::SteeringRejected { id },
        AgentEvent::PromptSaved {
            prompt_id,
            total,
            archived,
        } => EventKind::PageState {
            page: Page {
                prompt_id,
                index: total.saturating_sub(1),
                archived,
                favorite: false,
                detached: false,
            },
            total,
        },
        AgentEvent::BtwSaved {
            prompt_id,
            index,
            total,
        } => EventKind::PageState {
            page: Page {
                prompt_id,
                index,
                archived: Some(false),
                favorite: false,
                detached: true,
            },
            total,
        },
        AgentEvent::ContextCommitted { through, .. } => EventKind::ContextArchived { through },
        AgentEvent::Delta { text } => EventKind::TextDelta { text },
        AgentEvent::ReasoningDelta { text } => EventKind::ReasoningDelta { text },
        AgentEvent::ResponseDiscarded {
            text_bytes,
            reasoning_bytes,
        } => EventKind::ResponseDiscarded {
            text_bytes,
            reasoning_bytes,
        },
        AgentEvent::Skill { name, content } => EventKind::Skill { name, content },
        AgentEvent::RequestStarted {
            request_id,
            purpose,
            prompt_sha256,
            tool_schema_sha256,
            profile,
            agent_backend,
        } => EventKind::RequestStarted {
            request_id,
            purpose,
            prompt_sha256,
            tool_schema_sha256,
            profile,
            agent_backend,
        },
        AgentEvent::RequestComposition {
            request_id,
            purpose,
            attempt,
            sizes,
            input_tokens,
        } => EventKind::RequestComposition {
            request_id,
            purpose,
            attempt,
            sizes,
            input_tokens,
        },
        AgentEvent::RequestSent {
            request_id,
            elapsed_ms,
        } => EventKind::RequestSent {
            request_id,
            elapsed_ms,
        },
        AgentEvent::RequestHeaders {
            request_id,
            status,
            retries,
            headers,
        } => EventKind::RequestHeaders {
            request_id,
            status,
            retries,
            headers,
        },
        AgentEvent::RequestFirstResponse {
            request_id,
            elapsed_ms,
        } => EventKind::RequestFirstResponse {
            request_id,
            elapsed_ms,
        },
        AgentEvent::RequestFinished {
            request_id,
            elapsed_ms,
            first_response_ms,
            outcome,
        } => EventKind::RequestFinished {
            request_id,
            elapsed_ms,
            first_response_ms,
            outcome,
        },
        AgentEvent::ToolStarted {
            id,
            name,
            arguments,
        } => {
            let forwarded = display_arguments(&arguments);
            EventKind::ToolStarted {
                id,
                name,
                arguments: forwarded,
            }
        }
        AgentEvent::ToolFinished {
            id,
            output,
            is_error,
        } => EventKind::ToolFinished {
            id,
            output,
            is_error,
        },
        AgentEvent::ToolTiming {
            id,
            name,
            duration_ms,
        } => EventKind::ToolTiming {
            id,
            name,
            duration_ms,
        },
        AgentEvent::VerificationEvidence {
            id,
            tool,
            command_sha256,
            state_sha256,
            status,
            coverage,
            coverage_complete,
            applicability,
            prior_applicable,
            prior_status,
            invalidated_by,
            reason,
        } => EventKind::VerificationEvidence {
            id,
            tool,
            command_sha256,
            state_sha256,
            status,
            coverage,
            coverage_complete,
            applicability,
            prior_applicable,
            prior_status,
            invalidated_by,
            reason,
        },
        AgentEvent::Usage(usage) => EventKind::Usage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_write_tokens,
        },
        AgentEvent::Finished {
            text,
            status,
            prompt_id,
            elapsed_ms,
        } => EventKind::TurnFinished {
            text,
            status,
            prompt_id,
            elapsed_ms,
        },
    };
    send(
        tx,
        notification(&Event {
            sequence: *sequence,
            turn_id: Some(turn.into()),
            kind,
        }),
    )
    .await
}

async fn job_notifications(
    jobs: Option<&spore_harness::jobs::Handle>,
    sequence: &mut u64,
    tx: &mpsc::Sender<Frame>,
    announce_completions: bool,
) -> io::Result<()> {
    let Some(jobs) = jobs else {
        return Ok(());
    };
    let session_id = jobs.session()?;
    let listed = match jobs.list(&session_id).await {
        Ok(listed) if announce_completions => jobs
            .claim_completions(&session_id)
            .await
            .map(|claimed| (listed, claimed)),
        Ok(listed) => Ok((listed, Vec::new())),
        Err(error) => Err(error),
    };
    let events = match listed {
        Ok((listed, claimed)) => {
            let mut events = vec![EventKind::JobsState {
                session_id,
                jobs: listed,
            }];
            events.extend(
                claimed
                    .into_iter()
                    .map(|job| EventKind::JobCompleted { job }),
            );
            events
        }
        Err(error) => vec![EventKind::JobStorageError {
            session_id,
            message: error.to_string(),
        }],
    };
    for kind in events {
        *sequence += 1;
        send(
            tx,
            notification(&Event {
                sequence: *sequence,
                turn_id: None,
                kind,
            }),
        )
        .await?;
    }
    Ok(())
}

/// Write queued frames to the output until the queue closes or a write fails.
async fn write_frames<W: AsyncWrite + Unpin>(
    mut output: W,
    mut out_rx: mpsc::Receiver<Frame>,
    stop: CancellationToken,
    secrets: Option<std::sync::Arc<spore_harness::secrets::SecretFilter>>,
) -> io::Result<()> {
    let mut admitted = false;
    while let Some(queued) = out_rx.recv().await {
        let Frame {
            mut value,
            flushed,
            history,
        } = queued;
        if let Some(secrets) = &secrets {
            // Streaming tokens use the dictionary already refreshed at request
            // admission. Refresh full command/job results and RPC responses.
            let refresh = !admitted
                || !history
                    && matches!(
                        value["params"]["event"].as_str(),
                        None | Some(
                            "tool_finished"
                                | "exec_finished"
                                | "job_completed"
                                | "jobs_state"
                                | "turn_finished"
                        )
                    );
            let snapshot = if refresh {
                secrets.refreshed().await
            } else {
                secrets.cached()
            };
            match snapshot {
                Ok(snapshot) => {
                    snapshot.display(&mut value);
                    admitted = true;
                }
                Err(error) => {
                    stop.cancel();
                    return Err(error);
                }
            }
        }
        let mut frame = serde_json::to_vec(&value).map_err(io::Error::other)?;
        frame.push(b'\n');
        let result = tokio::time::timeout(Duration::from_secs(3), async {
            output.write_all(&frame).await?;
            output.flush().await
        })
        .await;
        let failure = match result {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error),
            Err(_) => Some(io::Error::other("protocol output deadline exceeded")),
        };
        if let Some(error) = failure {
            stop.cancel();
            return Err(error);
        }
        if let Some(flushed) = flushed {
            let _ = flushed.send(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod frame_size_tests {
    use super::*;

    #[tokio::test]
    async fn history_replies_are_masked_without_a_new_scan() {
        let work = tempfile::tempdir().unwrap();
        let dotenv = work.path().join(".env");
        let filter = spore_harness::secrets::SecretFilter::new(
            work.path().to_owned(),
            work.path().join("state"),
        );
        std::fs::write(&dotenv, "API_KEY=first-private-value\n").unwrap();
        let (tx, rx) = mpsc::channel(4);
        let (writer, reader) = tokio::io::duplex(4096);
        let task = tokio::spawn(write_frames(
            writer,
            rx,
            CancellationToken::new(),
            Some(filter),
        ));
        let mut lines = BufReader::new(reader).lines();
        let text = serde_json::json!("first-private-value later-private-value");
        send(&tx, result("1", text.clone())).await.unwrap();
        lines.next_line().await.unwrap().unwrap();
        std::fs::write(&dotenv, "API_KEY=later-private-value\n").unwrap();
        send_history(&tx, result("2", text.clone())).await.unwrap();
        let history = lines.next_line().await.unwrap().unwrap();
        assert!(!history.contains("first-private-value"), "{history}");
        assert!(history.contains("later-private-value"), "{history}");
        send(&tx, result("3", text)).await.unwrap();
        let reply = lines.next_line().await.unwrap().unwrap();
        assert!(!reply.contains("later-private-value"), "{reply}");
        drop(tx);
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn large_final_events_are_written_in_full_and_acknowledged() {
        let text = "ação 🦀\n\"quoted\"\\".repeat(100_000);
        let value = notification(&Event {
            sequence: 1,
            turn_id: Some("large".into()),
            kind: EventKind::TurnFinished {
                text: text.clone(),
                status: "completed".into(),
                prompt_id: None,
                elapsed_ms: None,
            },
        });
        let mut expected = serde_json::to_vec(&value).unwrap();
        expected.push(b'\n');
        assert!(expected.len() > 1_048_576);
        let (writer, reader) = tokio::io::duplex(1024);
        let (tx, rx) = mpsc::channel(2);
        let (ack_tx, ack_rx) = oneshot::channel();
        tx.send(Frame {
            value,
            flushed: Some(ack_tx),
            history: false,
        })
        .await
        .unwrap();
        tx.send(Frame {
            value: json!({"next":true}),
            flushed: None,
            history: false,
        })
        .await
        .unwrap();
        drop(tx);
        let stop = CancellationToken::new();
        let written = write_frames(writer, rx, stop.clone(), None);
        let received = async {
            let mut reader = BufReader::with_capacity(127, reader);
            assert_eq!(read_frame(&mut reader).await.unwrap().unwrap(), expected);
            assert_eq!(
                read_frame(&mut reader).await.unwrap().unwrap(),
                b"{\"next\":true}\n"
            );
            assert!(read_frame(&mut reader).await.unwrap().is_none());
        };
        let (result, ()) = tokio::join!(written, received);
        result.unwrap();
        ack_rx.await.unwrap();
        assert!(!stop.is_cancelled());
    }

    #[tokio::test]
    async fn read_frame_refuses_an_oversized_frame() {
        let mut source = vec![b'x'; MAX_FRAME_BYTES + 1];
        source.push(b'\n');
        let mut reader = BufReader::with_capacity(64 * 1024, source.as_slice());
        let error = read_frame(&mut reader).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}

/// Cancel one background task and take its application back within three seconds.
async fn settle_task<T>(
    mut task: JoinHandle<(Application, T)>,
    cancel: &CancellationToken,
    state: &mut LoopState,
) {
    cancel.cancel();
    match tokio::time::timeout(Duration::from_secs(3), &mut task).await {
        Ok(Ok((app, _))) => state.set_application(app),
        _ => {
            task.abort();
            let _ = task.await;
        }
    }
}

/// Forward decoded input frames until the stream ends or fails.
async fn read_frames<R: AsyncRead + Unpin>(
    input: R,
    input_tx: mpsc::Sender<io::Result<Option<Vec<u8>>>>,
) {
    let mut input = BufReader::new(input);
    loop {
        let frame = read_frame(&mut input).await;
        let done = matches!(&frame, Ok(None) | Err(_));
        if input_tx.send(frame).await.is_err() || done {
            break;
        }
    }
}

/// Start storage cleanup beside the request loop. It only touches journals no
/// process holds open, and a slow state directory must not delay the greeting.
fn spawn_storage_cleanup(app: &Application, state_dir: PathBuf) {
    let policy = spore_harness::storage::Policy::from_config(&app.config);
    let current = app.session_id().to_owned();
    let workspace = app.config.workspace.clone();
    tokio::task::spawn_blocking(move || {
        let mut report = spore_harness::storage::clean(&state_dir, &policy, Some(&current));
        spore_harness::storage::clean_project_tmp(&workspace, &mut report);
        print_storage_report(&report);
    });
}

fn print_storage_report(report: &spore_harness::storage::Report) {
    if report.changed() {
        eprintln!("spore: {}", spore_harness::storage::summary(report));
    }
    if let Some(notice) = spore_harness::storage::live_scratch_notice(report) {
        eprintln!("spore: {notice}");
    }
}

/// Repeat the storage cleanup while the server runs. The task ends with `stop`.
/// The sender carries the session id that this process owns, so a `/resume`
/// moves the protection to the new session at the next tick.
fn spawn_periodic_storage_cleanup(
    app: &Application,
    state_dir: PathBuf,
    stop: CancellationToken,
) -> tokio::sync::watch::Sender<String> {
    let policy = spore_harness::storage::Policy::from_config(&app.config);
    let (sender, receiver) = tokio::sync::watch::channel(app.session_id().to_owned());
    tokio::spawn(spore_harness::storage::run_periodic_cleanup(
        state_dir,
        app.config.workspace.clone(),
        policy,
        receiver,
        spore_harness::storage::CLEANUP_INTERVAL,
        stop,
        print_storage_report,
    ));
    sender
}

/// Build the first state snapshot with the startup timings and accounts.
fn initial_snapshot(app: &Application) -> Value {
    let started = std::time::Instant::now();
    let mut snapshot = app.snapshot();
    let mut steps = app.startup_steps.clone();
    steps.push((
        "Initial server snapshot",
        started.elapsed().as_millis() as u64,
    ));
    snapshot["startup_steps"] = json!(steps);
    if let Ok(accounts) = app.list_accounts(None) {
        snapshot["accounts"] = json!(accounts);
    }
    snapshot
}

/// Send one notification with the next sequence number.
async fn notify(
    out_tx: &mpsc::Sender<Frame>,
    sequence: &mut u64,
    kind: EventKind,
) -> io::Result<()> {
    *sequence += 1;
    send(
        out_tx,
        notification(&Event {
            sequence: *sequence,
            turn_id: None,
            kind,
        }),
    )
    .await
}

/// Apply the toggles that were sent during a turn once the application is idle.
async fn apply_pending_toggles(
    state: &mut LoopState,
    toggles: &mut Vec<Toggle>,
    snapshot: &mut Value,
    out_tx: &mpsc::Sender<Frame>,
    sequence: &mut u64,
) -> io::Result<()> {
    let Some(app) = state.application_mut() else {
        return Ok(());
    };
    let failures = apply_toggles(app, toggles).await;
    *snapshot = app.snapshot();
    let kind = EventKind::State {
        snapshot: snapshot.clone().into(),
    };
    notify(out_tx, sequence, kind).await?;
    for reason in failures {
        let message = format!("A setting saved during the turn could not apply: {reason}");
        notify(out_tx, sequence, EventKind::Notice { message }).await?;
    }
    Ok(())
}

/// Apply writes that waited while manual compaction or its overlapping
/// interaction owned the application. Each command runs once in request order.
#[allow(clippy::too_many_arguments)]
async fn flush_compaction_writes(
    state: &mut LoopState,
    writes: &mut std::collections::VecDeque<PendingCompactionWrite>,
    snapshot: &mut Value,
    history_cache: &mut HistoryCache,
    settings_store: &spore_harness::settings_store::Store,
    api_proxy: &mut api_proxy::control::Control,
    settings_snapshot: &mut spore_protocol::settings::Snapshot,
    tasks: Option<&spore_harness::tasks::Tasks>,
    state_dir: &std::path::Path,
    out_tx: &mpsc::Sender<Frame>,
    sequence: &mut u64,
) -> io::Result<()> {
    let Some(mut app) = state.take_application() else {
        return Ok(());
    };
    let mut notices = Vec::new();
    let mut changed = false;
    while let Some(write) = writes.pop_front() {
        let outcome: Result<(), String> = match write {
            PendingCompactionWrite::Settings(update) => {
                if let Err(reason) =
                    apply_saved_settings(&mut app, &update.changes, api_proxy, settings_store)
                {
                    Err(reason)
                } else {
                    match settings_store.snapshot(&app.config) {
                        Ok(mut next) => {
                            api_proxy.annotate(&mut next);
                            *settings_snapshot = next;
                            Ok(())
                        }
                        Err(error) => Err(error.to_string()),
                    }
                }
            }
            PendingCompactionWrite::Favorite(update) => app
                .set_favorite(update)
                .map(|_| ())
                .map_err(|e| e.to_string()),
            PendingCompactionWrite::ApprovalPolicy(mode) => {
                app.set_approval_policy(mode).map_err(|e| e.to_string())
            }
            PendingCompactionWrite::GoalSet(objective) => session_goals(state_dir, snapshot)
                .and_then(|goals| {
                    goals
                        .replace(&objective, spore_harness::goals::Budget::default(), None)
                        .map(|_| ())
                })
                .map_err(|e| e.to_string()),
            PendingCompactionWrite::GoalClear => session_goals(state_dir, snapshot)
                .and_then(|goals| goals.clear())
                .map_err(|e| e.to_string()),
            PendingCompactionWrite::GoalPause => session_goals(state_dir, snapshot)
                .and_then(|goals| match goals.load() {
                    Ok(Some(goal)) if goal.status == spore_harness::goals::Status::Active => {
                        goals.pause().map(|_| ())
                    }
                    Ok(Some(_)) => Ok(()),
                    Ok(None) => Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "no goal is recorded",
                    )),
                    Err(error) => Err(error),
                })
                .map_err(|e| e.to_string()),
            PendingCompactionWrite::GoalResume => session_goals(state_dir, snapshot)
                .and_then(|goals| match goals.load() {
                    Ok(Some(goal)) if goal.status == spore_harness::goals::Status::Active => Ok(()),
                    Ok(_) => goals.resume().map(|_| ()),
                    Err(error) => Err(error),
                })
                .map_err(|e| e.to_string()),
            PendingCompactionWrite::GoalSave(name) => session_goals(state_dir, snapshot)
                .and_then(|goals| {
                    let current = goals.load()?.ok_or_else(|| {
                        io::Error::new(io::ErrorKind::NotFound, "no goal is recorded")
                    })?;
                    let templates =
                        spore_harness::goals::GoalTemplates::new(state_dir.to_path_buf());
                    let title = name.replace(['-', '_'], " ");
                    templates
                        .save(&name, &title, &current.objective, current.budget)
                        .map(|_| ())
                })
                .map_err(|e| e.to_string()),
            PendingCompactionWrite::GoalSelect(name) => {
                let templates = spore_harness::goals::GoalTemplates::new(state_dir.to_path_buf());
                templates
                    .get(&name)
                    .and_then(|template| {
                        let template = template.ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::NotFound,
                                "no goal template with this name exists",
                            )
                        })?;
                        session_goals(state_dir, snapshot)?
                            .replace(&template.objective, template.budget, None)
                            .map(|_| ())
                    })
                    .map_err(|e| e.to_string())
            }
            PendingCompactionWrite::GoalUpdate(name, objective) => {
                spore_harness::goals::GoalTemplates::new(state_dir.to_path_buf())
                    .update(&name, &objective)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }
            PendingCompactionWrite::GoalDelete(name) => {
                spore_harness::goals::GoalTemplates::new(state_dir.to_path_buf())
                    .delete(&name)
                    .map_err(|e| e.to_string())
            }
            PendingCompactionWrite::Mode(mode) => app.set_mode_checked(mode),
            PendingCompactionWrite::Adhd(enabled) => {
                app.set_adhd(enabled);
                Ok(())
            }
            PendingCompactionWrite::Delegation(enabled) => app
                .set_delegation(enabled)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string()),
            PendingCompactionWrite::Fallback(route) => {
                app.set_fallback(route).map_err(|e| e.to_string())
            }
            PendingCompactionWrite::Yolo(on) => app.set_yolo(on).await,
            PendingCompactionWrite::Tasks(update) => tasks
                .ok_or_else(|| "task tracking is not enabled".to_owned())
                .and_then(|tasks| tasks.update(update).map(|_| ()).map_err(|e| e.to_string())),
            PendingCompactionWrite::Selection(command) => {
                apply_selection(&mut app, settings_store, &command).map_err(|e| e.to_string())
            }
            PendingCompactionWrite::Thinking(effort) => {
                app.set_thinking(effort).map_err(|e| e.to_string())
            }
        };
        match outcome {
            Ok(()) => changed = true,
            Err(reason) => notices.push(format!("A queued command could not apply: {reason}")),
        }
    }
    *snapshot = app.snapshot();
    history_cache.replace_from(&app);
    state.set_application(app);
    if changed {
        *sequence += 1;
        send(
            out_tx,
            notification(&Event {
                sequence: *sequence,
                turn_id: None,
                kind: EventKind::State {
                    snapshot: snapshot.clone().into(),
                },
            }),
        )
        .await?;
    }
    for message in notices {
        notify(out_tx, sequence, EventKind::Notice { message }).await?;
    }
    Ok(())
}

/// Journal a saved pin change before a restart can restore the old session route.
async fn apply_pending_pin(
    state: &mut LoopState,
    pending_settings: &mut Option<spore_protocol::settings::Update>,
    context: (
        &mut api_proxy::control::Control,
        &spore_harness::settings_store::Store,
    ),
    snapshot: &mut Value,
    out_tx: &mpsc::Sender<Frame>,
    sequence: &mut u64,
) -> io::Result<()> {
    let Ok(app) = state.idle_mut() else {
        return Ok(());
    };
    let update = pending_settings.as_mut().expect("pending settings");
    let value = update
        .changes
        .remove("pinned_model")
        .expect("pending pin change");
    let changes = std::collections::BTreeMap::from([("pinned_model".into(), value)]);
    if update.changes.is_empty() {
        *pending_settings = None;
    }
    match apply_saved_settings(app, &changes, context.0, context.1) {
        Ok(()) => {
            *snapshot = app.snapshot();
            let kind = EventKind::State {
                snapshot: snapshot.clone().into(),
            };
            notify(out_tx, sequence, kind).await
        }
        Err(reason) => {
            let message = format!("The saved pinned-model change could not apply: {reason}");
            notify(out_tx, sequence, EventKind::Notice { message }).await
        }
    }
}

/// Forward one transient stage from a manual compaction job. Completion and
/// final reports belong to the server, which publishes them once.
async fn forward_compaction_progress(
    out_tx: &mpsc::Sender<Frame>,
    event: AgentEvent,
    sequence: &mut u64,
) -> io::Result<()> {
    if let AgentEvent::ContextCompaction {
        active: true,
        stage,
    } = event
    {
        if stage.as_deref() == Some("preparing") {
            return Ok(());
        }
        notify(
            out_tx,
            sequence,
            EventKind::ContextCompaction {
                active: true,
                stage,
            },
        )
        .await?;
    }
    Ok(())
}

async fn next_compaction_event(
    events: &mut Option<mpsc::Receiver<AgentEvent>>,
) -> Option<AgentEvent> {
    match events {
        Some(events) => events.recv().await,
        None => std::future::pending().await,
    }
}

/// Publish the result of a background compaction and answer its request.
async fn publish_compaction_result(
    id: &str,
    outcome: Result<CompactionOutcome, AppError>,
    snapshot: &Value,
    elapsed_ms: u64,
    usage: &[spore_models::Usage],
    out_tx: &mpsc::Sender<Frame>,
    sequence: &mut u64,
) -> io::Result<()> {
    notify(
        out_tx,
        sequence,
        EventKind::ContextCompaction {
            active: false,
            stage: Some("complete".into()),
        },
    )
    .await?;
    if !usage.is_empty() {
        let input_tokens = usage.iter().map(|entry| entry.input_tokens).sum();
        let output_tokens = usage.iter().map(|entry| entry.output_tokens).sum();
        let cache_read_tokens = usage.iter().map(|entry| entry.cache_read_tokens).sum();
        notify(
            out_tx,
            sequence,
            EventKind::CompactionReport {
                elapsed_ms,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                reused: false,
                fallback: false,
                discarded: false,
            },
        )
        .await?;
    }
    match outcome {
        Ok(CompactionOutcome::Compacted {
            through,
            active_from,
            ..
        }) => {
            notify(out_tx, sequence, EventKind::ContextArchived { through }).await?;
            let message = format!("Context compacted through page {through}.");
            notify(out_tx, sequence, EventKind::Notice { message }).await?;
            let kind = EventKind::State {
                snapshot: snapshot.clone().into(),
            };
            notify(out_tx, sequence, kind).await?;
            send(
                out_tx,
                result(
                    id,
                    json!({"compacted":true,"through":through,"active_from":active_from}),
                ),
            )
            .await
        }
        Ok(CompactionOutcome::Projected { .. }) => {
            notify(
                out_tx,
                sequence,
                EventKind::Notice {
                    message: "Context compacted.".into(),
                },
            )
            .await?;
            if let Some(tokens) = snapshot["context_used"].as_u64() {
                notify(
                    out_tx,
                    sequence,
                    EventKind::ContextSize {
                        tokens,
                        estimated: true,
                    },
                )
                .await?;
            }
            let kind = EventKind::State {
                snapshot: snapshot.clone().into(),
            };
            notify(out_tx, sequence, kind).await?;
            send(
                out_tx,
                result(id, json!({"compacted":true,"projected":true})),
            )
            .await
        }
        Ok(CompactionOutcome::Nothing) => {
            notify(
                out_tx,
                sequence,
                EventKind::Notice {
                    message: "No older interaction to compact.".into(),
                },
            )
            .await?;
            send(
                out_tx,
                result(
                    id,
                    json!({"compacted":false,"reason":"no older interaction"}),
                ),
            )
            .await
        }
        Err(error) => {
            send(
                out_tx,
                spore_protocol::error(Some(id), -32000, &error.to_string()),
            )
            .await
        }
    }?;
    // A summary request builds copies of the whole context. Return those pages
    // once the reply is published, so the resident set follows the live set.
    spore_harness::memory::release_free_memory();
    Ok(())
}

/// Finish a completed compaction when the main application is idle.
async fn finish_compaction_if_ready(
    state: &mut LoopState,
    snapshot: &mut Value,
    history_cache: &mut HistoryCache,
    out_tx: &mpsc::Sender<Frame>,
    sequence: &mut u64,
) -> io::Result<()> {
    let ready = matches!(
        state.compacting,
        Some(Compacting {
            task: CompactionTask::Completed(_),
            ..
        })
    ) && state.running().is_none()
        && state.authenticating.is_none()
        && state.login_id.is_none()
        && state.application().is_some();
    if !ready {
        return Ok(());
    }
    let Some(current) = state.compacting.take() else {
        return Ok(());
    };
    let Compacting {
        task: CompactionTask::Completed(result),
        id,
        started,
        ..
    } = current
    else {
        unreachable!("compaction completion was checked");
    };
    let mut usage = Vec::new();
    let outcome = match result {
        Ok(report) => {
            usage = report.usage().to_vec();
            let mut app = state
                .take_idle()
                .expect("idle application for completed compaction");
            let outcome = app.commit_compaction(report);
            *snapshot = app.snapshot();
            history_cache.replace_from(&app);
            state.set_application(app);
            outcome
        }
        Err(error) => Err(error),
    };
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    publish_compaction_result(&id, outcome, snapshot, elapsed_ms, &usage, out_tx, sequence).await
}

/// Start a prompt turn on the application and record it as the running turn.
fn start_prompt_turn(
    state: &mut LoopState,
    app: Application,
    prompt: String,
    events_tx: &mpsc::Sender<AgentEvent>,
) {
    start_prompt_turn_as(state, app, prompt, None, events_tx);
}

/// Start a turn, optionally under an existing turn identity. A job continuation
/// reuses the turn that started the job so the client stays on one active turn.
fn start_prompt_turn_as(
    state: &mut LoopState,
    app: Application,
    prompt: String,
    turn: Option<String>,
    events_tx: &mpsc::Sender<AgentEvent>,
) {
    let turn = turn.unwrap_or_else(|| app.next_turn_id());
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let tx = events_tx.clone();
    let events = tx.clone();
    let body = prompt.clone();
    let prompt_turn = turn.clone();
    let task = tokio::spawn(guarded(app, Some(events), move |app| {
        Box::pin(async move {
            let active = if prompt_turn.is_empty() {
                app.next_turn_id()
            } else {
                prompt_turn
            };
            app.prompt_as(&active, &body, tx, task_cancel).await
        })
    }));
    state.set_running(Running {
        task,
        cancel,
        turn,
        started: Instant::now(),
        withdrawable: false,
        withdraw_prompt: false,
    });
}

/// Continue the turn after quota moved the route to another account.
async fn continue_after_switch(
    state: &mut LoopState,
    app: Application,
    text: &str,
    events_tx: &mpsc::Sender<AgentEvent>,
    output: (&mpsc::Sender<Frame>, &mut u64),
) -> io::Result<()> {
    // The retried turn counts nothing towards the goal, but a terminal marker in
    // it still settles the goal, and a settled goal leaves nothing to retry.
    if let Some(message) = goal_reported_notice(&app, text) {
        notify(output.0, output.1, EventKind::Notice { message }).await?;
        state.set_application(app);
        return Ok(());
    }
    let message = "Quota exhausted; switched accounts and continuing automatically. Set auto_continue_on_quota to false to stop this.".to_string();
    notify(output.0, output.1, EventKind::Notice { message }).await?;
    start_prompt_turn(state, app, AUTO_CONTINUE_PROMPT.to_string(), events_tx);
    Ok(())
}

/// Count a finished turn towards the goal and start the next turn when due.
async fn follow_goal_after_turn(
    state: &mut LoopState,
    app: Application,
    finished: (&str, &str),
    views: (&Value, &Value),
    events_tx: &mpsc::Sender<AgentEvent>,
    output: (&mpsc::Sender<Frame>, &mut u64),
) -> io::Result<()> {
    let (notice, next_prompt) = goal_follow(&app, finished.0, finished.1, views.0, views.1);
    if let Some(message) = notice {
        notify(output.0, output.1, EventKind::Notice { message }).await?;
    }
    match next_prompt {
        Some(prompt) => start_prompt_turn(state, app, prompt, events_tx),
        None => state.set_application(app),
    }
    Ok(())
}

/// Update the cached snapshot and history from one agent event before it is forwarded.
fn track_agent_event(
    event: &mut AgentEvent,
    state: &LoopState,
    snapshot: &mut Value,
    history_cache: &mut HistoryCache,
) {
    match event {
        AgentEvent::PromptSaved {
            prompt_id,
            total,
            archived,
        } => {
            let (prompt_id, archived) = (*prompt_id, *archived);
            snapshot["page_count"] = json!(*total);
            snapshot["page"] = json!(Page {
                prompt_id,
                index: total.saturating_sub(1),
                archived,
                favorite: false,
                detached: false
            });
            // Mirror only a confirmed durable prompt in the read-only active cache.
            if state.running.is_some() && prompt_id == history_cache.len() as u64 + 1 {
                history_cache.add_prompt(prompt_id, archived);
            }
            // Detached pages shift indices and totals beyond what the engine
            // counted from user messages alone.
            let pages = history_cache.pages();
            if let Some(page) = pages.iter().find(|page| page.prompt_id == prompt_id) {
                snapshot["page_count"] = json!(pages.len());
                snapshot["page"] = json!(page);
                *total = pages.len();
            }
        }
        AgentEvent::BtwSaved {
            prompt_id,
            index,
            total,
        } => {
            snapshot["page_count"] = json!(total);
            snapshot["page"] = json!(Page {
                prompt_id: *prompt_id,
                index: *index,
                archived: Some(false),
                favorite: false,
                detached: true
            });
        }
        AgentEvent::ContextCommitted {
            through,
            active_from,
            ..
        } => {
            // During a running turn this display cache may contain only the
            // confirmed prompt, not the newly completed tool records. Do not
            // install a checkpoint pointing past its cached journal. The owner
            // refreshes the full cache from the session when the turn returns.
            if *active_from <= history_cache.len() as u64 {
                history_cache.add_checkpoint(*through);
            }
            snapshot["archived_through"] = json!(through);
        }
        AgentEvent::ContextSize { tokens } => {
            snapshot["context_used"] = json!(tokens);
            snapshot["context_estimated"] = json!(true);
        }
        _ => {}
    }
}

/// Finish the running turn when its terminal event arrives. The state is
/// restored before clients can react to completion.
async fn finish_running_turn(
    state: &mut LoopState,
    event: AgentEvent,
    cache: (&mut Value, &mut HistoryCache),
    events_tx: &mpsc::Sender<AgentEvent>,
    output: (&mpsc::Sender<Frame>, &mut u64),
) -> io::Result<()> {
    let Some(current) = state.take_running() else {
        return Ok(());
    };
    let previous = cache.0.clone();
    let (text, status) = match &event {
        AgentEvent::Finished { text, status, .. } => (text.clone(), status.clone()),
        _ => (String::new(), String::new()),
    };
    let withdraw = current.withdraw_prompt;
    let cancel = current.cancel.clone();
    let (mut app, result) = current.task.await.map_err(io::Error::other)?;
    let withdrawn = withdraw_cancelled_prompt(withdraw, &cancel, &mut app, &result);
    *cache.0 = app.snapshot();
    cache.1.replace_from(&app);
    let (notice, next_prompt) = goal_follow(&app, &text, &status, &previous, cache.0);
    state.set_application(app);
    // A turn builds request bodies and history copies that are gone now.
    spore_harness::memory::release_free_memory();
    forward(output.0, event, &current.turn, output.1).await?;
    if let Some(prompt_id) = withdrawn {
        notify(output.0, output.1, EventKind::PromptWithdrawn { prompt_id }).await?;
    }
    // This path takes the task before the completion arm runs, so the
    // route-change notice must happen here or the footer keeps the old model.
    if withdrawn.is_some() || route_changed(&previous, cache.0) {
        let kind = EventKind::State {
            snapshot: cache.0.clone().into(),
        };
        notify(output.0, output.1, kind).await?;
    }
    if let Some(message) = notice {
        notify(output.0, output.1, EventKind::Notice { message }).await?;
    }
    finish_compaction_if_ready(state, cache.0, cache.1, output.0, output.1).await?;
    if let Some(prompt) = next_prompt
        && let Some(app) = state.take_application()
    {
        start_prompt_turn(state, app, prompt, events_tx);
    }
    Ok(())
}

/// Cancel a compaction task during shutdown and keep any billed usage.
async fn settle_compaction(current: Compacting, state: &mut LoopState) {
    current.cancel.cancel();
    let result = match current.task {
        CompactionTask::Running(mut task) => {
            match tokio::time::timeout(Duration::from_secs(3), &mut task).await {
                Ok(Ok((_job, result))) => result,
                _ => {
                    task.abort();
                    let _ = task.await;
                    return;
                }
            }
        }
        CompactionTask::Completed(result) => result,
    };
    if let Ok(report) = result
        && let Ok(mut app) = state.take_idle()
    {
        let _ = app.commit_compaction(report);
        state.set_application(app);
    }
}

/// Settle every background task and shut the application down. Each failure is
/// kept so the caller can report the first one after all cleanup ran.
async fn settle_all_tasks(
    state: &mut LoopState,
    events_rx: &mut mpsc::Receiver<AgentEvent>,
    output: (&mpsc::Sender<Frame>, &mut u64),
) -> io::Result<()> {
    if let Some(current) = state.take_running() {
        settle_task(current.task, &current.cancel, state).await;
        while let Ok(event) = events_rx.try_recv() {
            let _ = forward(output.0, event, &current.turn, output.1).await;
        }
    }
    if let Some(current) = state.compacting.take() {
        settle_compaction(current, state).await;
    }
    if let Some(current) = state.authenticating.take() {
        settle_task(current.task, &current.cancel, state).await;
    }
    match state.take_application() {
        Some(mut app) => app.shutdown().await.map_err(io::Error::other),
        None => Ok(()),
    }
}

/// Stop the writer task within four seconds.
async fn stop_writer(mut writer: JoinHandle<io::Result<()>>) -> io::Result<io::Result<()>> {
    match tokio::time::timeout(Duration::from_secs(4), &mut writer).await {
        Ok(result) => result.map_err(io::Error::other),
        Err(_) => {
            writer.abort();
            Err(io::Error::other("protocol writer did not stop"))
        }
    }
}

/// Serve one client until it stops or the session ends. The returned session
/// name asks the caller to replace its process image so settings that are only
/// read at launch take effect; the client stays connected across the restart.
pub async fn serve<R, W>(
    application: Application,
    input: R,
    output: W,
    stop: CancellationToken,
) -> io::Result<Option<String>>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    Ok(serve_inner(application, input, output, stop, false)
        .await?
        .map(|restart| restart.session))
}

/// Trusted restart state, including saved SSH access that supersedes launch flags.
#[derive(Debug)]
pub struct RestartRequest {
    pub session: String,
    pub ssh_agent: Option<bool>,
    pub agent_backend: Option<String>,
}

/// Executable-host entry point. Provision missing enabled extensions in the
/// background. Embedded clients retain an explicit opt-in for host mutation.
pub async fn serve_with_extensions<R, W>(
    application: Application,
    input: R,
    output: W,
    stop: CancellationToken,
) -> io::Result<Option<RestartRequest>>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    serve_inner(application, input, output, stop, true).await
}

async fn serve_inner<R, W>(
    application: Application,
    input: R,
    output: W,
    stop: CancellationToken,
    provision_extensions: bool,
) -> io::Result<Option<RestartRequest>>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let environment = application.environment.clone();
    let (out_tx, out_rx) = mpsc::channel::<Frame>(EVENT_QUEUE_CAPACITY);
    let writer = tokio::spawn(write_frames(
        output,
        out_rx,
        stop.clone(),
        Some(application.secret_filter()),
    ));
    let (input_tx, mut input_rx) = mpsc::channel(8);
    let reader = tokio::spawn(read_frames(input, input_tx));
    let exec_agent = application.exec_agent();
    let exec_cancel = stop.child_token();
    let mut exec_tasks = tokio::task::JoinSet::new();
    let mut lookups = tokio::task::JoinSet::new();
    // Requests that share the running usage lookup.
    let mut usage_waiting: Vec<String> = Vec::new();
    let mut proxy_stops = 0_usize;
    let (exec_tx, mut exec_rx) = mpsc::channel(64);
    let (events_tx, mut events_rx) = mpsc::channel(64);
    let steering = application.steering();
    let tasks = application.tasks();
    let mut task_changes = tasks.as_ref().map(spore_harness::tasks::Tasks::subscribe);
    let questions = application.questions();
    let approvals = application.approvals();
    let mut question_changes = questions.subscribe();
    let mut model_changes = spore_harness::model_discovery::compatible_changes();
    // A list may have arrived after the first snapshot was built.
    model_changes.mark_changed();
    let job_handle = application.job_handle();
    let mut job_changes = job_handle
        .as_ref()
        .map(spore_harness::jobs::Handle::subscribe);
    // A new server process owns no turn from the previous process. Close old
    // completions so they stay visible in /jobs without starting a turn.
    if let Some(jobs) = &job_handle {
        let session = application.session_id().to_owned();
        if let Err(error) = jobs.retire_stale(&session, "").await {
            eprintln!("Old job completions were not retired: {error}");
        }
    }
    let mut state = LoopState::new(application);
    let state_dir = state
        .application()
        .expect("application")
        .config
        .state_dir
        .clone();
    let mut snapshot = initial_snapshot(state.application().expect("application"));
    let settings_store = spore_harness::settings_store::Store::new(
        state
            .application()
            .expect("application")
            .config
            .state_dir
            .join("settings.json"),
    );
    let mut extensions = extensions::Control::default();
    if provision_extensions {
        extensions.startup(&state.application().expect("application").config);
    }
    let mut api_proxy =
        api_proxy::control::Control::new(&state.application().expect("application").config);
    let mut settings_snapshot = settings_store
        .snapshot(&state.application().expect("application").config)
        .map_err(io::Error::other)?;
    let mut history_cache = HistoryCache::from_app(state.application().expect("application"));
    let mut history_reader = history::Reader::default();
    spawn_storage_cleanup(state.application().expect("application"), state_dir.clone());
    let cleanup_stop = stop.child_token();
    let cleanup_session = spawn_periodic_storage_cleanup(
        state.application().expect("application"),
        state_dir.clone(),
        cleanup_stop.clone(),
    );
    let mut initialized = false;
    let mut ids = RequestIds::new(100_000);
    let mut sequence = 0;
    let mut restart: Option<RestartRequest> = None;
    let mut ssh_agent_restart: Option<bool> = None;
    let mut agent_backend_restart: Option<String> = None;
    // Bounded and connection-local. Accepted selections take effect before the
    // next primary interaction, never between tool/model calls of a running turn.
    let mut pending_selections = std::collections::VecDeque::<Command>::new();
    // A settings save is durable at once and reaches the agent before the next
    // interaction. A running turn keeps the configuration it started with.
    let mut pending_settings: Option<spore_protocol::settings::Update> = None;
    let mut compaction_writes = std::collections::VecDeque::<PendingCompactionWrite>::new();
    let mut pending_restart: Option<Vec<String>> = None;
    // Runtime toggles sent during a turn. Each one is saved at once and reaches
    // the application when the turn ends.
    let mut pending_toggles: Vec<Toggle> = Vec::new();
    // A side question never waits for the main turn: it runs on the detached
    // side application, whose events arrive on their own channel.
    let (side_tx, mut side_rx) = mpsc::channel(64);
    // A replacement process greets the client that waited for it, so the client
    // never sends an initialize frame that the old image could still swallow.
    if std::env::var_os(RESTARTED_MARKER).is_some() {
        sequence += 1;
        send(
            &out_tx,
            notification(&Event {
                sequence,
                turn_id: None,
                kind: EventKind::Restarted,
            }),
        )
        .await?;
    }
    let mut agent_poll = tokio::time::interval(std::time::Duration::from_secs(1));
    agent_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut agent_stamp: Option<(String, spore_harness::delegation::ListStamp)> = None;
    let outcome: io::Result<()> = async {
        let loop_timer = spore_policy::counters::LoopTimer::default();
        loop{
            let agents_polling = initialized && snapshot["delegation"]["enabled"].as_bool() == Some(true);
            if !agents_polling {
                agent_stamp = None;
            }
            // A `/resume` or a new session changes the id. The cleanup timer must
            // protect the session that this process owns now.
            if let Some(session)=snapshot["session"].as_str().filter(|session|!session.is_empty()) {
                cleanup_session.send_if_modified(|current|{if current==session{false}else{*current=session.to_owned();true}});
            }
            finish_compaction_if_ready(&mut state,&mut snapshot,&mut history_cache,&out_tx,&mut sequence).await?;
            if !compaction_writes.is_empty()
                && state.compacting.is_none()
                && state.running().is_none()
                && state.authenticating.is_none()
                && state.login_id.is_none()
                && state.application().is_some()
            {
                flush_compaction_writes(
                    &mut state,
                    &mut compaction_writes,
                    &mut snapshot,
                    &mut history_cache,
                    &settings_store,
                    &mut api_proxy,
                    &mut settings_snapshot,
                    tasks.as_ref(),
                    &state_dir,
                    &out_tx,
                    &mut sequence,
                ).await?;
            }
            if !pending_toggles.is_empty() {
                apply_pending_toggles(&mut state,&mut pending_toggles,&mut snapshot,&out_tx,&mut sequence).await?;
            }
            if pending_settings.as_ref().is_some_and(|update| update.changes.contains_key("pinned_model")) {
                apply_pending_pin(&mut state,&mut pending_settings,(&mut api_proxy,&settings_store),&mut snapshot,&out_tx,&mut sequence).await?;
            }
            // A saved settings change that needs a fresh process waits until no
            // turn owns the application. The client keeps its streams across
            // the replacement, so this never interrupts a running interaction.
            let restart_idle = if pending_restart.is_some()
                && state.running().is_none()
                && state.side_running().is_none()
                && state.login_id.is_none()
                && state.compacting.is_none()
                && state.authenticating.is_none()
            {
                if let Some(app) = state.application() {
                    if let Some(jobs) = app.job_handle() {
                        if let Some(session) = snapshot["session"].as_str() {
                            jobs.list(session).await.is_ok_and(|jobs| jobs.iter().all(|job| job.status != spore_protocol::JobStatus::Running))
                        } else { false }
                    } else { true }
                } else { false }
            } else { false };
            if pending_restart.is_some()
                && restart_idle
                && let Some(session)=snapshot["session"].as_str().filter(|session|!session.is_empty())
            {
                let keys=pending_restart.take().unwrap_or_default();
                pending_settings=None;
                sequence+=1;
                send_flushed(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::Restarting{keys}})).await?;
                restart=Some(RestartRequest { session: session.to_owned(), ssh_agent: ssh_agent_restart, agent_backend: agent_backend_restart });
                break;
            }
            // A durable goal that is still active must never leave the server
            // idle. The Finished branch starts the next turn in the normal
            // path; this flag arms a fallback that covers every other way the
            // loop can become idle between turns.
            let goal_due = state.running().is_none()
                && state.login_id.is_none()
                && state.compacting.is_none()
                && state.authenticating.is_none()
                && state.application().and_then(idle_goal_prompt).is_some();
            loop_timer.finish();
            tokio::select!{
                // A finished turn must win over its last event. A random branch
                // can drop the completed JoinHandle and leave the server stuck.
                biased;
                // Never ready. `biased` polls it first on every wake, so it
                // marks when the loop stopped waiting.
                () = std::future::poll_fn(|_| {
                    loop_timer.poll();
                    std::task::Poll::Pending
                }) => {}
                Some(done)=extensions.next(), if initialized && extensions.pending()=>{
                    let config=state.application().map(|app|&app.config).unwrap_or(&state.side_config);
                    let message=match &done.result {
                        Ok(())=>format!("{} installed. Add ~/.local/bin to PATH if needed. Tool permissions are unchanged.",done.name),
                        Err(error)=>format!("{} installation failed: {error}",done.name),
                    };
                    if let Some(id)=done.request {
                        match done.result {
                            Ok(())=>match settings_store.snapshot(config) {
                                Ok(mut settings)=>{
                                    api_proxy.annotate(&mut settings);
                                    settings_snapshot=settings;
                                    let mut reply=serde_json::to_value(&settings_snapshot).expect("settings snapshot");
                                    reply["message"]=json!(message);
                                    send(&out_tx,result(&id,reply)).await?;
                                }
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&id),-32000,&error.to_string())).await?,
                            },
                            Err(_)=>send(&out_tx,spore_protocol::error(Some(&id),-32000,&message)).await?,
                        }
                    } else {
                        notify(&out_tx,&mut sequence,EventKind::Notice{message}).await?;
                    }
                }
                // Jobs can finish while the client sends no requests.
                _restart_tick=async {
                    if pending_restart.is_none() { std::future::pending::<()>().await; }
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                }=>{ continue; }
                // Sub-agents run inside a turn that owns the application, so the cached
                // snapshot never sees them start or finish. Poll the durable records and
                // resend the state only when the agent list actually changed.
                _=agent_poll.tick(), if agents_polling =>{
                    if let Some(session)=snapshot["session"].as_str().filter(|session|!session.is_empty())
                        && let Ok(stamp)=spore_harness::delegation::list_stamp(&state_dir,Some(session))
                        && !agent_stamp.as_ref().is_some_and(|(known_session,known)|known_session==session&&*known==stamp)
                        && let Ok(listed)=spore_harness::delegation::list(&state_dir, Some(session))
                    {
                        agent_stamp=Some((session.to_owned(),stamp));
                        let agents:Vec<Value>=listed.iter().map(|agent|json!({"id":agent.id,"task":agent.task,"status":agent.status,"started":agent.started_at,"output":agent.output,"error":agent.error})).collect();
                        let key=|items:&[Value]|{let mut keys:Vec<String>=items.iter().map(|agent|format!("{}:{}",agent["id"].as_str().unwrap_or_default(),agent["status"].as_str().unwrap_or_default())).collect();keys.sort();keys};
                        let known:Vec<Value>=snapshot["delegation"]["agents"].as_array().cloned().unwrap_or_default();
                        if key(&agents)!=key(&known) {
                            snapshot["delegation"]["agents"]=json!(agents);
                            sequence+=1;
                            send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                        }
                    }
                }
                _goal_tick=async move {
                    if !goal_due { std::future::pending::<()>().await; }
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                }=>{
                    if let Some(prompt)=state.application().and_then(idle_goal_prompt)
                        && let Some(app)=state.take_application()
                    {
                        let turn=app.next_turn_id();let cancel=CancellationToken::new();let task_cancel=cancel.clone();let tx=events_tx.clone();
                        let events=tx.clone();let body=prompt.clone();
                        let task=tokio::spawn(guarded(app,Some(events),move|app|Box::pin(async move{app.prompt(&body,tx,task_cancel).await})));
                        sequence+=1;
                        send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::Notice{message:"Goal continued automatically. /goal pause stops it.".into()}})).await?;
                        state.set_running(Running{task,cancel,turn,started:Instant::now(),withdrawable:false,withdraw_prompt:false});
                    }
                }
                _=async {
                    match task_changes.as_mut() {
                        Some(changes) => { let _ = changes.changed().await; }
                        None => std::future::pending::<()>().await,
                    }
                }=>{
                    if initialized && let Some(changes) = task_changes.as_mut() {
                        let board = changes.borrow_and_update().clone();
                        sequence += 1;
                        send(&out_tx, notification(&Event { sequence, turn_id: None, kind: EventKind::TasksState { board } })).await?;
                    }
                }
                changed=async {
                    match job_changes.as_mut() {
                        Some(changes) => changes.changed().await,
                        None => std::future::pending().await,
                    }
                }, if initialized => {
                    changed.map_err(|_| io::Error::other("job notification channel closed"))?;
                    if let Some(changes) = job_changes.as_mut() {
                        changes.borrow_and_update();
                    }
                    // Keep counters live while a turn owns the application. State
                    // updates must not claim completions or start another turn.
                    job_notifications(job_handle.as_ref(), &mut sequence, &out_tx, false).await?;
                }
                // A background model list request can change the offered levels.
                Ok(())=model_changes.changed(), if initialized && state.application().is_some()=>{
                    let levels=state.application().map(|app|json!(app.reasoning_levels())).unwrap_or_default();
                    if snapshot["reasoning_efforts"]!=levels {
                        snapshot["reasoning_efforts"]=levels;
                        sequence+=1;
                        send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                    }
                }
                changed=question_changes.changed()=>{
                    if changed.is_err() { return Err(io::Error::other("question channel closed")); }
                    if initialized {
                        let (session_id, question) = question_changes.borrow_and_update().clone();
                        sequence += 1;
                        send(&out_tx, notification(&Event { sequence, turn_id: None, kind: EventKind::QuestionState { session_id, question } })).await?;
                    }
                }
                _=stop.cancelled()=>break,
                Some(done)=lookups.join_next()=>{
                    match done.map_err(io::Error::other)? {
                        Lookup::Reply(frame)=>send(&out_tx,frame).await?,
                        Lookup::Settings{id,snapshot}=>match snapshot {
                            Ok(mut current)=>{
                                api_proxy.annotate(&mut current);
                                let reply=serde_json::to_value(&current).expect("settings snapshot");
                                // A later write wins over this read.
                                if current.revision>=settings_snapshot.revision { settings_snapshot=current; }
                                send(&out_tx,result(&id,reply)).await?;
                            }
                            Err(error)=>send(&out_tx,spore_protocol::error(Some(&id),-32000,&error)).await?,
                        },
                        Lookup::JobsStopped{session_id,stopped}=>{
                            if let Err(error)=stopped {
                                sequence+=1;
                                send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::JobStorageError{session_id,message:error.to_string()}})).await?;
                            }
                        }
                        Lookup::Usage(accounts)=>{
                            for id in usage_waiting.drain(..) {
                                send(&out_tx,match &accounts {Ok(accounts)=>result(&id,json!({"accounts":accounts})),Err(error)=>spore_protocol::error(Some(&id),-32000,&error.to_string())}).await?;
                            }
                        }
                        Lookup::ProxyStopped{id,stopped}=>{
                            proxy_stops-=1;
                            let reply=match stopped {
                                Ok(())=>{
                                    api_proxy.release().await;
                                    let config=state.application().map(|app|&app.config).unwrap_or(&state.side_config);
                                    Ok(api_proxy.status(config))
                                }
                                Err(reason)=>Err(reason.to_owned()),
                            };
                            send(&out_tx,match reply {Ok(value)=>result(&id,value),Err(reason)=>spore_protocol::error(Some(&id),-32000,&reason)}).await?;
                        }
                    }
                }
                Some(done)=exec_tasks.join_next()=>{
                    done.map_err(io::Error::other)?;
                }
                Some(kind)=exec_rx.recv()=>{
                    sequence+=1;
                    send(&out_tx,notification(&Event{sequence,turn_id:None,kind})).await?;
                }
                completed=async{match &mut state.running{Some(r)=>(&mut r.task).await,None=>std::future::pending().await}}=>{
                    let current=state.take_running().expect("running task");
                    while let Ok(event)=events_rx.try_recv(){forward(&out_tx,event,&current.turn,&mut sequence).await?;}
                    let (mut app,result)=completed.map_err(io::Error::other)?;
                    let withdrawn=withdraw_cancelled_prompt(current.withdraw_prompt,&current.cancel,&mut app,&result);
                    let quota=result.as_ref().err().is_some_and(AppError::is_quota);
                    let switched=auto_continue_account_changed(
                        quota,
                        app.config.auto_continue_on_quota && !app.config.read_only_host,
                        state.turn_account.as_deref(),
                        app.active_account_id().as_deref(),
                        &state.continued_accounts,
                    );
                    let previous=snapshot.clone();
                    snapshot=app.snapshot();
                    if let Some(prompt_id)=withdrawn {
                        sequence+=1;
                        send(&out_tx,notification(&Event{sequence,turn_id:Some(current.turn.clone()),kind:EventKind::PromptWithdrawn{prompt_id}})).await?;
                    }
                    // A turn can end on a different route after an automatic
                    // switch. Publish the change so the footer names the model
                    // that will serve the next turn. A withdrawn prompt also
                    // changes the durable pages, so the client must refresh them.
                    if withdrawn.is_some() || route_changed(&previous,&snapshot) {
                        sequence+=1;
                        send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                    }
                    let text=match &result{Ok(text)=>text.clone(),Err(_)=>String::new()};
                    state.set_application(app);
                    finish_compaction_if_ready(&mut state,&mut snapshot,&mut history_cache,&out_tx,&mut sequence).await?;
                    let Some(app)=state.take_application() else { continue };
                    if switched {
                        // The failure moved the route to another account, so the
                        // user does not have to retype the interrupted request.
                        // Every move in the chain continues; the account joins the
                        // list first, so a return to it stops the chain.
                        let next_account=app.active_account_id();
                        if let Some(account)=&next_account{state.continued_accounts.push(account.clone());}
                        state.turn_account=next_account;
                        continue_after_switch(&mut state,app,&text,&events_tx,(&out_tx,&mut sequence)).await?;
                    } else {
                        // A goal is not finished because one turn ended: count
                        // the turn, honour a terminal marker, and otherwise
                        // start the next one, bounded by the goal budget.
                        let status=match &result{Ok(_)=>"completed",Err(_) if current.cancel.is_cancelled()=>"cancelled",Err(_)=>"failed"};
                        follow_goal_after_turn(&mut state,app,(&text,status),(&previous,&snapshot),&events_tx,(&out_tx,&mut sequence)).await?;
                    }
                }
                completed=async{match &mut state.side_running{Some(r)=>(&mut r.task).await,None=>std::future::pending().await}}=>{
                    let Some(current)=state.take_side_running() else { continue };
                    while let Ok(event)=side_rx.try_recv(){if !session_scoped(&event){forward(&out_tx,event,&current.turn,&mut sequence).await?;}}
                    let (app,result)=completed.map_err(io::Error::other)?;
                    if result.is_err(){eprintln!("Side question failed; details are in the terminal protocol event.");}
                    state.put_side(app);
                }
                event=next_compaction_event(&mut state.compaction_events)=>{
                    match event {
                        Some(event)=>forward_compaction_progress(&out_tx,event,&mut sequence).await?,
                        None=>state.compaction_events=None,
                    }
                }
                completed=async{match &mut state.compacting{Some(Compacting{task:CompactionTask::Running(task),..})=>task.await,_=>std::future::pending().await}}=>{
                    let (_job,result)=completed.map_err(io::Error::other)?;
                    if let Some(current)=state.compacting.as_mut() {
                        current.task=CompactionTask::Completed(result);
                    }
                    if let Some(mut events)=state.compaction_events.take() {
                        while let Ok(event)=events.try_recv() {
                            forward_compaction_progress(&out_tx,event,&mut sequence).await?;
                        }
                    }
                    finish_compaction_if_ready(&mut state,&mut snapshot,&mut history_cache,&out_tx,&mut sequence).await?;
                }
                completed=async{match &mut state.authenticating{Some(auth)=>(&mut auth.task).await,None=>std::future::pending().await}}=>{
                    let current=state.authenticating.take().expect("login task");
                    let (mut app,mut outcome)=completed.map_err(io::Error::other)?;
                    let cancelled=current.start&&current.cancel.is_cancelled();
                    if cancelled {
                        app.cancel_login().await;
                        outcome=Err(AppError::Config("login cancelled".into()));
                    }
                    let device=(current.start && outcome.as_ref().is_ok_and(|value|value["method"]=="device"))
                        .then(||current.id.clone()).flatten();
                    snapshot=app.snapshot();
                    let accounts=app.list_accounts(None).unwrap_or_default();
                    snapshot["accounts"]=json!(accounts);
                    state.set_application(app);
                    state.login_id=None;
                    let login_ok=outcome.is_ok();
                    if let Some(id)=current.id {
                        let response=match outcome{Ok(value)=>result(&id,value),Err(error)=>spore_protocol::error(Some(&id),-32000,&error.to_string())};
                        send(&out_tx,response).await?;
                    } else if let Some(attempt)=current.attempt {
                        let (status,message)=match &outcome {Ok(value)=>("success",value["message"].as_str().unwrap_or("Signed in.").to_owned()),Err(error)=>("failed",error.to_string())};
                        send(&out_tx,login_notification(&attempt,status,&message)).await?;
                    }
                    // A finished login publishes every provider, so an open
                    // account manager shows the new row without a refresh.
                    if login_ok && !current.start {
                        sequence+=1;
                        send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::AccountsState{accounts}})).await?;
                    }
                    // The challenge is now visible. Poll in the background so
                    // pending and slow-down responses do not block the command loop.
                    if let Some(attempt)=device && let Ok(app)=state.take_idle() {
                        state.login_id=Some(attempt.clone());
                        let cancel=CancellationToken::new();let task_cancel=cancel.clone();
                        let task=tokio::spawn(guarded(app,None,move|app|Box::pin(async move{app.complete_login_device(task_cancel).await})));
                        state.authenticating = Some(Authenticating{task,cancel,id:None,attempt:Some(attempt),start:false});
                    }
                }
                callback=async{match &mut state.application{Some(app)=>app.wait_login_callback().await,None=>std::future::pending().await}}=>{
                    if let Some(attempt)=state.login_id.clone() {
                        match callback {
                            Ok(callback)=>{
                                send(&out_tx,login_notification(&attempt,"completing","Completing browser login…")).await?;
                                let Ok(app)=state.take_idle() else {
                                    send(&out_tx,login_notification(&attempt,"failed","The session is unavailable for the login callback.")).await?;
                                    continue;
                                };
                                let cancel=CancellationToken::new();let task_cancel=cancel.clone();
                                let task=tokio::spawn(guarded(app,None,move|app|Box::pin(async move{app.finish_callback(callback,task_cancel).await})));
                                state.authenticating = Some(Authenticating{task,cancel,id:None,attempt:Some(attempt),start:false});
                            }
                            Err(error)=>send(&out_tx,login_notification(&attempt,"manual",&error.to_string())).await?,
                        }
                    }
                }
                Some(mut event)=events_rx.recv()=>{
                    track_agent_event(&mut event,&state,&mut snapshot,&mut history_cache);
                    if matches!(&event, AgentEvent::Finished { .. }) {
                        finish_running_turn(&mut state,event,(&mut snapshot,&mut history_cache),&events_tx,(&out_tx,&mut sequence)).await?;
                    } else if let Some(current)=&state.running {
                        forward(&out_tx,event,&current.turn,&mut sequence).await?;
                    }
                }
                Some(event)=side_rx.recv()=>{
                    // The side application has its own session: its page and history
                    // events describe a transcript this client is not reading, so
                    // only the answer itself is forwarded.
                    if !session_scoped(&event) && let Some(current)=state.side_running() {
                        forward(&out_tx,event,&current.turn,&mut sequence).await?;
                    }
                }
                incoming=input_rx.recv()=>{
                    let frame=match incoming{Some(Ok(Some(frame)))=>frame,Some(Err(error))=>{send(&out_tx,spore_protocol::error(None,-32700,&error.to_string())).await?;break},_=>break};
                    let request=match decode_request(&frame){Ok(request)=>request,Err(error)=>{send(&out_tx,spore_protocol::error(None,-32600,&error.to_string())).await?;continue}};
                    if let Err(error)=ids.reserve(&request.id){send(&out_tx,spore_protocol::error(Some(&request.id),-32600,&error.to_string())).await?;continue;}
                    if !initialized&&!matches!(request.command,Command::Initialize{..}){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"initialize first")).await?;continue;}
                    if state.login_id.is_some() && matches!(request.command,Command::Prompt{..}|Command::Btw{..}|Command::Request{..}|Command::Exec{..}|Command::GoalResume) {
                        send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"Finish or cancel login before starting a turn.")).await?;continue;
                    }
                    if state.authenticating.is_some() && !matches!(request.command,Command::Cancel|Command::LoginCancel|Command::State|Command::Shutdown|Command::GoalStatus|Command::GoalSet{..}|Command::GoalClear|Command::SetApprovalPolicy{..}|Command::ApprovalProfile) {
                        send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"login is in progress; cancel or wait")).await?;continue;
                    }
                    if state.compacting.is_some() {
                        if compaction_session_change(&request.command) {
                            send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"compaction is in progress; finish or cancel it before changing sessions")).await?;
                            continue;
                        }
                        let mut queued: Option<PendingCompactionWrite> = None;
                        let mut invalid: Option<String> = None;
                        match &request.command {
                            Command::SetFavorite(update) => {
                                if snapshot["session"] != update.session {
                                    invalid = Some("stale favorite session identity".into());
                                } else {
                                    queued = Some(PendingCompactionWrite::Favorite(update.clone()));
                                }
                            }
                            Command::SetApprovalPolicy { mode: Some(raw) } => {
                                match spore_policy::approval_policy::Mode::parse(raw) {
                                    Some(mode) => queued = Some(PendingCompactionWrite::ApprovalPolicy(mode)),
                                    None => invalid = Some("invalid approval policy mode".into()),
                                }
                            }
                            Command::GoalSet { objective } => {
                                if host_is_read_only(state.application(), &snapshot) {
                                    invalid = Some("read-only host inspection does not allow goal writes".into());
                                } else {
                                    queued = Some(PendingCompactionWrite::GoalSet(objective.clone()));
                                }
                            }
                            Command::GoalClear => {
                                if host_is_read_only(state.application(), &snapshot) {
                                    invalid = Some("read-only host inspection does not allow goal writes".into());
                                } else {
                                    queued = Some(PendingCompactionWrite::GoalClear);
                                }
                            }
                            Command::GoalPause => {
                                if host_is_read_only(state.application(), &snapshot) {
                                    invalid = Some("read-only host inspection does not allow goal writes".into());
                                } else {
                                    queued = Some(PendingCompactionWrite::GoalPause);
                                }
                            }
                            Command::GoalResume => {
                                if host_is_read_only(state.application(), &snapshot) {
                                    invalid = Some("read-only host inspection does not allow goal writes".into());
                                } else {
                                    queued = Some(PendingCompactionWrite::GoalResume);
                                }
                            }
                            Command::GoalSave { name } => {
                                if host_is_read_only(state.application(), &snapshot) {
                                    invalid = Some("read-only host inspection does not allow goal writes".into());
                                } else {
                                    queued = Some(PendingCompactionWrite::GoalSave(name.clone()));
                                }
                            }
                            Command::GoalSelect { name } => {
                                if host_is_read_only(state.application(), &snapshot) {
                                    invalid = Some("read-only host inspection does not allow goal writes".into());
                                } else {
                                    queued = Some(PendingCompactionWrite::GoalSelect(name.clone()));
                                }
                            }
                            Command::GoalUpdate { name, objective } => {
                                if host_is_read_only(state.application(), &snapshot) {
                                    invalid = Some("read-only host inspection does not allow goal writes".into());
                                } else {
                                    queued = Some(PendingCompactionWrite::GoalUpdate(name.clone(), objective.clone()));
                                }
                            }
                            Command::GoalDelete { name } => {
                                if host_is_read_only(state.application(), &snapshot) {
                                    invalid = Some("read-only host inspection does not allow goal writes".into());
                                } else {
                                    queued = Some(PendingCompactionWrite::GoalDelete(name.clone()));
                                }
                            }
                            Command::UpdateTasks(update) => {
                                queued = Some(PendingCompactionWrite::Tasks(update.clone()));
                            }
                            Command::SetMode { mode } => {
                                let parsed = match mode.as_str() {
                                    "ask" => Some(spore_policy::Mode::Ask),
                                    "act" => Some(spore_policy::Mode::Act),
                                    _ => None,
                                };
                                match parsed {
                                    Some(mode) if mode == spore_policy::Mode::Act && host_is_read_only(state.application(), &snapshot) => {
                                        invalid = Some("read-only host inspection does not permit ACT mode".into());
                                    }
                                    Some(mode) => queued = Some(PendingCompactionWrite::Mode(mode)),
                                    None => invalid = Some("invalid tool mode".into()),
                                }
                            }
                            Command::SetAdhd { enabled } => {
                                queued = Some(PendingCompactionWrite::Adhd(*enabled));
                            }
                            Command::SetDelegation { enabled } => {
                                if host_is_read_only(state.application(), &snapshot) {
                                    invalid = Some("read-only host inspection does not permit delegation".into());
                                } else {
                                    let current = snapshot["delegation"]["enabled"].as_bool().unwrap_or(false);
                                    let target = enabled.unwrap_or(!current);
                                    if target && (state.side_config.max_subagents == 0 || state.side_config.max_subagents > 8) {
                                        invalid = Some("max_subagents must be 1 through 8 for delegation".into());
                                    } else {
                                        queued = Some(PendingCompactionWrite::Delegation(target));
                                    }
                                }
                            }
                            Command::SetFallback { route } => {
                                let parsed = match route.as_deref() {
                                    Some(route) => match spore_harness::roles::RoleRoute::parse(route) {
                                        Ok(route) => Some(route),
                                        Err(error) => {
                                            invalid = Some(error);
                                            None
                                        }
                                    },
                                    None => None,
                                };
                                if invalid.is_none() {
                                    queued = Some(PendingCompactionWrite::Fallback(parsed));
                                }
                            }
                            Command::SetYolo { on } => {
                                let current = snapshot["yolo"].as_bool().unwrap_or(false);
                                let target = on.unwrap_or(!current);
                                if target && host_is_read_only(state.application(), &snapshot) {
                                    invalid = Some("read-only host inspection does not permit YOLO mode".into());
                                } else {
                                    queued = Some(PendingCompactionWrite::Yolo(target));
                                }
                            }
                            Command::SelectModel { .. } | Command::SelectAccount { .. } => {
                                if host_is_read_only(state.application(), &snapshot) {
                                    invalid = Some("read-only host inspection does not allow credential or model writes".into());
                                } else {
                                    queued = Some(PendingCompactionWrite::Selection(request.command.clone()));
                                }
                            }
                            Command::SetThinking { effort } => {
                                if host_is_read_only(state.application(), &snapshot) {
                                    invalid = Some("read-only host inspection does not allow credential or model writes".into());
                                } else {
                                    queued = Some(PendingCompactionWrite::Thinking(effort.clone()));
                                }
                            }
                            _ => {}
                        }
                        if let Some(reason) = invalid {
                            send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&reason)).await?;
                            continue;
                        }
                        if let Some(write) = queued {
                            if compaction_writes.len() >= MAX_QUEUED_COMPACTION_WRITES {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"queued command limit reached; wait for compaction")).await?;
                                continue;
                            }
                            let reply = write.queued_reply();
                            compaction_writes.push_back(write);
                            send(&out_tx,result(&request.id,reply)).await?;
                            continue;
                        }
                        if !compaction_read_only(&request.command) {
                            send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"compaction is in progress; cancel or wait")).await?;
                            continue;
                        }
                    }
                    if matches!(&request.command, Command::GoalSet { .. } | Command::GoalSelect { .. })
                        && state.running().is_some()
                    {
                        send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"a turn is active; cancel or wait before changing the goal")).await?;continue;
                    }
                    if matches!(&request.command, Command::SelectModel { .. } | Command::SelectAccount { .. })
                        && (state.running().is_some() || !pending_selections.is_empty())
                    {
                        if host_is_read_only(state.application(), &snapshot) {
                            send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not allow credential or model writes")).await?;
                        } else if pending_selections.len() >= 32 {
                            send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"pending selection queue is full; wait for the next interaction")).await?;
                        } else {
                            pending_selections.push_back(request.command);
                            send(&out_tx,result(&request.id,json!({"deferred":true,"message":"Selection queued for the next interaction. The current turn is unchanged."}))).await?;
                        }
                        continue;
                    }
                    match request.command{
                        Command::Initialize{..}=>{
                            if initialized{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"already initialized")).await?;continue;}
                            initialized=true;send(&out_tx,result(&request.id,json!({"version":VERSION,"capabilities":["prompt","btw","request","exec","cancel","compact","state","sessions","models","accounts","login","settings","api_proxy","jobs","questions","tasks","steer","storage"],"state":snapshot}))).await?;
                            if let Some(changes) = task_changes.as_mut() {
                                let board = changes.borrow_and_update().clone();
                                sequence += 1;
                                send(&out_tx, notification(&Event { sequence, turn_id: None, kind: EventKind::TasksState { board } })).await?;
                            }
                            job_notifications(job_handle.as_ref(), &mut sequence, &out_tx, true).await?;
                        }
                        Command::Prompt{text,attachments}=>{
                            if state.running().is_some_and(|r|r.task.is_finished()) {
                                let current=state.take_running().expect("finished task");
                                while let Ok(event)=events_rx.try_recv(){forward(&out_tx,event,&current.turn,&mut sequence).await?;}
                                let turn=current.turn.clone();
                                let withdraw=current.withdraw_prompt;
                                let cancel=current.cancel.clone();
                                let (mut app,result)=current.task.await.map_err(io::Error::other)?;
                                let withdrawn=withdraw_cancelled_prompt(withdraw,&cancel,&mut app,&result);
                                snapshot=app.snapshot();
                                if let Some(prompt_id)=withdrawn {
                                    sequence+=1;
                                    send(&out_tx,notification(&Event{sequence,turn_id:Some(turn.clone()),kind:EventKind::PromptWithdrawn{prompt_id}})).await?;
                                    sequence+=1;
                                    send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                                }
                                state.set_application(app);
                                finish_compaction_if_ready(&mut state,&mut snapshot,&mut history_cache,&out_tx,&mut sequence).await?;
                            }
                            if state.running().is_some(){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"a turn is active; cancel or wait")).await?;continue;}
                            let Ok(mut app)=state.take_idle() else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,LoopState::UNAVAILABLE)).await?;continue;
                            };
                            if let Some(update)=pending_settings.take() {
                                if let Err(reason)=apply_saved_settings(&mut app,&update.changes,&mut api_proxy,&settings_store) {
                                    snapshot=app.snapshot();
                                    state.set_application(app);
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&format!("pending settings failed; interaction not started: {reason}"))).await?;
                                    continue;
                                }
                                snapshot=app.snapshot();
                                sequence+=1;
                                send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                            }
                            if !pending_selections.is_empty() {
                                if let Err(error)=apply_pending_selections(&mut app,&settings_store,&mut pending_selections) {
                                    snapshot=app.snapshot();
                                    state.set_application(app);
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&format!("pending selection failed; interaction not started: {error}"))).await?;
                                    continue;
                                }
                                publish_selection_state(&app,&mut snapshot,&out_tx,&mut sequence).await?;
                            }
                            state.side_config=app.config.clone();
                            history_cache.replace_from(&app);
                            if let Some(jobs)=&job_handle {
                                let session=app.session_id().to_owned();
                                if let Err(error)=jobs.retire_stale(&session,"").await {
                                    sequence+=1;
                                    send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::Notice{message:format!("Old job completions were not retired: {error}")}})).await?;
                                }
                            }
                            // Attachment paths pass the workspace read policy before the turn starts.
                            if let Err(error)=app.attach_images(&attachments) {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;
                                state.set_application(app);
                                continue;
                            }
                            // Roll old messages over when the next record would
                            // cross the 64 MiB journal limit. Other preflight
                            // failures still keep the journal readable and retain
                            // the client draft.
                            if let Err(error)=app.check_prompt_capacity(&text) {
                                let _=app.attach_images(&[]);
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;
                                state.set_application(app);
                                continue;
                            }
                            let turn=app.next_turn_id();let cancel=CancellationToken::new();let task_cancel=cancel.clone();let tx=events_tx.clone();
                            announce_route(&mut app,&tx,&mut snapshot,&out_tx,&mut sequence).await?;
                            send(&out_tx,result(&request.id,json!({"accepted":true,"turn_id":turn}))).await?;
                            state.continued_accounts.clear();
                            state.turn_account=app.active_account_id();
                            let events=tx.clone();let task=tokio::spawn(guarded(app,Some(events),move|app|Box::pin(async move{app.prompt(&text,tx,task_cancel).await})));
                            state.set_running(Running{task,cancel,turn,started:Instant::now(),withdrawable:true,withdraw_prompt:false});
                        }
                        Command::LoginCancel=>{
                            let requested=state.authenticating.is_some()||state.login_id.is_some();
                            if let Some(current)=&state.authenticating{current.cancel.cancel();}
                            if let Some(app)=state.application_mut(){app.cancel_login().await;}
                            state.login_id=None;
                            send(&out_tx,result(&request.id,json!({"requested":requested}))).await?;
                        }
                        Command::Cancel=>{
                            let had_turn=state.running().is_some()||state.side_running().is_some();
                            if let Some(current)=&mut state.running{
                                current.withdraw_prompt=current.withdrawable&&inside_prompt_withdraw_window(current.started,Instant::now());
                                current.cancel.cancel();
                            }
                            if let Some(current)=&state.side_running{current.cancel.cancel();}
                            if let Some(current)=&state.compacting{current.cancel.cancel();}
                            if let Some(current)=&state.authenticating{current.cancel.cancel();}
                            if let Some(app)=state.application_mut(){app.cancel_login().await;}
                            if had_turn && let Some(jobs)=&job_handle {
                                // A process can ignore SIGTERM for seconds, so only
                                // the cancellation itself happens in the loop.
                                let session_id=jobs.session()?;
                                match jobs.stop_running().await {
                                    Ok(stopped)=>{lookups.spawn(async move { Lookup::JobsStopped{session_id,stopped:stopped.await} });}
                                    Err(error)=>{lookups.spawn(async move { Lookup::JobsStopped{session_id,stopped:Err(error)} });}
                                }
                            }
                            state.login_id=None;
                            send(&out_tx,result(&request.id,json!({"requested":state.running().is_some()||state.compacting.is_some()||state.authenticating.is_some()}))).await?;
                        }
                        Command::Compact=>{
                            if state.running().is_some(){
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"wait for the active turn before requesting compaction")).await?;continue;
                            }
                            if state.compacting.is_some(){
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"compaction is in progress")).await?;continue;
                            }
                            if state.application().is_none(){
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,LoopState::UNAVAILABLE)).await?;continue;
                            }
                            sequence+=1;
                            send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::ContextCompaction{active:true,stage:Some("preparing".into())}})).await?;
                            let job=state.application().expect("idle application checked").compaction_job();
                            let job=match job {
                                Ok(job)=>job,
                                Err(error)=>{
                                    state.compaction_events=None;
                                    sequence+=1;
                                    send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::ContextCompaction{active:false,stage:Some("complete".into())}})).await?;
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;
                                    continue;
                                }
                            };
                            let cancel=CancellationToken::new();
                            let task_cancel=cancel.clone();
                            let (compact_tx,compact_rx)=mpsc::channel(64);
                            let task=tokio::spawn(guarded(job,None,move|job|Box::pin(async move{Ok(job.run_with_events(task_cancel,Some(&compact_tx)).await)})));
                            state.compacting=Some(Compacting{task:CompactionTask::Running(task),cancel,id:request.id,started:Instant::now()});
                            state.compaction_events=Some(compact_rx);
                        }
                        Command::SetFavorite(update)=>{
                            if snapshot["session"]!=update.session {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"stale favorite session identity")).await?;continue;
                            }
                            if let Some(app)=state.application_mut() {
                                let reply=app.set_favorite(update);
                                snapshot=app.snapshot();history_cache.replace_from(app);
                                send(&out_tx,match reply {Ok(value)=>result(&request.id,value),Err(e)=>spore_protocol::error(Some(&request.id),-32000,&e.to_string())}).await?;
                            } else if state.running().is_some() {
                                // A turn owns the application, so the favorite goes through
                                // the shared journal handle and does not wait for the turn.
                                let dir=snapshot["state_dir"].as_str().unwrap_or_default().to_owned();let reply=favorite_during_turn(state.journal.as_ref(),&mut history_cache,&dir,&update);
                                send(&out_tx,match reply {Ok(value)=>result(&request.id,value),Err(e)=>spore_protocol::error(Some(&request.id),-32000,&e)}).await?;
                            } else { send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"session unavailable")).await?; }
                        }
                        Command::ReadFavorite{session,prompt_id,direction}=>{
                            let dir=snapshot["state_dir"].as_str().unwrap_or_default().to_owned();
                            let reply=if snapshot["session"]!=session {Err("stale favorite session identity".to_string())}else{
                                match display_records_for(state.application(),&dir,&session,&history_cache){
                                    Ok((records,archive))=>history::favorite_archived(&records,archive.as_ref(),prompt_id,direction),
                                    Err(error)=>Err(format!("the session could not be read: {error}")),
                                }
                            };
                            send(&out_tx,match reply {Ok(value)=>result(&request.id,value),Err(e)=>spore_protocol::error(Some(&request.id),-32000,&e)}).await?;
                        }
                        Command::ReadInteraction{index,direction,offset,tail,session:page_session}=>{
                            // A named session reads the page an independent agent writes
                            // there: the reader pages into it without owning that agent.
                            let live=snapshot["session"].as_str().unwrap_or_default();
                            let named=page_session.as_deref().filter(|named|!named.is_empty()&&*named!=live);
                            // An idle application lends its records. A read from disk
                            // owns a copy, and only when the journal changed.
                            let state_dir=snapshot["state_dir"].as_str().unwrap_or_default();
                            if named.is_some_and(|named|!spore_protocol::valid_display_session(named)) {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"invalid session identity")).await?;
                                continue;
                            }
                            let session=named.unwrap_or(live);
                            let lent:Option<history::Records>=match (named,state.application()) {
                                (None,Some(app))=>Some((std::borrow::Cow::Borrowed(app.display_records()),app.display_archive())),
                                _=>None,
                            };
                            let key=history::Key::new(state_dir,session,lent.as_ref().map(|(records,_)|records.len()));
                            let load=||spore_harness::sessions::read_live_lite(std::path::Path::new(state_dir),session)
                                .map(|(records,archive)|(std::borrow::Cow::Owned(records),archive))
                                .map_err(|error|format!("the {} could not be read: {error}",if named.is_some(){"detached session"}else{"session"}));
                            let (page,parsed)=history_reader.read(key,lent,load,state_dir,(index,direction,offset,tail));
                            match page {Ok(page)=>send_history(&out_tx,result(&request.id,page)).await?,Err(reason)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&reason)).await?,}
                            // A parsed copy lives for one reply, so return its
                            // pages afterwards. A scroll must not trim on every step.
                            if parsed {
                                state.trim_after_read();
                            }
                        }
                        Command::ApiProxy(action)=>{
                            if !proxy_action_allowed(host_is_read_only(state.application(),&snapshot),&action) {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only inspection does not allow starting the proxy")).await?;continue;
                            }
                            if proxy_stops>0 && matches!(action,spore_protocol::api_proxy::Action::Enable) {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"the API proxy is stopping")).await?;continue;
                            }
                            if matches!(action,spore_protocol::api_proxy::Action::Disable) {
                                // The running proxy can take seconds to stop.
                                let stop=api_proxy.stop_request();
                                proxy_stops+=1;
                                lookups.spawn(async move { Lookup::ProxyStopped{id:request.id,stopped:stop.await} });
                                continue;
                            }
                            let config=if let Some(app)=state.application.as_mut(){&mut app.config}else{&mut state.side_config};
                            let revision=match settings_store.snapshot(config){Ok(snapshot)=>snapshot.revision,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            let reply=api_proxy.execute(action,config,&settings_store,revision).await;
                            send(&out_tx,match reply {Ok(value)=>result(&request.id,value),Err(reason)=>spore_protocol::error(Some(&request.id),-32000,&reason)}).await?;
                        }
                        Command::GetSettings=>{
                            if let Some(app)=state.application() {
                                // The snapshot runs git, which can be slow.
                                let (store,config,id)=(settings_store.clone(),app.config.clone(),request.id);
                                lookups.spawn(async move {
                                    let snapshot=tokio::task::spawn_blocking(move||store.snapshot(&config).map_err(|error|error.to_string()))
                                        .await
                                        .unwrap_or_else(|error|Err(format!("request failed: {error}")));
                                    Lookup::Settings{id,snapshot}
                                });
                            } else {
                                send(&out_tx,result(&request.id,serde_json::to_value(&settings_snapshot).expect("settings snapshot"))).await?;
                            }
                        }
                        Command::InstallExtension{name}=>{
                            let config=state.application().map(|app|&app.config).unwrap_or(&state.side_config);
                            if let Err(reason)=extensions.start(config,&name,Some(request.id.clone())) {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&reason)).await?;
                            }
                        }
                        Command::CleanStorage=>{
                            // Journals with a live owner stay. Project temporary files
                            // expire by modification time, independently of session ownership.
                            let policy=spore_harness::storage::Policy::from_config(match state.application(){Some(app)=>&app.config,None=>&state.side_config});
                            let directory=state_dir.clone();
                            let workspace=match state.application(){Some(app)=>&app.config.workspace,None=>&state.side_config.workspace}.clone();
                            let current=snapshot["session"].as_str().filter(|session|!session.is_empty()).map(str::to_owned);
                            offload(&mut lookups,request.id,move||{
                                let mut report=spore_harness::storage::clean(&directory,&policy,current.as_deref());
                                spore_harness::storage::clean_project_tmp(&workspace,&mut report);
                                Ok(report.to_json())
                            });
                        }
                        Command::ApplySettings(update)=>{
                            if api_proxy.enabled() && update.changes.keys().any(|key|spore_protocol::api_proxy::KEYS.contains(&key.as_str())){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"Disable the API proxy before edits")).await?;continue;}
                            if let Err(reason)=spore_harness::settings::authorize(&update,settings_snapshot.revision,true){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,reason)).await?;continue;}
                            if update.changes.contains_key("agent_backend") {
                                let config=state.application().map(|app|&app.config).unwrap_or(&state.side_config);
                                if let Err(error)=spore_harness::settings_store::validate_config_update(config,&update) {
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;
                                }
                            }
                            match settings_store.apply(&update) {
                                Ok(_)=>{
                                    if let Some(value)=update.changes.get("agent_backend") {
                                        agent_backend_restart=Some(value.as_str().unwrap_or("spore-regular").to_owned());
                                    }
                                    if let Some(value)=update.changes.get("sandbox_ssh_agent") {
                                        ssh_agent_restart=Some(value.as_bool().unwrap_or(false));
                                    }
                                    extensions.cancel_disabled(&update.changes);
                                    // A turn or a compaction owns the application. The
                                    // save is durable now and reaches the agent before
                                    // the next prompt, so nothing is blocked and the
                                    // running turn keeps its configuration.
                                    let compaction_queued = state.compacting.is_some();
                                    if state.application().is_none() || compaction_queued {
                                        if compaction_queued {
                                            let mut discarded = None;
                                            defer_saved_settings(&mut discarded,&mut pending_restart,&update);
                                            compaction_writes.push_back(PendingCompactionWrite::Settings(update.clone()));
                                        } else {
                                            defer_saved_settings(&mut pending_settings,&mut pending_restart,&update);
                                        }
                                        match settings_store.snapshot(&state.side_config) {
                                            Ok(mut deferred)=>{
                                                api_proxy.annotate(&mut deferred);
                                                // The store already holds the values, so the reply
                                                // names them. The running turn keeps its own
                                                // configuration until the next interaction.
                                                for entry in &mut deferred.entries {
                                                    if let Some(value)=update.changes.get(&entry.key).filter(|value|!value.is_null()) {
                                                        entry.value=value.clone();
                                                        entry.source="saved user default".into();
                                                    }
                                                }
                                                settings_snapshot=deferred;
                                                let mut reply=serde_json::to_value(&settings_snapshot).expect("settings snapshot");
                                                reply["deferred"]=json!(true);
                                                reply["queued"]=json!(compaction_queued);
                                                reply["message"]=json!(if compaction_queued {
                                                    "Settings saved. They apply after compaction and the current interaction finish."
                                                } else {
                                                    "Settings saved. They apply at the next interaction; the current turn is unchanged."
                                                });
                                                send(&out_tx,result(&request.id,reply)).await?;
                                            }
                                            Err(e)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&e.to_string())).await?,
                                        }
                                        continue;
                                    }
                                    let Ok(app)=state.idle_mut() else {
                                        send(&out_tx,spore_protocol::error(Some(&request.id),-32000,LoopState::UNAVAILABLE)).await?;continue;
                                    };
                                    if let Err(reason)=apply_saved_settings(app,&update.changes,&mut api_proxy,&settings_store){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&reason)).await?;continue;}
                                    match settings_store.snapshot(&app.config) {
                                        Ok(mut state)=>{
                                            api_proxy.annotate(&mut state);
                                            settings_snapshot=state;
                                            // Compaction settings move the effective trigger, so the
                                            // cached state must follow or the footer keeps the old one.
                                            snapshot=app.snapshot();
                                            sequence+=1;
                                            send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                                            send(&out_tx,result(&request.id,serde_json::to_value(&settings_snapshot).expect("settings snapshot"))).await?;
                                            // Settings that are only read while starting up land in a
                                            // replacement process, not in this one. The client keeps its
                                            // streams, so it waits for the greeting instead of exiting.
                                            let restarting=spore_protocol::settings::restart_keys(&update.changes);
                                            if !restarting.is_empty() {
                                                let keys=pending_restart.get_or_insert_with(Vec::new);
                                                for key in restarting { if !keys.contains(&key) { keys.push(key); } }
                                            }
                                        }
                                        Err(e)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&e.to_string())).await?,
                                    }
                                }
                                Err(e)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&e.to_string())).await?,
                            }
                        }
                        Command::Steer(input)=>{
                            let response = match &state.running {
                                Some(active) if active.turn == input.turn_id && snapshot["session"] == input.session => {
                                    match steering.queue(&input.turn_id, spore_agent::steering::Input { id: input.id.clone(), text: input.text }) {
                                        Ok(applied)=>result(&request.id,json!({"id":input.id,"queued":!applied,"applied":applied})),
                                        Err(error)=>spore_protocol::error(Some(&request.id),-32000,&error.to_string()),
                                    }
                                }
                                _=>spore_protocol::error(Some(&request.id),-32000,"steering requires the current active session and turn"),
                            };
                            send(&out_tx,response).await?;
                        }
                        Command::ReadTasks{session}=>{
                            let response = tasks.as_ref().ok_or_else(||io::Error::other("task tracking is not enabled")).and_then(|tasks|tasks.read(&session));
                            send(&out_tx, match response { Ok(board)=>result(&request.id,json!(board)), Err(error)=>spore_protocol::error(Some(&request.id),-32000,&error.to_string()) }).await?;
                        }
                        Command::UpdateTasks(update)=>{
                            let response = tasks.as_ref().ok_or_else(||io::Error::other("task tracking is not enabled")).and_then(|tasks|tasks.update(update));
                            send(&out_tx, match response { Ok(board)=>result(&request.id,json!(board)), Err(error)=>spore_protocol::error(Some(&request.id),-32000,&error.to_string()) }).await?;
                        }
                        Command::ApproveTool {session,id,digest,allow,remember}=>{
                            let response=match approvals.answer_remember(&session,&id,&digest,allow,remember) { Ok(())=>result(&request.id,json!({"answered":true,"single_use":!remember,"remembered":allow&&remember})), Err(error)=>spore_protocol::error(Some(&request.id),-32000,&error.to_string()) };
                            send(&out_tx,response).await?;
                        }
                        Command::AnswerQuestion(answer)=>{
                            // A question the journal already records as answered
                            // is never answered a second time.
                            let session=answer.session.clone();
                            let question_id=answer.question_id.clone();
                            let answered=spore_harness::acks::answered(&display_records(&state,&snapshot))
                                .iter().any(|known|*known==question_id.as_str());
                            let response = if answered {
                                spore_protocol::error(Some(&request.id),-32000,"question was already answered")
                            } else {
                                match questions.answer(answer) {
                                    Ok(())=>{
                                        record_question_answer(&state,&session,&question_id);
                                        result(&request.id,json!({"answered":true}))
                                    }
                                    Err(error)=>spore_protocol::error(Some(&request.id),-32000,&error.to_string()),
                                }
                            };
                            send(&out_tx,response).await?;
                        }
                        Command::Jobs{session}=>{
                            let response = match &job_handle {
                                Some(jobs) => jobs.list(&session).await.map(|jobs| json!({"session_id":session,"jobs":jobs})),
                                None => Err(io::Error::other("managed jobs are not enabled for this launch")),
                            };
                            send(&out_tx, match response { Ok(value)=>result(&request.id,value), Err(error)=>spore_protocol::error(Some(&request.id),-32000,&error.to_string()) }).await?;
                        }
                        Command::JobCancel{session,id}=>{
                            let response = match &job_handle {
                                Some(jobs) => jobs.cancel(&session,&id).await.map(|job| json!({"job":job})),
                                None => Err(io::Error::other("managed jobs are not enabled for this launch")),
                            };
                            send(&out_tx, match response { Ok(value)=>result(&request.id,value), Err(error)=>spore_protocol::error(Some(&request.id),-32000,&error.to_string()) }).await?;
                        }
                        Command::GoalStatus=>{
                            let goals=match session_goals(&state_dir,&snapshot){Ok(goals)=>goals,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            match goals.load(){Ok(goal)=>send(&out_tx,result(&request.id,json!(goal))).await?,Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?}
                            continue;
                        }
                        Command::GoalSet{objective}=>{
                            if host_is_read_only(state.application(),&snapshot){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not allow goal writes")).await?;continue;}
                            let goals=match session_goals(&state_dir,&snapshot){Ok(goals)=>goals,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            match goals.replace(&objective,spore_harness::goals::Budget::default(),None){Ok(goal)=>send(&out_tx,result(&request.id,json!(goal))).await?,Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?}
                            continue;
                        }
                        Command::PermissionList=>{
                            let paths=spore_harness::path_permissions::current(&state_dir);
                            let mut value=json!({
                                "deny_read":paths.deny_read,
                                "deny_write":paths.deny_write,
                                "allow_exceptions":paths.allow_exceptions,
                                "writable_roots":paths.writable_roots,
                            });
                            let mut notices=Vec::new();
                            for list in [
                                spore_harness::path_permissions::List::DenyRead,
                                spore_harness::path_permissions::List::AllowExceptions,
                                spore_harness::path_permissions::List::WritableRoots,
                            ] {
                                if let Some(text)=spore_harness::path_permissions::warning(&paths,list){notices.push(text);}
                            }
                            if !notices.is_empty(){value["notice"]=json!(notices.join("; "));}
                            let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
                            value["conflicts"]=spore_harness::path_permissions::conflicts(&paths,&home);
                            value["file"]=json!(spore_harness::path_permissions::file_path(&state_dir).display().to_string());
                            value["backend"]=json!(state.application().map(|app|app.config.backend.clone()).unwrap_or_default());
                            send(&out_tx,result(&request.id,json!({"permissions":value}))).await?;
                            continue;
                        }
                        Command::PermissionEdit{ref list,ref action,index,ref value}=>{
                            if host_is_read_only(state.application(),&snapshot){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not allow permission writes")).await?;continue;}
                            let Some(list)=spore_harness::path_permissions::List::parse(list) else {send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"unknown path list")).await?;continue;};
                            let Some(action)=spore_harness::path_permissions::Action::parse(action) else {send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"unknown path list action")).await?;continue;};
                            let before = spore_harness::path_permissions::current(&state_dir);
                            match spore_harness::path_permissions::edit(&state_dir,list,action,index,value.as_deref()){
                                Ok(paths)=>{
                                    if paths != before {
                                        let keys = pending_restart.get_or_insert_with(Vec::new);
                                        let key = format!("permissions.{}",list.name());
                                        if !keys.contains(&key) { keys.push(key); }
                                    }
                                    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
                                    let conflicts = spore_harness::path_permissions::conflicts(&paths,&home);
                                    let mut value=json!({
                                        "deny_read":paths.deny_read,
                                        "deny_write":paths.deny_write,
                                        "allow_exceptions":paths.allow_exceptions,
                                        "writable_roots":paths.writable_roots,
                                        "file":spore_harness::path_permissions::file_path(&state_dir).display().to_string(),
                                    });
                                    value["conflicts"]=conflicts;
                                    value["restart_pending"]=json!(pending_restart.is_some());
                                    value["backend"]=snapshot["sandbox_configured"].clone();
                                    if let Some(text)=spore_harness::path_permissions::warning(&paths,list){value["notice"]=json!(text);}
                                    send(&out_tx,result(&request.id,json!({"permissions":value}))).await?
                                }
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error)).await?,
                            }
                            continue;
                        }
                        Command::GoalList=>{
                            let templates=spore_harness::goals::GoalTemplates::new(state_dir.clone());
                            match templates.list(){Ok(goals)=>send(&out_tx,result(&request.id,json!({"goals":goals}))).await?,Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?}
                            continue;
                        }
                        Command::GoalSave{name}=>{
                            if host_is_read_only(state.application(),&snapshot){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not allow goal writes")).await?;continue;}
                            let goals=match session_goals(&state_dir,&snapshot){Ok(goals)=>goals,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            let current=match goals.load(){Ok(Some(goal))=>goal,Ok(None)=> {send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"no goal is recorded")).await?;continue;},Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            let templates=spore_harness::goals::GoalTemplates::new(state_dir.clone());
                            let title=name.replace(['-','_']," ");
                            match templates.save(&name,&title,&current.objective,current.budget){Ok(goal)=>send(&out_tx,result(&request.id,json!(goal))).await?,Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?}
                            continue;
                        }
                        Command::GoalSelect{name}=>{
                            if host_is_read_only(state.application(),&snapshot){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not allow goal writes")).await?;continue;}
                            let templates=spore_harness::goals::GoalTemplates::new(state_dir.clone());
                            let template=match templates.get(&name){Ok(Some(goal))=>goal,Ok(None)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"no goal template with this name exists")).await?;continue;},Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            let goals=match session_goals(&state_dir,&snapshot){Ok(goals)=>goals,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            match goals.replace(&template.objective,template.budget,None){Ok(goal)=>send(&out_tx,result(&request.id,json!(goal))).await?,Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?}
                            continue;
                        }
                        Command::GoalUpdate{name,objective}=>{
                            if host_is_read_only(state.application(),&snapshot){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not allow goal writes")).await?;continue;}
                            let templates=spore_harness::goals::GoalTemplates::new(state_dir.clone());
                            match templates.update(&name,&objective){Ok(goal)=>send(&out_tx,result(&request.id,json!(goal))).await?,Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?}
                            continue;
                        }
                        Command::GoalDelete{name}=>{
                            if host_is_read_only(state.application(),&snapshot){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not allow goal writes")).await?;continue;}
                            let templates=spore_harness::goals::GoalTemplates::new(state_dir.clone());
                            match templates.delete(&name){Ok(())=>send(&out_tx,result(&request.id,json!({"deleted":name}))).await?,Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?}
                            continue;
                        }
                        Command::GoalClear=>{
                            if host_is_read_only(state.application(),&snapshot){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not allow goal writes")).await?;continue;}
                            let goals=match session_goals(&state_dir,&snapshot){Ok(goals)=>goals,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            match goals.clear(){Ok(()) => send(&out_tx,result(&request.id,json!({"cleared":true}))).await?,Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?}
                            continue;
                        }
                        Command::GoalPause=>{
                            if host_is_read_only(state.application(),&snapshot){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not allow goal writes")).await?;continue;}
                            let goals=match session_goals(&state_dir,&snapshot){Ok(goals)=>goals,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            let paused=match goals.load(){
                                Ok(Some(goal)) if goal.status==spore_harness::goals::Status::Active=>goals.pause(),
                                Ok(Some(goal))=>Ok(goal),
                                Ok(None)=>Err(io::Error::new(io::ErrorKind::NotFound,"no goal is recorded")),
                                Err(error)=>Err(error),
                            };
                            let goal=match paused{Ok(goal)=>goal,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            send(&out_tx,result(&request.id,json!(goal))).await?;
                            sequence+=1;
                            send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::Notice{message:"Goal paused; no further turn starts until /goal resume.".into()}})).await?;
                            continue;
                        }
                        Command::GoalResume=>{
                            if host_is_read_only(state.application(),&snapshot){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not allow goal writes")).await?;continue;}
                            let goals=match session_goals(&state_dir,&snapshot){Ok(goals)=>goals,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            if state.application().is_none() && state.running().is_none(){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,LoopState::UNAVAILABLE)).await?;continue;}
                            let resumed=match goals.load(){
                                Ok(Some(goal)) if goal.status==spore_harness::goals::Status::Active=>Ok(goal),
                                Ok(_)=>goals.resume(),
                                Err(error)=>Err(error),
                            };
                            let goal=match resumed{Ok(goal)=>goal,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            send(&out_tx,result(&request.id,json!(goal))).await?;
                            // Resuming re-arms the goal, so the host takes the next
                            // turn itself; waiting for a new prompt would leave a
                            // resumed goal sitting still.
                            if let Some(app)=state.take_application() {
                                let turn=app.next_turn_id();let cancel=CancellationToken::new();let task_cancel=cancel.clone();let tx=events_tx.clone();
                                let prompt="Continue your goal".to_string();
                                let events=tx.clone();let body=prompt.clone();
                                let task=tokio::spawn(guarded(app,Some(events),move|app|Box::pin(async move{app.prompt(&body,tx,task_cancel).await})));
                                state.set_running(Running{task,cancel,turn,started:Instant::now(),withdrawable:false,withdraw_prompt:false});
                            } else {
                                sequence+=1;
                                send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::Notice{message:"Goal resumed; the next finished turn continues it.".into()}})).await?;
                            }
                            continue;
                        }
                        Command::State=>{let mut snapshot_state=snapshot.clone();snapshot_state["active_turn"]=json!(state.running().map(|r|&r.turn));snapshot_state["compacting"]=json!(state.compacting.is_some());send(&out_tx,result(&request.id,snapshot_state)).await?;}
                        Command::NewSession|Command::Resume{..}=>{
                            if state.running().is_some(){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"wait for the active turn before switching sessions")).await?;continue;}
                            let id=match &request.command{Command::Resume{session}=>Some(session.as_str()),_=>None};
                            let (running,wanted,config,worker)={
                                let Ok(app)=state.idle_mut() else {
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,LoopState::UNAVAILABLE)).await?;continue;
                                };
                                let wanted=match id {
                                    Some(id)=>spore_harness::session_scope::backend(&app.config.state_dir,id).unwrap_or_else(||app.config.backend.clone()),
                                    None=>app.config.backend.clone(),
                                };
                                (app.environment_backend(),wanted,app.config.clone(),app.worker().to_path_buf())
                            };
                            // A session with another stored backend needs a new
                            // environment, so reopen the application for it.
                            if wanted!=running {
                                let previous=match id{Some(id)=>spore_harness::session_scope::backend(&config.state_dir,id),None=>None};
                                if let Err(error)=reopen_application(&mut state,config,worker,id,previous).await {
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error)).await?;continue;
                                }
                                if let Some(app)=state.application(){
                                    snapshot=app.snapshot();
                                    history_cache.replace_from(app);
                                }
                                sequence+=1;
                                send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                                send(&out_tx,result(&request.id,snapshot.clone())).await?;
                                continue;
                            }
                            let Ok(app)=state.idle_mut() else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,LoopState::UNAVAILABLE)).await?;continue;
                            };
                            match app.switch_session(id).await{Ok(())=>{snapshot=app.snapshot();send(&out_tx,result(&request.id,snapshot.clone())).await?;},Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?}
                        }
                        Command::DeleteSession{session,target}=>{
                            if host_is_read_only(state.application(),&snapshot){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not allow session deletion")).await?;continue;}
                            if state.running().is_some()||state.compacting.is_some()||state.authenticating.is_some()||state.login_id.is_some(){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"finish the active turn, compaction, or login before deleting a session")).await?;continue;}
                            if snapshot["session"]!=session {send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"stale delete session identity")).await?;continue;}
                            let Ok(app)=state.idle_mut() else {send(&out_tx,spore_protocol::error(Some(&request.id),-32000,LoopState::UNAVAILABLE)).await?;continue;};
                            let target=target.unwrap_or_else(||session.clone());
                            let deletion=if target==session {
                                app.delete_session().await
                            } else {
                                spore_harness::trash::delete_idle(&app.config,&target).map_err(AppError::from)
                            };
                            match deletion {
                                Ok(())=>{
                                    snapshot=app.snapshot();
                                    history_cache.replace_from(app);
                                    let mut reply=snapshot.clone();
                                    reply["trashed"]=json!(target);
                                    send(&out_tx,result(&request.id,reply)).await?;
                                }
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?,
                            }
                        }
                        Command::RestoreSession{session}=>{
                            if host_is_read_only(state.application(),&snapshot){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not allow session restoration")).await?;continue;}
                            let config=state.application().map(|app|&app.config).unwrap_or(&state.side_config);
                            match spore_harness::trash::restore(config,&session) {
                                Ok(())=>send(&out_tx,result(&request.id,json!({"restored":session}))).await?,
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?,
                            }
                        }
                        Command::BranchSession{session,page,name}=>{
                            if state.running().is_some()||state.authenticating.is_some()||state.login_id.is_some() {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"cancel or finish the active turn or login before branching")).await?;continue;
                            }
                            if snapshot["session"]!=session {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"stale branch session identity")).await?;continue;
                            }
                            let Some(app)=state.application_mut() else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"session is not available")).await?;continue;
                            };
                            match app.branch_session(page,name.as_deref()).await {
                                Ok(value)=>{
                                    snapshot=value;
                                    history_cache.replace_from(app);
                                    sequence+=1;
                                    send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                                    send(&out_tx,result(&request.id,snapshot.clone())).await?;
                                }
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?,
                            }
                        }
                        Command::RewindSession{session,page}=>{
                            if state.running().is_some()||state.authenticating.is_some()||state.login_id.is_some() {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"cancel or finish the active turn or login before rewinding")).await?;continue;
                            }
                            if snapshot["session"]!=session {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"stale rewind session identity")).await?;continue;
                            }
                            let Some(app)=state.application_mut() else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"session is not available")).await?;continue;
                            };
                            match app.branch_session(page,Some("rewind")).await {
                                Ok(value)=>{
                                    snapshot=value;
                                    history_cache.replace_from(app);
                                    sequence+=1;
                                    send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                                    send(&out_tx,result(&request.id,snapshot.clone())).await?;
                                }
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?,
                            }
                        }
                        Command::SessionTree{session}=>{
                            if snapshot["session"]!=session {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"stale session tree identity")).await?;continue;
                            }
                            let dir=snapshot["state_dir"].as_str().unwrap_or_default().to_owned();
                            // The confirmed journal holds what the client has seen.
                            let confirmed=state.application().map_or_else(||history_cache.len(),|app|app.display_records().len());
                            let (state_dir,running)=(state_dir.clone(),state.running().is_some());
                            offload(&mut lookups,request.id,move||{
                                let (mut records,_)=spore_harness::sessions::read_live_lite(std::path::Path::new(&dir),&session)
                                    .map_err(|error|format!("the session could not be read: {error}"))?;
                                records.truncate(confirmed);
                                spore_harness::branching::tree(&state_dir,&session,&records,running).map_err(|error|error.to_string())
                            });
                        }
                        Command::ListJobs{session}=>{
                            let directory=state_dir.clone();
                            offload(&mut lookups,request.id,move||spore_harness::jobs::list(&directory,session.as_deref())
                                .map(|jobs|json!({"jobs":jobs})).map_err(|error|error.to_string()));
                            continue;
                        }
                        Command::Stats=>{
                            let Some(active)=state.application() else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"no active session")).await?;
                                continue;
                            };
                            match active.memory_report() {
                                Ok(report)=>{
                                    send(&out_tx,result(&request.id,report)).await?;
                                }
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?,
                            }
                            continue;
                        }
                        Command::ListAgents{session}=>{
                            let directory=state_dir.clone();
                            offload(&mut lookups,request.id,move||spore_harness::delegation::list(&directory,session.as_deref())
                                .map(|agents|json!({"agents":agents})).map_err(|error|error.to_string()));
                            continue;
                        }
                        Command::JobOutput{session,id}=>{
                            let directory=state_dir.clone();
                            offload(&mut lookups,request.id,move||spore_harness::jobs::output(&directory,&session,&id)
                                .map_err(|error|error.to_string()));
                            continue;
                        }
                        Command::AgentDetail{session,agent}=>{
                            let directory=state_dir.clone();
                            offload(&mut lookups,request.id,move||spore_harness::delegation::detail(&directory,&session,&agent)
                                .map(|(summary,transcript)|json!({"agent":summary,"transcript":transcript})).map_err(|error|error.to_string()));
                            continue;
                        }
                        Command::SetAdhd{enabled}=>{
                            if state.application().is_none() {
                                match save_during_turn(&settings_store,&state.side_config,"adhd",json!(enabled)) {
                                    Ok(())=>{
                                        pending_toggles.push(Toggle::Adhd(enabled));
                                        let mut reply=snapshot.clone();reply["deferred"]=json!(true);
                                        send(&out_tx,result(&request.id,reply)).await?;
                                    }
                                    Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error)).await?,
                                }
                                continue;
                            }
                            let Some(app)=state.application_mut() else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"wait for the active turn before using this command")).await?;continue;
                            };
                            app.set_adhd(enabled);
                            let revision=match settings_store.snapshot(&app.config){Ok(snapshot)=>snapshot.revision,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            let update=spore_protocol::settings::Update{revision,changes:std::collections::BTreeMap::from([("adhd".into(),json!(enabled))])};
                            if let Err(error)=settings_store.apply(&update){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}
                            snapshot=app.snapshot();
                            send(&out_tx,result(&request.id,snapshot.clone())).await?;
                            continue;
                        }
                        Command::SetMode{mode}=>{
                            if state.application().is_none() {
                                let requested=match mode.as_str(){ "ask"=>spore_policy::Mode::Ask, "act"=>spore_policy::Mode::Act, _=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"invalid tool mode")).await?;continue;} };
                                let label=if requested==spore_policy::Mode::Act { "act" } else { "ask" };
                                let read_only=host_is_read_only(None,&snapshot);
                                if read_only && requested==spore_policy::Mode::Act {
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not permit ACT mode")).await?;continue;
                                }
                                if !read_only && let Err(error)=save_during_turn(&settings_store,&state.side_config,"mode",json!(label)) {
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error)).await?;continue;
                                }
                                // A switch reaches the next tool call of the running
                                // turn at once. The queued toggle only records it.
                                let mut at_once=false;
                                if let Some(policy)=&state.policy && let Ok(mut live)=policy.write() {
                                    *live=live.clone().with_mode(requested);
                                    at_once=true;
                                }
                                pending_toggles.push(Toggle::Mode(requested));
                                if at_once {
                                    snapshot["mode"]=json!(label);
                                    sequence+=1;
                                    send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                                }
                                send(&out_tx,result(&request.id,json!({"mode":label,"deferred":!at_once}))).await?;
                                continue;
                            }
                            let Some(app)=state.application_mut() else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"wait for the active turn before using this command")).await?;continue;
                            };
                            let mode=match mode.as_str(){ "ask"=>spore_policy::Mode::Ask, "act"=>spore_policy::Mode::Act, _=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"invalid tool mode")).await?;continue;} };
                            if let Err(reason)=app.set_mode_checked(mode){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&reason)).await?;continue;}
                            let label=if mode==spore_policy::Mode::Act { "act" } else { "ask" };
                            if app.read_only_host() {
                                // ASK is already forced. Never persist a settings write.
                                snapshot=app.snapshot();
                                sequence+=1;
                                send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                                send(&out_tx,result(&request.id,json!({"mode":label}))).await?;
                                continue;
                            }
                            let revision=match settings_store.snapshot(&app.config){Ok(snapshot)=>snapshot.revision,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            let update=spore_protocol::settings::Update{revision,changes:std::collections::BTreeMap::from([("mode".into(),json!(label))])};
                            if let Err(error)=settings_store.apply(&update){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}
                            snapshot=app.snapshot();
                            sequence+=1;
                            send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                            send(&out_tx,result(&request.id,json!({"mode":label}))).await?;
                            continue;
                        }
                        Command::SetYolo{on}=>{
                            let Some(mut app)=state.take_application() else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"end the active turn before switching YOLO")).await?;
                                continue;
                            };
                            let on=on.unwrap_or(!app.yolo());
                            let outcome=app.set_yolo(on).await;
                            let after=app.snapshot();
                            state.set_application(app);
                            if let Err(reason)=outcome {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&reason)).await?;
                                continue;
                            }
                            snapshot=after;
                            sequence+=1;
                            send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                            send(&out_tx,result(&request.id,json!({"yolo":on}))).await?;
                            continue;
                        }
                        Command::SetApprovalPolicy{mode}=>{
                            if mode.is_none() {
                                send(&out_tx,result(&request.id,json!({"approval_policy":snapshot["approval_policy"]}))).await?;
                                continue;
                            }
                            let mode=match mode.as_deref().and_then(spore_policy::approval_policy::Mode::parse){Some(mode)=>mode,None=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"invalid approval policy mode")).await?;continue;}};
                            if state.application().is_none() {
                                use spore_policy::approval_policy::Mode as Policy;
                                let current=snapshot["approval_policy"].as_str().and_then(Policy::parse).unwrap_or_default();
                                if let Err(error)=spore_harness::approval_policy::save(&state_dir,mode) {
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;
                                }
                                // A stricter policy reaches the running guard at once. A looser
                                // one waits for the turn to end. A turn that started with
                                // approvals off has no approval gate, so it also waits.
                                let rank=|value:Policy|match value{Policy::Off=>0,Policy::Lax=>1,Policy::Strict=>2};
                                let guard=state.guard.clone();
                                let at_once=guard.is_some() && !host_is_read_only(None,&snapshot) && current!=Policy::Off && rank(mode)>rank(current);
                                if at_once && let Some(guard)=&guard { guard.set_approval_policy(mode); }
                                pending_toggles.push(Toggle::ApprovalPolicy(mode));
                                if at_once {
                                    snapshot["approval_policy"]=json!(mode.as_str());
                                    sequence+=1;
                                    send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                                }
                                send(&out_tx,result(&request.id,json!({"approval_policy":mode.as_str(),"deferred":!at_once}))).await?;
                                continue;
                            }
                            let Some(app)=state.application_mut() else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"wait for the active turn before using this command")).await?;continue;
                            };
                            if let Err(error)=app.set_approval_policy(mode){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}
                            snapshot=app.snapshot();
                            sequence+=1;
                            send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                            send(&out_tx,result(&request.id,json!({"approval_policy":mode.as_str()}))).await?;
                            continue;
                        }
                        Command::SetSandbox{backend,reset}=>{
                            if backend.is_none() && !reset {
                                // A status read is safe during a turn: it uses the
                                // last snapshot instead of the live application.
                                let running=snapshot["isolation"]["backend"].as_str().unwrap_or("unknown").to_owned();
                                let next=snapshot["sandbox_next"].as_str().unwrap_or(&running).to_owned();
                                let configured=snapshot["sandbox_configured"].as_str().unwrap_or("unknown").to_owned();
                                send(&out_tx,result(&request.id,json!({"backend":running,"next":next,"configured":configured,"applied":false}))).await?;
                                continue;
                            }
                            if state.running().is_some()||state.compacting.is_some()||state.authenticating.is_some()||state.login_id.is_some(){
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"finish the active turn, compaction, or login before changing the sandbox backend")).await?;continue;
                            }
                            let name=match backend.as_deref(){
                                Some(raw)=>match spore_harness::session_scope::parse_backend(raw){
                                    Some(name)=>Some(name),
                                    None=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"invalid sandbox backend")).await?;continue;}
                                },
                                None=>None,
                            };
                            let prepared=match state.application_mut(){
                                Some(app)=>{
                                    let id=app.session_id().to_owned();
                                    let running=app.environment_backend();
                                    let configured=app.config.backend.clone();
                                    let config=app.config.clone();
                                    let worker=app.worker().to_path_buf();
                                    let previous=spore_harness::session_scope::backend(&config.state_dir,&id);
                                    if let Err(error)=app.set_sandbox(name){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}
                                    let next=app.effective_backend();
                                    (id,running,configured,config,worker,next,previous)
                                }
                                None=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"wait for the active turn before using this command")).await?;continue;}
                            };
                            let (id,running,configured,config,worker,next,previous)=prepared;
                            let mut applied=false;
                            if next!=running {
                                match reopen_application(&mut state,config,worker,Some(&id),previous).await {
                                    Ok(())=>applied=true,
                                    Err(error)=>{
                                        send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error)).await?;continue;
                                    }
                                }
                            }
                            if let Some(app)=state.application(){
                                snapshot=app.snapshot();
                                history_cache.replace_from(app);
                            }
                            if applied {
                                sequence+=1;
                                send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                            }
                            let running_after=snapshot["isolation"]["backend"].as_str().unwrap_or("unknown").to_owned();
                            send(&out_tx,result(&request.id,json!({"backend":running_after,"next":next,"configured":configured,"applied":applied}))).await?;
                            continue;
                        }
                        Command::ApprovalProfile=>{
                            let profile=spore_policy::approval_profile::Profile::open(&state_dir);
                            send(&out_tx,result(&request.id,json!({"entries":profile.entries(),"path":profile.path().to_string_lossy()}))).await?;
                            continue;
                        }
                        Command::SetDelegation{enabled}=>{
                            if state.application().is_none() {
                                let current=pending_toggles.iter().rev().find_map(|toggle|match toggle{Toggle::Delegation(value)=>Some(*value),_=>None}).unwrap_or_else(||snapshot["delegation"]["enabled"].as_bool().unwrap_or(false));
                                let target=enabled.unwrap_or(!current);
                                if host_is_read_only(None,&snapshot) {
                                    if target {
                                        send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not permit delegation")).await?;
                                    } else {
                                        send(&out_tx,result(&request.id,json!({"enabled":false}))).await?;
                                    }
                                    continue;
                                }
                                if target && (state.side_config.max_subagents==0 || state.side_config.max_subagents>8) {
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"max_subagents must be 1 through 8 for delegation")).await?;continue;
                                }
                                match save_during_turn(&settings_store,&state.side_config,"delegation_enabled",json!(target)) {
                                    Ok(())=>{
                                        pending_toggles.push(Toggle::Delegation(target));
                                        send(&out_tx,result(&request.id,json!({"enabled":target,"deferred":true}))).await?;
                                    }
                                    Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error)).await?,
                                }
                                continue;
                            }
                            let Some(app)=state.application_mut() else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"wait for the active turn before using this command")).await?;continue;
                            };
                            let target=enabled.unwrap_or(!app.config.delegation_enabled);
                            if app.read_only_host() {
                                if target {
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not permit delegation")).await?;
                                } else {
                                    send(&out_tx,result(&request.id,json!({"enabled":false}))).await?;
                                }
                                continue;
                            }
                            if let Err(error)=app.set_delegation(target).await {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;
                            }
                            let revision=match settings_store.snapshot(&app.config){Ok(snapshot)=>snapshot.revision,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            let update=spore_protocol::settings::Update{revision,changes:std::collections::BTreeMap::from([("delegation_enabled".into(),json!(target))])};
                            if let Err(error)=settings_store.apply(&update){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}
                            snapshot=app.snapshot();
                            sequence+=1;
                            send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                            send(&out_tx,result(&request.id,json!({"enabled":target}))).await?;
                            continue;
                        }
                        Command::SetFallback{route}=>{
                            if state.application().is_none() {
                                let parsed=match route.as_deref(){
                                    Some(route)=>match spore_harness::roles::RoleRoute::parse(route){Ok(route)=>Some(route),Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error)).await?;continue;}},
                                    None=>None,
                                };
                                let (key,value)=Application::fallback_setting(&state.side_config,parsed.as_ref());
                                match save_during_turn(&settings_store,&state.side_config,&key,value) {
                                    Ok(())=>{
                                        pending_toggles.push(Toggle::Fallback(parsed));
                                        let mut reply=snapshot.clone();reply["deferred"]=json!(true);
                                        send(&out_tx,result(&request.id,reply)).await?;
                                    }
                                    Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error)).await?,
                                }
                                continue;
                            }
                            let Some(app)=state.application_mut() else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"wait for the active turn before using this command")).await?;continue;
                            };
                            let parsed=match route.as_deref(){
                                Some(route)=>match spore_harness::roles::RoleRoute::parse(route){Ok(route)=>Some(route),Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error)).await?;continue;}},
                                None=>None,
                            };
                            if let Err(error)=app.set_fallback(parsed.clone()){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}
                            let revision=match settings_store.snapshot(&app.config){Ok(snapshot)=>snapshot.revision,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            let setting=app.config.default_models.as_ref().map(|defaults|("default_models.secondary".into(),json!(defaults.secondary))).unwrap_or_else(||("fallback".into(),parsed.as_ref().map(|route|json!(route.label())).unwrap_or(Value::Null)));
                            let update=spore_protocol::settings::Update{revision,changes:std::collections::BTreeMap::from([setting])};
                            if let Err(error)=settings_store.apply(&update){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}
                            snapshot=app.snapshot();
                            send(&out_tx,result(&request.id,snapshot.clone())).await?;
                            continue;
                        }
                        Command::Usage=>{
                            if usage_waiting.is_empty() {
                                let directory=state_dir.clone();
                                lookups.spawn(async move { Lookup::Usage(Application::account_usage_at(&directory).await) });
                            }
                            usage_waiting.push(request.id);
                            continue;
                        }
                        Command::ListModels=>{
                            let config=state.application().map(|app|&app.config).unwrap_or(&state.side_config).clone();
                            let current=snapshot["model"].as_str().map(str::to_owned).unwrap_or_else(||if config.script.is_some(){"scripted".to_owned()}else{config.model_id().to_owned()});
                            // Discovery can wait on the network.
                            offload(&mut lookups,request.id,move||Application::list_models_at(&config,&current)
                                .map(|models|json!({"models":models})).map_err(|error|error.to_string()));
                            continue;
                        }
                        Command::ListAccounts{provider}=>{
                            let outcome=Application::list_accounts_at(&state_dir,provider.as_deref());
                            match outcome {
                                Ok(accounts)=>{
                                    sequence+=1;
                                    send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::AccountsState{accounts:accounts.clone()}})).await?;
                                    send(&out_tx,result(&request.id,json!({"accounts":accounts}))).await?;
                                }
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?,
                            }
                        }
                        Command::MoveAccount{provider,account_id,delta}=>{
                            if host_is_read_only(state.application(),&snapshot) {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not allow credential or model writes")).await?;continue;
                            }
                            let outcome=(|| -> Result<_,AppError> {
                                spore_harness::state::credential_store(&state_dir).move_account(&provider,&account_id,delta)?;
                                Application::list_accounts_at(&state_dir,Some(&provider))
                            })();
                            if outcome.is_ok() {
                                if let Some(app)=state.application(){snapshot=app.snapshot();}
                                if let Ok(accounts)=Application::list_accounts_at(&state_dir,None) {
                                    snapshot["accounts"]=serde_json::to_value(&accounts).unwrap_or_default();
                                    sequence+=1;
                                    send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::AccountsState{accounts}})).await?;
                                }
                                sequence+=1;
                                send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                            }
                            send(&out_tx,match outcome{Ok(accounts)=>result(&request.id,json!({"accounts":accounts,"moved":{"provider":provider,"account_id":account_id,"delta":delta}})),Err(error)=>spore_protocol::error(Some(&request.id),-32000,&error.to_string())}).await?;
                        }
                        Command::ListSessions|Command::ListSessionTrash=>{
                            let config=state.application().map(|app|&app.config).unwrap_or(&state.side_config).clone();
                            let session=snapshot["session"].as_str().unwrap_or_default().to_owned();
                            let trash=matches!(request.command,Command::ListSessionTrash);
                            offload(&mut lookups,request.id,move||{
                                let listing=if trash {
                                    spore_harness::application::interaction::list_trash_at(&config)
                                } else {
                                    spore_harness::application::interaction::list_sessions_at(&config,&session)
                                };
                                listing.map(|sessions|json!({"sessions":sessions})).map_err(|error|error.to_string())
                            });
                            continue;
                        }
                        Command::SelectAccount{..}|Command::LogoutAccount{..}|Command::AddModel{..}|Command::RemoveModel{..}|Command::SelectModel{..}|Command::SetThinking{..}|Command::Login{..}|Command::LoginComplete{..}=>{
                            let credential_write=true;
                            if credential_write && host_is_read_only(state.application(),&snapshot) {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only host inspection does not allow credential or model writes")).await?;continue;
                            }
                            let Some(app)=&mut state.application else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"wait for the active turn before using this command")).await?;continue;
                            };
                            let route_command=matches!(&request.command,Command::SelectModel{..}|Command::SetThinking{..}|Command::SelectAccount{..}|Command::LogoutAccount{..});
                            let accounts_command=matches!(&request.command,Command::ListAccounts{..}|Command::SelectAccount{..}|Command::LogoutAccount{..});
                            let outcome=match request.command {
                                Command::SelectAccount{provider,account_id}=>apply_selection(app,&settings_store,&Command::SelectAccount{provider:provider.clone(),account_id:account_id.clone()}).and_then(|()|app.list_accounts(Some(&provider))).map(|accounts|json!({"accounts":accounts,"selected":{"provider":provider,"account_id":account_id}})),
                                Command::LogoutAccount{provider,account_id}=>app.remove_account(&provider,&account_id).and_then(|()|app.list_accounts(Some(&provider))).map(|accounts|json!({"accounts":accounts,"removed":{"provider":provider,"account_id":account_id}})),
                                Command::AddModel{ref provider,ref model} | Command::RemoveModel{ref provider,ref model}=>{
                                    let added=matches!(request.command,Command::AddModel{..});
                                    let saved=if added { app.add_model_entry(provider,model) } else { app.remove_model_entry(provider,model) };
                                    match saved {
                                        Ok(())=>{
                                            // The list can wait for providers.
                                            let (config,current,provider,model)=(app.config.clone(),app.current_model_id().to_owned(),provider.clone(),model.clone());
                                            offload(&mut lookups,request.id,move||{
                                                let models=Application::list_models_at(&config,&current).map_err(|error|error.to_string())?;
                                                let mut reply=json!({"models":models});
                                                reply[if added {"added"} else {"removed"}]=json!({"provider":provider,"id":model});
                                                Ok(reply)
                                            });
                                            continue;
                                        }
                                        Err(error)=>Err(error),
                                    }
                                }
                                Command::SelectModel{provider,model}=>apply_selection(app,&settings_store,&Command::SelectModel{provider,model}).map(|()|app.snapshot()),
                                Command::SetThinking{effort}=>app.set_thinking(effort.clone()).and_then(|()|{
                                    let revision=settings_store.snapshot(&app.config).map_err(AppError::Io)?.revision;
                                    let setting=app.config.default_models.as_ref().and_then(|defaults|defaults.routes().find(|(_,route)|app.config.provider==Some(route.provider)&&app.config.model_id()==route.model)).map(|(slot,route)|(format!("default_models.{slot}"),json!(route))).unwrap_or_else(||("reasoning_effort".into(),json!(effort)));
                                    let update=spore_protocol::settings::Update{revision,changes:std::collections::BTreeMap::from([setting])};
                                    settings_store.apply(&update).map_err(AppError::Io)?;
                                    Ok(app.snapshot())
                                }),
                                Command::Login{provider} if Application::login_starts_remotely(&provider)=>{
                                    let Ok(app)=state.take_idle() else {
                                        send(&out_tx,spore_protocol::error(Some(&request.id),-32000,LoopState::UNAVAILABLE)).await?;continue;
                                    };
                                    let cancel=CancellationToken::new();let task_cancel=cancel.clone();
                                    let task=tokio::spawn(guarded(app,None,move|app|Box::pin(async move{
                                        tokio::select!{
                                            () = task_cancel.cancelled() => Err(AppError::Config("login cancelled".into())),
                                            challenge = app.begin_login(&provider) => challenge,
                                        }
                                    })));
                                    state.authenticating = Some(Authenticating{task,cancel,id:Some(request.id),attempt:None,start:true});continue;
                                }
                                Command::Login{provider}=>{
                                    let result=app.begin_login(&provider).await;
                                    if result.is_ok(){state.login_id=Some(request.id.clone());}
                                    result
                                },
                                Command::LoginComplete{input}=>{
                                    let Ok(app)=state.take_idle() else {
                                        send(&out_tx,spore_protocol::error(Some(&request.id),-32000,LoopState::UNAVAILABLE)).await?;continue;
                                    };
                                    let cancel=CancellationToken::new();let task_cancel=cancel.clone();
                                    let task=tokio::spawn(guarded(app,None,move|app|Box::pin(async move{app.finish_login(input.expose(),task_cancel).await})));
                                    state.authenticating = Some(Authenticating{task,cancel,id:Some(request.id),attempt:None,start:false});continue;
                                }
                                _=>unreachable!(),
                            };
                            snapshot=app.snapshot();
                            if accounts_command && outcome.is_ok()
                                && let Ok(accounts)=app.list_accounts(None)
                            {
                                snapshot["accounts"]=serde_json::to_value(&accounts).unwrap_or_default();
                                sequence+=1;
                                send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::AccountsState{accounts}})).await?;
                            }
                            // A route change must reach the client, or the footer keeps
                            // showing the provider and model it saw at startup.
                            if route_command && outcome.is_ok() {
                                sequence+=1;
                                send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                            }
                            send(&out_tx,match outcome{Ok(value)=>result(&request.id,value),Err(error)=>spore_protocol::error(Some(&request.id),-32000,&error.to_string())}).await?;
                        }
                        Command::Btw{text,session}=>{
                            // A side question always runs on the detached side agent, so
                            // it is never held behind the turn that owns the session.
                            if state.side_running().is_some(){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"a side question is already running")).await?;continue;}
                            // A named session continues that detached conversation;
                            // an empty or omitted name starts a new one.
                            let continuing=session.as_deref().filter(|session|!session.is_empty());
                            if let Some(session)=continuing {
                                if snapshot["session"].as_str()==Some(session) {
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"the main session cannot be continued as a detached context")).await?;continue;
                                }
                                // Only an existing side journal with a persisted side
                                // exchange can be continued. The cached side application
                                // is already known to own this session.
                                if !state.side_matches(session) {
                                    let resumable=spore_harness::sessions::read_live_records(&state_dir,session)
                                        .is_ok_and(|records|records.iter().any(|record|matches!(record["type"].as_str(),Some("btw_message"|"btw_pending"))));
                                    if !resumable {
                                        send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"the detached context could not be resumed")).await?;continue;
                                    }
                                }
                            }
                            let mut app=match state.take_side(continuing).await {
                                Ok(app)=>app,
                                Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}
                            };
                            if continuing.is_none() {
                                // A new detached agent works from the caller's current
                                // context: its own session is seeded with the conversation
                                // so far, and the answer becomes the next page there.
                                let dir=snapshot["state_dir"].as_str().unwrap_or_default().to_owned();
                                let live=snapshot["session"].as_str().unwrap_or_default().to_owned();
                                let context=match display_records_for(state.application(),&dir,&live,&history_cache){
                                    Ok((records,_))=>records,
                                    Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&format!("the current context could not be read: {error}"))).await?;continue;}
                                };
                                let messages=match spore_harness::pages::restore(&context) {
                                    Ok(messages)=>messages,
                                    Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&format!("the current context could not be read: {error}"))).await?;continue;}
                                };
                                if let Err(error)=app.seed_context(&messages) {
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;
                                }
                            }
                            let side_session=app.session_id().to_owned();
                            let turn=app.next_turn_id();let cancel=CancellationToken::new();let task_cancel=cancel.clone();let tx=side_tx.clone();
                            send(&out_tx,result(&request.id,json!({"accepted":true,"turn_id":turn,"detached":true,"session":side_session}))).await?;
                            let events=tx.clone();let task=tokio::spawn(guarded(app,Some(events),move|app|Box::pin(async move{app.btw(&text,tx,task_cancel).await})));
                            state.set_side_running(Running{task,cancel,turn,started:Instant::now(),withdrawable:false,withdraw_prompt:false});
                        }
                        Command::Exec{command}=>{
                            if exec_tasks.len() >= 8 {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"at most eight exec commands can run at once")).await?;continue;
                            }
                            let id=format!("exec-{}",request.id);
                            let agent=exec_agent.clone();let cancel=exec_cancel.child_token();let tx=exec_tx.clone();
                            send(&out_tx,result(&request.id,json!({"accepted":true,"exec_id":id}))).await?;
                            exec_tasks.spawn(async move {
                                let _=spore_harness::exec::run(id,agent,&command,tx,cancel).await;
                            });
                        }
                        Command::Request{text}=>{
                            if state.running().is_some(){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"wait for the active turn before creating a request")).await?;continue;}
                            let Ok(app)=state.take_idle() else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,LoopState::UNAVAILABLE)).await?;continue;
                            };
                            history_cache.replace_from(&app);
                            let turn=app.next_turn_id();let cancel=CancellationToken::new();let task_cancel=cancel.clone();let tx=events_tx.clone();
                            send(&out_tx,result(&request.id,json!({"accepted":true,"turn_id":turn,"detached":true}))).await?;
                            let events=tx.clone();let task=tokio::spawn(guarded(app,Some(events),move|app|Box::pin(async move{app.request(&text,tx,task_cancel).await})));
                            state.set_running(Running{task,cancel,turn,started:Instant::now(),withdrawable:false,withdraw_prompt:false});
                        }
                        Command::Approve{..}=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"no pending approvals; select ACT only through trusted launch configuration")).await?,
                        Command::Shutdown=>{send(&out_tx,result(&request.id,json!({"shutdown":true}))).await?;break;}
                    }
                }
            }
        }
        Ok(())
    }.await;
    extensions.stop().await;
    api_proxy.stop().await;
    cleanup_stop.cancel();
    exec_cancel.cancel();
    exec_tasks.abort_all();
    while exec_tasks.join_next().await.is_some() {}
    let question_shutdown = questions.close().map_err(io::Error::other);
    // A requested stop must still happen when the client leaves early. Do it
    // before the environment and the jobs shut down.
    // Requests that were accepted still get their replies.
    for done in lookups.join_all().await {
        if let Lookup::Reply(frame) = done {
            let _ = send(&out_tx, frame).await;
        }
    }
    let shutdown = environment.shutdown().await.map_err(io::Error::other);
    let jobs_shutdown = match &job_handle {
        Some(jobs) => jobs.shutdown().await,
        None => Ok(()),
    };
    let cleanup = settle_all_tasks(&mut state, &mut events_rx, (&out_tx, &mut sequence)).await;
    reader.abort();
    // Enabled only by SPORE_UI_TIMING=1. Fixed names and numbers only.
    if let Some(report) = spore_policy::counters::report() {
        eprintln!("{report}");
    }
    let _ = reader.await;
    drop(out_tx);
    let written = stop_writer(writer).await?;
    outcome?;
    shutdown?;
    question_shutdown?;
    jobs_shutdown?;
    cleanup?;
    written?;
    Ok(restart)
}

#[cfg(test)]
mod read_only_guard_tests {
    use super::*;

    #[test]
    fn read_only_snapshot_accepts_only_boolean_true() {
        assert!(read_only_snapshot(&json!({"read_only_host":true})));
        assert!(!read_only_snapshot(&json!({"read_only_host":false})));
        assert!(!read_only_snapshot(&json!({"read_only_host":"true"})));
        assert!(!read_only_snapshot(&json!({})));
    }

    #[test]
    fn read_only_hosts_keep_settings_and_block_only_enabling_the_proxy() {
        use spore_protocol::api_proxy::Action;
        assert!(proxy_action_allowed(false, &Action::Enable));
        assert!(proxy_action_allowed(true, &Action::Status));
        assert!(proxy_action_allowed(true, &Action::Disable));
        assert!(!proxy_action_allowed(true, &Action::Enable));
    }
}

#[cfg(test)]
mod display_argument_tests {
    use super::*;

    #[test]
    fn forwarded_preview_carries_the_delegate_task_and_discovery_fields() {
        let forwarded = display_arguments(&json!({
            "action":"spawn",
            "task":"audit the parser",
            "query":"jobs",
            "load":"delegate",
            "secret":"must not be forwarded"
        }));
        assert_eq!(forwarded["action"], json!("spawn"));
        assert_eq!(forwarded["task"], json!("audit the parser"));
        assert_eq!(forwarded["query"], json!("jobs"));
        assert_eq!(forwarded["load"], json!("delegate"));
        assert!(forwarded.get("secret").is_none());
        let long = "x".repeat(40_000);
        let bounded = display_arguments(&json!({"action":"spawn","task":long}));
        assert_eq!(bounded["task"].as_str().unwrap().chars().count(), 32_768);
    }
}

#[cfg(test)]
mod withdraw_finish_tests {
    use super::*;
    use spore_harness::config::Config;
    use spore_models::{Reply, scripted::Step};

    #[tokio::test]
    async fn the_finished_event_path_withdraws_a_cancelled_prompt() {
        let root = tempfile::tempdir().unwrap();
        let script = root.path().join("script.json");
        let steps = vec![Step {
            reply: Reply {
                text: "must not appear".into(),
                ..Default::default()
            },
            delay_ms: 30_000,
            ..Default::default()
        }];
        std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
        let config = Config {
            workspace: root.path().join("work"),
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            script: Some(script),
            ..Default::default()
        };
        std::fs::create_dir_all(&config.workspace).unwrap();
        let state_dir = config.state_dir.clone();
        let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
            .await
            .unwrap();
        let (tx, mut rx) = mpsc::channel(32);
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let handle = tokio::spawn(async move {
            let result = app.prompt("forget me", tx, task_cancel).await;
            (app, result)
        });
        let prompt_id = loop {
            match rx.recv().await {
                Some(AgentEvent::PromptSaved { prompt_id, .. }) => break prompt_id,
                Some(_) => {}
                None => panic!("the prompt was not saved"),
            }
        };
        cancel.cancel();
        let (app, result) = handle.await.unwrap();
        assert!(result.is_err(), "the cancelled turn reported success");

        let mut cache = (app.snapshot(), HistoryCache::from_app(&app));
        let mut state = LoopState::new(app);
        let app = state.take_application().unwrap();
        let task = tokio::spawn(async move { (app, result) });
        state.set_running(Running {
            task,
            cancel: cancel.clone(),
            turn: "turn".into(),
            started: Instant::now(),
            withdrawable: true,
            withdraw_prompt: true,
        });
        let (events_tx, _events_rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let mut sequence = 0;
        finish_running_turn(
            &mut state,
            AgentEvent::Finished {
                text: String::new(),
                status: "cancelled".into(),
                prompt_id: Some(prompt_id),
                elapsed_ms: Some(1),
            },
            (&mut cache.0, &mut cache.1),
            &events_tx,
            (&out_tx, &mut sequence),
        )
        .await
        .unwrap();

        let mut events = Vec::new();
        while let Ok(frame) = out_rx.try_recv() {
            events.push(
                frame.value["params"]["event"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            );
        }
        assert!(
            events.iter().any(|event| event == "prompt_withdrawn"),
            "the finished event path did not publish the withdrawal: {events:?}"
        );
        let session = state.application().unwrap().session_id().to_owned();
        let records = spore_harness::sessions::read_live_records(&state_dir, &session).unwrap();
        assert!(
            records
                .iter()
                .any(|record| record["type"] == "prompt_withdrawn"),
            "{records:?}"
        );
        assert!(spore_harness::pages::restore(&records).unwrap().is_empty());
    }
}

#[cfg(test)]
mod prompt_withdraw_window_tests {
    use super::*;

    #[test]
    fn the_window_includes_five_seconds_and_excludes_the_next_nanosecond() {
        let started = Instant::now();
        assert!(inside_prompt_withdraw_window(started, started));
        assert!(inside_prompt_withdraw_window(
            started,
            started + PROMPT_WITHDRAW_WINDOW
        ));
        assert!(!inside_prompt_withdraw_window(
            started,
            started + PROMPT_WITHDRAW_WINDOW + Duration::from_nanos(1)
        ));
    }
}

#[cfg(test)]
mod trim_tests {
    use super::*;

    async fn idle_state() -> (tempfile::TempDir, LoopState) {
        let root = tempfile::tempdir().unwrap();
        let app = Application::open(
            Config {
                workspace: root.path().into(),
                state_dir: root.path().join("state"),
                backend: "none".into(),
                delegation_enabled: false,
                ..Default::default()
            },
            std::env::current_exe().unwrap(),
            None,
        )
        .await
        .unwrap();
        let state = LoopState::new(app);
        (root, state)
    }

    #[tokio::test]
    async fn ten_reads_start_at_most_one_trim() {
        let (_root, state) = idle_state().await;
        assert_eq!(
            state
                .trim_clock()
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        for _ in 0..10 {
            state.trim_after_read();
        }
        // The window admits one trim, so the clock holds one time.
        assert!(
            state
                .trim_clock()
                .load(std::sync::atomic::Ordering::Relaxed)
                > 0
        );
        let first = state
            .trim_clock()
            .load(std::sync::atomic::Ordering::Relaxed);
        for _ in 0..10 {
            state.trim_after_read();
        }
        assert_eq!(
            state
                .trim_clock()
                .load(std::sync::atomic::Ordering::Relaxed),
            first,
            "a second trim ran inside the window"
        );
    }

    #[tokio::test]
    async fn no_trim_starts_while_a_turn_runs() {
        let (_root, mut state) = idle_state().await;
        let app = state.take_application().unwrap();
        let turn = app.next_turn_id();
        let cancel = CancellationToken::new();
        let task = tokio::spawn(async move { (app, Ok::<String, AppError>(String::new())) });
        state.set_running(Running {
            task,
            cancel,
            turn,
            started: Instant::now(),
            withdrawable: false,
            withdraw_prompt: false,
        });
        state.trim_after_read();
        assert_eq!(
            state
                .trim_clock()
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "a trim ran while a turn owned the application"
        );
        if let Some(running) = state.running.take() {
            running.task.abort();
        }
    }
}

#[cfg(test)]
mod deferred_selection_tests {
    use super::*;

    #[tokio::test]
    async fn a_record_level_checkpoint_waits_for_complete_display_records() {
        let root = tempfile::tempdir().unwrap();
        let app = Application::open(
            Config {
                workspace: root.path().into(),
                state_dir: root.path().join("state"),
                backend: "none".into(),
                delegation_enabled: false,
                ..Default::default()
            },
            std::env::current_exe().unwrap(),
            None,
        )
        .await
        .unwrap();
        let mut state = LoopState::new(app);
        let original = spore_models::Message::user("original instructions");
        let records = vec![
            json!({"type":"message","message":original}),
            json!({"type":"message","message":spore_models::Message::assistant_text("confirmed progress")}),
        ];
        let mut cache = HistoryCache::new(&records);
        let mut snapshot = json!({});
        let mut event = AgentEvent::ContextCommitted {
            through: 0,
            active_from: 20,
            summary: "summary".into(),
            preserved_users: Some(vec![original.clone()]),
        };
        track_agent_event(&mut event, &state, &mut snapshot, &mut cache);
        // The checkpoint points past the confirmed journal, so the cache takes
        // only its page effect. The owner refreshes it when the turn returns.
        assert_eq!(cache.len(), records.len());
        assert_eq!(snapshot["archived_through"], 0);
        if let AgentEvent::ContextCommitted { active_from, .. } = &mut event {
            *active_from = 2;
        }
        track_agent_event(&mut event, &state, &mut snapshot, &mut cache);
        assert_eq!(cache.len(), records.len() + 1);
        assert_eq!(cache.pages()[0].archived, Some(false));
        state.application_mut().unwrap().shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn saved_pin_is_applied_and_journaled_before_the_deferred_restart() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("work");
        std::fs::create_dir(&workspace).unwrap();
        let app = Application::open(
            spore_harness::config::Config {
                workspace,
                state_dir: root.path().join("state"),
                backend: "none".into(),
                delegation_enabled: false,
                ..Default::default()
            },
            std::env::current_exe().unwrap(),
            None,
        )
        .await
        .unwrap();
        let mut control = api_proxy::control::Control::new(&app.config);
        let store =
            spore_harness::settings_store::Store::new(app.config.state_dir.join("settings.json"));
        let mut snapshot = app.snapshot();
        let update = spore_protocol::settings::Update {
            revision: 0,
            changes: std::collections::BTreeMap::from([(
                "pinned_model".into(),
                json!("opencode-go/hy4-flash"),
            )]),
        };
        store.apply(&update).unwrap();
        let mut pending = None;
        let mut restart = None;
        defer_saved_settings(&mut pending, &mut restart, &update);
        assert!(
            restart
                .as_ref()
                .unwrap()
                .iter()
                .any(|key| key == "pinned_model")
        );
        let mut state = LoopState::new(app);
        let (tx, mut rx) = mpsc::channel(1);
        let mut sequence = 0;
        apply_pending_pin(
            &mut state,
            &mut pending,
            (&mut control, &store),
            &mut snapshot,
            &tx,
            &mut sequence,
        )
        .await
        .unwrap();
        assert!(pending.is_none());
        assert_eq!(snapshot["provider"], "opencode-go");
        assert_eq!(snapshot["model"], "hy4-flash");
        assert_eq!(rx.recv().await.unwrap().value["params"]["event"], "state");
        let app = state.application_mut().unwrap();
        let record = app
            .display_records()
            .iter()
            .rev()
            .find(|record| record["type"] == "model")
            .unwrap();
        assert_eq!(record["model"], "hy4-flash");
        assert_eq!(record["pinned"], true);
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn pending_model_selection_changes_and_persists_only_when_applied() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("work");
        std::fs::create_dir(&workspace).unwrap();
        let mut app = Application::open(
            spore_harness::config::Config {
                workspace,
                state_dir: root.path().join("state"),
                backend: "none".into(),
                delegation_enabled: false,
                ..Default::default()
            },
            std::env::current_exe().unwrap(),
            None,
        )
        .await
        .unwrap();
        let before = app.snapshot();
        assert!(app.config.pinned_model.is_none());
        let settings =
            spore_harness::settings_store::Store::new(app.config.state_dir.join("settings.json"));
        let config_path = spore_harness::state::config_path(&app.config.state_dir);
        let mut pending = std::collections::VecDeque::from([Command::SelectModel {
            provider: "openai".into(),
            model: "gpt-4.1".into(),
        }]);
        assert_eq!(app.snapshot()["model"], before["model"]);
        assert_ne!(
            spore_harness::config::Config::load(&config_path)
                .unwrap()
                .model
                .as_deref(),
            Some("gpt-4.1")
        );
        apply_pending_selections(&mut app, &settings, &mut pending).unwrap();
        assert!(pending.is_empty());
        assert_eq!(app.snapshot()["model"], "gpt-4.1");
        let saved = spore_harness::config::Config::load(&config_path).unwrap();
        assert_ne!(saved.model.as_deref(), Some("gpt-4.1"));
        assert!(saved.pinned_model.is_none());
        assert_eq!(
            app.config.pinned_model.as_ref().unwrap().label(),
            "openai/gpt-4.1"
        );
        apply_pending_selections(&mut app, &settings, &mut pending).unwrap();
        assert_eq!(app.snapshot()["model"], "gpt-4.1");
        app.shutdown().await.unwrap();
    }
}

#[cfg(test)]
mod usage_mapping_tests {
    use super::*;

    #[tokio::test]
    async fn usage_events_forward_all_four_token_counts() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut sequence = 0;
        forward(
            &tx,
            AgentEvent::Usage(spore_models::Usage {
                input_tokens: 10,
                output_tokens: 2,
                cache_read_tokens: 7,
                cache_write_tokens: 5,
            }),
            "turn-1",
            &mut sequence,
        )
        .await
        .unwrap();
        let value = rx.recv().await.unwrap().value;
        assert_eq!(value["params"]["event"], "usage");
        assert_eq!(value["params"]["turn_id"], "turn-1");
        assert_eq!(value["params"]["data"]["input_tokens"], 10);
        assert_eq!(value["params"]["data"]["output_tokens"], 2);
        assert_eq!(value["params"]["data"]["cache_read_tokens"], 7);
        assert_eq!(value["params"]["data"]["cache_write_tokens"], 5);
    }

    #[tokio::test]
    async fn compaction_activity_keeps_the_turn_identity() {
        let (tx, mut rx) = mpsc::channel(2);
        let mut sequence = 0;
        for active in [true, false] {
            forward(
                &tx,
                AgentEvent::ContextCompaction {
                    active,
                    stage: None,
                },
                "turn-1",
                &mut sequence,
            )
            .await
            .unwrap();
            let value = rx.recv().await.unwrap().value;
            assert_eq!(value["params"]["event"], "context_compaction");
            assert_eq!(value["params"]["turn_id"], "turn-1");
            assert_eq!(value["params"]["data"]["active"], active);
        }
        assert_eq!(sequence, 2);
    }

    #[tokio::test]
    async fn compacted_context_size_is_forwarded_as_a_session_scoped_estimate() {
        let event = AgentEvent::ContextSize { tokens: 3_000 };
        assert!(session_scoped(&event));
        let (tx, mut rx) = mpsc::channel(1);
        let mut sequence = 0;
        forward(&tx, event, "main", &mut sequence).await.unwrap();
        let value = rx.recv().await.unwrap().value;
        assert_eq!(value["params"]["event"], "context_size");
        assert_eq!(value["params"]["turn_id"], "main");
        assert_eq!(value["params"]["data"]["tokens"], 3_000);
        assert_eq!(value["params"]["data"]["estimated"], true);
    }

    #[tokio::test]
    async fn native_tool_timing_keeps_zero_and_positive_measurements_on_the_wire() {
        for name in ["read", "edit", "write", "service"] {
            for duration_ms in [0, 23] {
                let (tx, mut rx) = mpsc::channel(1);
                let mut sequence = 0;
                forward(
                    &tx,
                    AgentEvent::ToolTiming {
                        id: "native".into(),
                        name: name.into(),
                        duration_ms,
                    },
                    "turn-1",
                    &mut sequence,
                )
                .await
                .unwrap();
                let value = rx.recv().await.unwrap().value;
                assert_eq!(value["params"]["event"], "tool_timing");
                assert_eq!(value["params"]["turn_id"], "turn-1");
                assert_eq!(value["params"]["data"]["id"], "native");
                assert_eq!(value["params"]["data"]["name"], name);
                assert_eq!(value["params"]["data"]["duration_ms"], duration_ms);
            }
        }
    }

    #[tokio::test]
    async fn verification_evidence_forwards_hashes_and_metadata_only() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut sequence = 0;
        forward(
            &tx,
            AgentEvent::VerificationEvidence {
                id: "check-1".into(),
                tool: "bash".into(),
                command_sha256: "a".repeat(64),
                state_sha256: Some("b".repeat(64)),
                status: "passed".into(),
                coverage: vec!["command".into()],
                coverage_complete: true,
                applicability: "current".into(),
                prior_applicable: true,
                prior_status: Some("passed".into()),
                invalidated_by: None,
                reason: None,
            },
            "turn-1",
            &mut sequence,
        )
        .await
        .unwrap();
        let value = rx.recv().await.unwrap().value;
        assert_eq!(value["params"]["event"], "verification_evidence");
        assert_eq!(value["params"]["turn_id"], "turn-1");
        let data = &value["params"]["data"];
        assert_eq!(data["id"], "check-1");
        assert_eq!(data["command_sha256"], "a".repeat(64));
        assert_eq!(data["state_sha256"], "b".repeat(64));
        assert_eq!(data["status"], "passed");
        assert_eq!(data["coverage"], json!(["command"]));
        assert_eq!(data["coverage_complete"], true);
        assert_eq!(data["applicability"], "current");
        assert_eq!(data["prior_applicable"], true);
        assert_eq!(data["prior_status"], "passed");
    }

    #[tokio::test]
    async fn request_composition_forwards_numeric_metadata_without_request_text() {
        let (tx, mut rx) = mpsc::channel(1);
        forward(
            &tx,
            AgentEvent::RequestComposition {
                request_id: 1,
                purpose: "compaction".into(),
                attempt: 2,
                sizes: std::collections::BTreeMap::from([("system_prompt_chars".into(), 23)]),
                input_tokens: Some(12),
            },
            "turn",
            &mut 0,
        )
        .await
        .unwrap();
        let value = rx.recv().await.unwrap().value;
        assert_eq!(value["params"]["event"], "request_composition");
        assert_eq!(value["params"]["turn_id"], "turn");
        assert_eq!(
            value["params"]["data"],
            json!({"request_id":1,"purpose":"compaction","attempt":2,"sizes":{"system_prompt_chars":23},"input_tokens":12})
        );
    }

    #[tokio::test]
    async fn request_timing_events_forward_native_measurements() {
        let (tx, mut rx) = mpsc::channel(6);
        let mut sequence = 0;
        for event in [
            AgentEvent::RequestStarted {
                request_id: 7,
                purpose: "main".into(),
                prompt_sha256: Some("prompt-hash".into()),
                tool_schema_sha256: Some("schema-hash".into()),
                profile: Some("minimal".into()),
                agent_backend: Some("spore-slim".into()),
            },
            AgentEvent::RequestSent {
                request_id: 7,
                elapsed_ms: 3,
            },
            AgentEvent::RequestHeaders {
                request_id: 7,
                status: 200,
                retries: 0,
                headers: std::collections::BTreeMap::from([(
                    "x-request-id".into(),
                    "req-7".into(),
                )]),
            },
            AgentEvent::RequestFirstResponse {
                request_id: 7,
                elapsed_ms: 12,
            },
            AgentEvent::RequestFinished {
                request_id: 7,
                elapsed_ms: 40,
                first_response_ms: Some(12),
                outcome: "completed".into(),
            },
        ] {
            forward(&tx, event, "turn-1", &mut sequence).await.unwrap();
        }
        let started = rx.recv().await.unwrap().value;
        assert_eq!(started["params"]["event"], "request_started");
        assert_eq!(started["params"]["data"]["request_id"], 7);
        assert_eq!(started["params"]["data"]["purpose"], "main");
        assert_eq!(started["params"]["data"]["prompt_sha256"], "prompt-hash");
        assert_eq!(
            started["params"]["data"]["tool_schema_sha256"],
            "schema-hash"
        );
        assert_eq!(started["params"]["data"]["profile"], "minimal");
        assert_eq!(started["params"]["data"]["agent_backend"], "spore-slim");
        let sent = rx.recv().await.unwrap().value;
        assert_eq!(sent["params"]["event"], "request_sent");
        assert_eq!(sent["params"]["data"]["elapsed_ms"], 3);
        let headers = rx.recv().await.unwrap().value;
        assert_eq!(headers["params"]["event"], "request_headers");
        assert_eq!(headers["params"]["data"]["status"], 200);
        assert_eq!(headers["params"]["data"]["retries"], 0);
        assert_eq!(
            headers["params"]["data"]["headers"]["x-request-id"],
            "req-7"
        );
        let first = rx.recv().await.unwrap().value;
        assert_eq!(first["params"]["event"], "request_first_response");
        assert_eq!(first["params"]["data"]["elapsed_ms"], 12);
        let finished = rx.recv().await.unwrap().value;
        assert_eq!(finished["params"]["event"], "request_finished");
        assert_eq!(finished["params"]["data"]["elapsed_ms"], 40);
        assert_eq!(finished["params"]["data"]["first_response_ms"], 12);
        assert_eq!(finished["params"]["data"]["outcome"], "completed");
    }

    #[tokio::test]
    async fn tool_started_forwards_only_allowlisted_diagnostic_fields() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut sequence = 0;
        forward(
            &tx,
            AgentEvent::ToolStarted {
                id: "call-1".into(),
                name: "jobs".into(),
                arguments: json!({
                    "action":"wait",
                    "session":"session",
                    "id":"build1",
                    "command":"secret command",
                    "timeout_ms":600000,
                    "wait_ms":30000,
                    "token":"must-not-forward",
                    "path":"src/main.rs"
                }),
            },
            "turn-1",
            &mut sequence,
        )
        .await
        .unwrap();
        let value = rx.recv().await.unwrap().value;
        let arguments = &value["params"]["data"]["arguments"];
        assert_eq!(arguments["action"], "wait");
        assert_eq!(arguments["session"], "session");
        assert_eq!(arguments["id"], "build1");
        assert_eq!(arguments["timeout_ms"], 600_000);
        assert_eq!(arguments["wait_ms"], 30_000);
        assert_eq!(arguments["command"], "secret command");
        assert_eq!(arguments["path"], "src/main.rs");
        assert!(arguments.get("token").is_none());
    }

    #[tokio::test]
    async fn tool_started_forwards_requested_read_ranges_without_defaults() {
        for (requested, expected_offset, expected_limit) in [
            (json!({"offset":715,"limit":31}), json!(715), json!(31)),
            (json!({"offset":1,"limit":2000}), json!(1), json!(2000)),
            (json!({"offset":0,"limit":0}), json!(0), json!(0)),
            (
                json!({"offset":u64::MAX,"limit":u64::MAX}),
                json!(u64::MAX),
                json!(u64::MAX),
            ),
            (json!({"offset":20}), json!(20), Value::Null),
            (json!({"limit":50}), Value::Null, json!(50)),
            (json!({}), Value::Null, Value::Null),
            (
                json!({"offset":null,"limit":null}),
                Value::Null,
                Value::Null,
            ),
            (json!({"offset":-1,"limit":1.5}), Value::Null, Value::Null),
            (
                json!({"offset":"715","limit":true}),
                Value::Null,
                Value::Null,
            ),
            (json!({"offset":[],"limit":{}}), Value::Null, Value::Null),
        ] {
            let (tx, mut rx) = mpsc::channel(1);
            let mut sequence = 0;
            let mut arguments = requested;
            arguments["path"] = json!("src/main.rs");
            arguments["token"] = json!("must-not-forward");
            let original = arguments.clone();
            forward(
                &tx,
                AgentEvent::ToolStarted {
                    id: "read-1".into(),
                    name: "read".into(),
                    arguments: arguments.clone(),
                },
                "turn-1",
                &mut sequence,
            )
            .await
            .unwrap();
            let value = rx.recv().await.unwrap().value;
            assert_eq!(value["params"]["event"], "tool_started");
            let forwarded = &value["params"]["data"]["arguments"];
            assert_eq!(forwarded["offset"], expected_offset, "{original}");
            assert_eq!(forwarded["limit"], expected_limit, "{original}");
            assert_eq!(forwarded["path"], "src/main.rs");
            assert!(forwarded.get("token").is_none());
            assert_eq!(arguments, original);
        }
    }

    #[tokio::test]
    async fn tool_started_forwards_bounded_write_and_edit_previews() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut sequence = 0;
        forward(
            &tx,
            AgentEvent::ToolStarted {
                id: "call-2".into(),
                name: "edit".into(),
                arguments: json!({
                    "content": "x".repeat(40_000),
                    "old_text": "before",
                    "new_text": "after",
                    "edits": [
                        {"old_text": "one", "new_text": "two"},
                        {"old_text": 17, "new_text": "ignored"},
                        {"old_text": "three", "new_text": "four"},
                        {"new_text": "missing old"}
                    ],
                    "secret": "must-not-forward",
                    "unrelated": {"nested": true}
                }),
            },
            "turn-1",
            &mut sequence,
        )
        .await
        .unwrap();
        let value = rx.recv().await.unwrap().value;
        let arguments = &value["params"]["data"]["arguments"];
        let content = arguments["content"].as_str().expect("content");
        assert_eq!(content.chars().count(), 32_768);
        assert!(content.chars().all(|c| c == 'x'));
        assert_eq!(arguments["old_text"], "before");
        assert_eq!(arguments["new_text"], "after");
        assert_eq!(
            arguments["edits"],
            json!([
                {"old_text": "one", "new_text": "two"},
                {"old_text": "three", "new_text": "four"}
            ])
        );
        assert!(arguments.get("secret").is_none());
        assert!(arguments.get("unrelated").is_none());
    }

    #[tokio::test]
    async fn tool_started_bounds_edit_previews_and_omits_empty_edits() {
        let (tx, mut rx) = mpsc::channel(3);
        let mut sequence = 0;
        let edits: Vec<Value> = (0..100)
            .map(|_| json!({"old_text": "o".repeat(8192), "new_text": "n".repeat(8192)}))
            .collect();
        forward(
            &tx,
            AgentEvent::ToolStarted {
                id: "call-3".into(),
                name: "edit".into(),
                arguments: json!({"edits": edits}),
            },
            "turn-1",
            &mut sequence,
        )
        .await
        .unwrap();
        let value = rx.recv().await.unwrap().value;
        let forwarded = value["params"]["data"]["arguments"]["edits"]
            .as_array()
            .expect("edits");
        assert_eq!(forwarded.len(), 2);
        let total: usize = forwarded
            .iter()
            .map(|edit| {
                let old_text = edit["old_text"].as_str().expect("old text");
                let new_text = edit["new_text"].as_str().expect("new text");
                assert!(old_text.chars().count() <= 8192);
                assert!(new_text.chars().count() <= 8192);
                old_text.chars().count() + new_text.chars().count()
            })
            .sum();
        assert_eq!(total, 32_768);

        forward(
            &tx,
            AgentEvent::ToolStarted {
                id: "call-4".into(),
                name: "edit".into(),
                arguments: json!({
                    "edits": (0..100).map(|_| json!({"old_text": "o", "new_text": "n"})).collect::<Vec<_>>()
                }),
            },
            "turn-1",
            &mut sequence,
        )
        .await
        .unwrap();
        let value = rx.recv().await.unwrap().value;
        assert_eq!(
            value["params"]["data"]["arguments"]["edits"]
                .as_array()
                .expect("edits")
                .len(),
            64
        );

        forward(
            &tx,
            AgentEvent::ToolStarted {
                id: "call-5".into(),
                name: "edit".into(),
                arguments: json!({"edits": [{"old_text": 1, "new_text": 2}, "invalid"]}),
            },
            "turn-1",
            &mut sequence,
        )
        .await
        .unwrap();
        let value = rx.recv().await.unwrap().value;
        assert!(value["params"]["data"]["arguments"].get("edits").is_none());
    }

    #[test]
    fn a_confirmed_prompt_opens_one_page_in_the_cache() {
        // The cache follows the journal one confirmed record at a time. Its page
        // list must equal a full page index over the same records.
        let header = json!({"type":"session","workspace":"/work","page_context_version":1});
        let one = json!({"type":"message","message":{"role":"user","text":"one"}});
        let two = json!({"type":"message","message":{"role":"user","text":"two"}});
        let favorite = json!({"type":"page_favorite","prompt_id":2,"favorite":true});
        // `through` must name the last prompt before the retained suffix, and
        // `preserved_users` must hold the literal user message it keeps.
        let checkpoint = json!({"type":"context_checkpoint","through":2,"active_from":3,
            "summary":"s","preserved_users":[{"role":"user","text":"one"}]});
        let mut cache = HistoryCache::new(std::slice::from_ref(&header));
        assert_eq!(cache.len(), 1);
        assert!(cache.pages().is_empty());
        cache.add_prompt(2, Some(false));
        cache.add_prompt(3, Some(true));
        cache.add_favorite(2, true);
        cache.add_checkpoint(2);
        assert_eq!(cache.len(), 5);
        let records = vec![
            header.clone(),
            one.clone(),
            two.clone(),
            favorite.clone(),
            checkpoint.clone(),
        ];
        let full = spore_harness::pages::index(&records);
        assert_eq!(cache.len(), records.len());
        assert_eq!(cache.pages(), full.as_slice());
        assert_eq!(cache.pages()[0].archived, Some(true));
        assert_eq!(cache.pages()[1].archived, Some(false));
        assert!(cache.pages()[0].favorite);
        assert!(!cache.pages()[1].favorite);

        // A fresh cache built from the same records agrees.
        assert_eq!(HistoryCache::new(&records).pages(), full.as_slice());
    }
}

#[cfg(test)]
mod auto_continue_tests {
    use super::*;

    fn continued(accounts: &[&str]) -> Vec<String> {
        accounts
            .iter()
            .map(|account| (*account).to_string())
            .collect()
    }

    #[test]
    fn only_a_quota_failure_that_moved_accounts_continues() {
        let none: &[String] = &[];
        assert!(auto_continue_account_changed(
            true,
            true,
            Some("one"),
            Some("two"),
            none
        ));
        // The same account, an unknown previous account, or no change never continues.
        assert!(!auto_continue_account_changed(
            true,
            true,
            Some("one"),
            Some("one"),
            none
        ));
        assert!(!auto_continue_account_changed(
            true,
            true,
            None,
            Some("two"),
            none
        ));
        assert!(!auto_continue_account_changed(
            true,
            true,
            Some("one"),
            None,
            none
        ));
        // An ordinary failure and the disabled setting stay put.
        assert!(!auto_continue_account_changed(
            false,
            true,
            Some("one"),
            Some("two"),
            none
        ));
        assert!(!auto_continue_account_changed(
            true,
            false,
            Some("one"),
            Some("two"),
            none
        ));
    }

    #[test]
    fn every_quota_move_in_the_chain_continues() {
        let none: &[String] = &[];
        assert!(auto_continue_account_changed(
            true,
            true,
            Some("primary"),
            Some("secondary"),
            none
        ));
        // The secondary account runs out later in the same prompt and the chain
        // still continues, which the single boolean used to block.
        let used = continued(&["secondary"]);
        assert!(auto_continue_account_changed(
            true,
            true,
            Some("secondary"),
            Some("tertiary"),
            &used
        ));
        let used = continued(&["secondary", "tertiary"]);
        assert!(auto_continue_account_changed(
            true,
            true,
            Some("tertiary"),
            Some("quaternary"),
            &used
        ));
    }

    #[test]
    fn a_chain_that_revisits_an_account_stops() {
        let used = continued(&["secondary", "tertiary"]);
        assert!(!auto_continue_account_changed(
            true,
            true,
            Some("tertiary"),
            Some("secondary"),
            &used
        ));
        assert!(!auto_continue_account_changed(
            true,
            true,
            Some("tertiary"),
            Some("tertiary"),
            &used
        ));
    }
}

#[cfg(test)]
mod goal_markers {
    use super::*;

    #[test]
    fn pause_requires_a_final_marker_with_a_reason() {
        for text in [
            "Example: GOAL_PAUSED: not a request",
            "GOAL_PAUSED: example\nContinue working.",
            "GOAL_PAUSED:",
            "```text\nGOAL_PAUSED: example\n```",
        ] {
            let root = tempfile::tempdir().unwrap();
            let goals = spore_harness::goals::Goals::new(root.path().to_path_buf());
            goals.start("finish", Default::default(), None).unwrap();
            assert!(matches!(
                goal_step(&goals, text, "completed", 0).unwrap(),
                Some(GoalStep::Continue(_))
            ));
        }
        assert!(continuation_prompt("finish").contains("GOAL_PAUSED: <reason>"));
    }

    #[test]
    fn a_requested_pause_accounts_for_tokens_and_keeps_budget_limits() {
        for tokens in [10, spore_harness::goals::Budget::default().max_tokens] {
            let root = tempfile::tempdir().unwrap();
            let goals = spore_harness::goals::Goals::new(root.path().to_path_buf());
            goals.start("finish", Default::default(), None).unwrap();
            let step = goal_step(
                &goals,
                "Summary.\nGOAL_PAUSED: requested",
                "completed",
                tokens,
            )
            .unwrap();
            let goal = goals.load().unwrap().unwrap();
            assert_eq!(goal.tokens, tokens);
            assert_eq!(goal.turns, 1);
            if tokens == 10 {
                assert!(matches!(step, Some(GoalStep::Pause(_))));
            } else {
                assert!(matches!(step, Some(GoalStep::Budget(_))));
            }
        }
    }

    #[test]
    fn a_long_blocker_reason_stops_the_goal_instead_of_looping() {
        let root = tempfile::tempdir().unwrap();
        let goals = spore_harness::goals::Goals::new(root.path().to_path_buf());
        goals.start("finish", Default::default(), None).unwrap();
        let reason = "é".repeat(300);
        let text = format!("stuck\nGOAL_BLOCKED: {reason}");
        let step = goal_reported_step(&goals, &text).unwrap();
        assert!(matches!(step, Some(GoalStep::Blocked(shown)) if shown.len() <= 200));
        let goal = goals.load().unwrap().unwrap();
        assert_eq!(goal.status, spore_harness::goals::Status::Stopped);
    }

    #[test]
    fn continuation_distinguishes_context_pressure_from_a_real_blocker() {
        let prompt = continuation_prompt("review every file");
        for requirement in [
            "Context-window pressure, a large scope, and unfinished coverage are not blockers",
            "durable checkpoint",
            "host compacts context automatically",
            "No model-callable compaction tool is required",
            "Resume from the checkpoint after compaction",
            "cumulative goal token budget",
            "actual compaction failure with its observed error",
            "A blocked subtask does not block independent work",
            "Record its blocker and continue other authorized steps",
            "only when no further authorized progress is possible",
            "If work remains and nothing blocks it, emit neither marker",
        ] {
            assert!(prompt.contains(requirement), "{requirement}");
        }
    }

    #[test]
    fn only_a_terminal_marker_line_counts() {
        assert_eq!(
            goal_marker("work done\nGOAL_COMPLETE: item one"),
            Some((true, "item one".into()))
        );
        assert_eq!(
            goal_marker("  GOAL_BLOCKED: no credentials  "),
            Some((false, "no credentials".into()))
        );
        // Prose that merely quotes the contract is not a marker.
        assert_eq!(goal_marker("End with `GOAL_COMPLETE: x` when done"), None);
        assert_eq!(goal_marker("still working"), None);
        for text in [
            "GOAL_COMPLETE: example\nmore work remains",
            "GOAL_BLOCKED: example\ncontinuing another task",
            "```text\nGOAL_COMPLETE: example\n```",
            "```\nGOAL_BLOCKED: example",
            "~~~text\nGOAL_COMPLETE: example",
            "````text\n```\nGOAL_COMPLETE: example",
            "> GOAL_COMPLETE: example",
            "`GOAL_COMPLETE: example`",
            "",
            " \n",
            "GOAL_COMPLETE",
            "GOAL_BLOCK",
            "GOAL_COMPLETE:",
        ] {
            assert!(
                goal_marker(text).is_none_or(|(_, reason)| reason.is_empty()),
                "{text:?}"
            );
        }
        for (text, expected) in [
            ("GOAL_COMPLETE: done\n\n", (true, "done")),
            (
                "GOAL_BLOCKED: missing access\n \n",
                (false, "missing access"),
            ),
            (
                "```example\nGOAL_COMPLETE: example\n```\nGOAL_COMPLETE: actual",
                (true, "actual"),
            ),
            ("~~~\nexample\n~~~\nGOAL_BLOCKED: actual", (false, "actual")),
        ] {
            assert_eq!(
                goal_marker(text),
                Some((expected.0, expected.1.into())),
                "{text:?}"
            );
        }
    }

    #[test]
    fn pause_markers_follow_the_same_terminal_line_contract() {
        for (text, paused) in [
            ("work\nGOAL_PAUSED: user request\n\n", true),
            ("```\nGOAL_PAUSED: example", false),
            ("~~~text\nGOAL_PAUSED: example\n~~~", false),
            ("GOAL_PAUSED: example\nmore prose", false),
            ("GOAL_PAUSED:", false),
        ] {
            let root = tempfile::tempdir().unwrap();
            let goals = spore_harness::goals::Goals::new(root.path().to_path_buf());
            goals.start("test goal", Default::default(), None).unwrap();
            let step = goal_step(&goals, text, "completed", 1).unwrap();
            if paused {
                assert_eq!(
                    step,
                    Some(GoalStep::Pause("user-requested pause: user request".into()))
                );
            } else {
                assert!(
                    matches!(step, Some(GoalStep::Continue(_))),
                    "{text:?}: {step:?}"
                );
            }
        }
    }

    #[test]
    fn every_builtin_continues_after_a_nonterminal_subtask_blocker() {
        let root = tempfile::tempdir().unwrap();
        let templates = spore_harness::goals::GoalTemplates::new(root.path().to_path_buf());
        for template in templates.list().unwrap() {
            let goals =
                spore_harness::goals::Goals::for_session(root.path().to_path_buf(), &template.name)
                    .unwrap();
            goals
                .start(&template.objective, template.budget, None)
                .unwrap();
            let step = goal_step(
                &goals,
                "One subtask needs credentials. Recorded its blocker and continued independent work.",
                "completed",
                10,
            )
            .unwrap();
            assert!(
                matches!(step, Some(GoalStep::Continue(_))),
                "{}",
                template.name
            );
            let goal = goals.load().unwrap().unwrap();
            assert_eq!(goal.status, spore_harness::goals::Status::Active);
            assert_eq!((goal.turns, goal.tokens), (1, 10));
        }
    }

    #[test]
    fn an_active_goal_continues_until_it_reports_an_outcome() {
        let root = tempfile::tempdir().unwrap();
        let goals = spore_harness::goals::Goals::new(root.path().to_path_buf());
        goals
            .start("finish the item", Default::default(), None)
            .unwrap();

        let step = goal_step(&goals, "halfway there", "completed", 10).unwrap();
        assert!(
            matches!(step, Some(GoalStep::Continue(prompt)) if prompt.contains("finish the item"))
        );
        assert_eq!(goals.load().unwrap().unwrap().turns, 1);

        // A failed turn does not loop the goal on the same failure.
        let step = goal_step(&goals, "provider died", "failed", 0).unwrap();
        assert_eq!(step, Some(GoalStep::Pause("failed".into())));
        assert_eq!(
            goals.load().unwrap().unwrap().status,
            spore_harness::goals::Status::Paused
        );

        goals.resume().unwrap();
        let step = goal_step(
            &goals,
            "all done\nGOAL_COMPLETE: item finished",
            "completed",
            5,
        )
        .unwrap();
        assert_eq!(step, Some(GoalStep::Complete("item finished".into())));
        let goal = goals.load().unwrap().unwrap();
        assert_eq!(goal.status, spore_harness::goals::Status::Completed);
        assert_eq!(goal.outputs, vec!["item finished".to_string()]);

        // A marker in a later turn does not reopen or overwrite a settled goal.
        assert_eq!(
            goal_reported_step(&goals, "GOAL_BLOCKED: too late").unwrap(),
            None
        );
        assert_eq!(
            goals.load().unwrap().unwrap().status,
            spore_harness::goals::Status::Completed
        );
    }
}

#[cfg(test)]
mod route_identity {
    use super::*;

    #[test]
    fn any_change_of_provider_model_or_role_is_a_route_change() {
        let base = json!({"provider":"codex","model":"gpt-6.1-sol","route_role":"primary"});
        assert!(!route_changed(&base, &base.clone()));
        for changed in [
            json!({"provider":"claude","model":"gpt-6.1-sol","route_role":"primary"}),
            json!({"provider":"codex","model":"claude-sonnet-5-5","route_role":"primary"}),
            json!({"provider":"codex","model":"gpt-6.1-sol","route_role":"secondary"}),
        ] {
            assert!(route_changed(&base, &changed), "{changed}");
        }
    }
}

#[cfg(test)]
mod panic_barrier {
    use super::*;

    #[tokio::test]
    async fn a_panicking_task_returns_its_state_and_one_failure_event() {
        let (tx, mut rx) = mpsc::channel(4);
        let (state, result) = guarded(String::from("kept"), Some(tx), |state| {
            Box::pin(async move {
                state.push_str(" touched");
                panic!("task panicked");
                #[allow(unreachable_code)]
                Ok::<(), AppError>(())
            })
        })
        .await;
        assert_eq!(state, "kept touched", "the state survives the panic");
        assert!(matches!(result, Err(AppError::Panicked)));
        let event = rx.recv().await.expect("one failure event");
        assert!(
            matches!(event, AgentEvent::Finished { status, prompt_id: None, .. } if status == "failed")
        );
        assert!(rx.recv().await.is_none(), "only one failure event");
    }

    #[tokio::test]
    async fn a_normal_task_returns_its_value_without_an_event() {
        let (tx, mut rx) = mpsc::channel(4);
        let (state, result) = guarded(7u32, Some(tx), |state| {
            Box::pin(async move {
                *state += 1;
                Ok(*state)
            })
        })
        .await;
        assert_eq!((state, result.unwrap()), (8, 8));
        assert!(rx.try_recv().is_err(), "no failure event");
    }
}

/// Close the idle application and open a new one.
///
/// The journal lock must be released before the open, because a second writer
/// on the same journal blocks. When the open fails, the previous stored choice
/// is restored and the server tries once more, so a failed switch never leaves
/// the session without an application.
async fn reopen_application(
    state: &mut LoopState,
    config: Config,
    worker: std::path::PathBuf,
    resume: Option<&str>,
    previous: Option<String>,
) -> Result<(), String> {
    let mut old = state.take_idle().map_err(str::to_owned)?;
    let _ = old.shutdown().await;
    drop(old);
    match Application::open(config.clone(), worker.clone(), resume).await {
        Ok(application) => {
            state.set_application(application);
            Ok(())
        }
        Err(error) => {
            if let Some(id) = resume {
                let _ =
                    spore_harness::session_scope::write(&config.state_dir, id, previous.as_deref());
                if let Ok(application) = Application::open(config, worker, Some(id)).await {
                    state.set_application(application);
                }
            }
            Err(error.to_string())
        }
    }
}

#[cfg(test)]
mod command_contract_tests {

    /// How the server treats one command while a turn owns the application.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DuringTurn {
        Runs,
        Deferred,
        Refused,
    }

    fn classify(method: &str) -> DuringTurn {
        match method {
            // Read-only work, live steering, and detached turns.
            "initialize" | "cancel" | "login_cancel" | "approve" | "steer" | "state"
            | "approve_tool" | "answer_question" | "read_tasks" | "update_tasks"
            | "read_interaction" | "read_favorite" | "session_tree" | "jobs" | "list_jobs"
            | "job_output" | "job_cancel" | "list_agents" | "agent_detail" | "usage"
            | "list_accounts" | "goal_status" | "goal_set" | "goal_clear" | "goal_pause"
            | "goal_list" | "goal_save" | "goal_select" | "goal_update" | "goal_delete" | "btw"
            | "exec" | "list_sessions" | "list_session_trash" | "restore_session"
            | "list_models" | "get_settings" | "set_favorite" | "clean_storage" | "login"
            | "login_complete" | "api_proxy" => DuringTurn::Runs,
            // Saved now, applied when the turn or the next interaction ends.
            "apply_settings"
            | "select_model"
            | "select_account"
            | "set_adhd"
            | "set_mode"
            | "set_yolo"
            | "set_approval_policy"
            | "set_sandbox"
            | "set_delegation"
            | "set_fallback" => DuringTurn::Deferred,
            // These commands own the application or need a decision to run.
            "prompt" | "new_session" | "resume" | "delete_session" | "branch_session"
            | "rewind_session" | "compact" | "request" | "goal_resume" | "move_account"
            | "logout_account" | "add_model" | "remove_model" | "set_thinking" | "shutdown" => {
                DuringTurn::Refused
            }
            other => panic!("unclassified command method {other}"),
        }
    }

    #[test]
    fn every_command_method_has_one_classification() {
        let mut seen = std::collections::BTreeSet::new();
        for method in spore_protocol::ALL_COMMAND_METHODS {
            assert!(seen.insert(*method), "duplicate command method {method}");
            let _ = classify(method);
        }
        assert!(seen.contains(&"set_favorite"));
        assert!(seen.contains(&"goal_resume"));
    }
}
