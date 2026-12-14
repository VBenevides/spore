pub mod api_proxy;
mod extensions;
mod history;
pub mod opencode_go_login;
use serde_json::{Value, json};
use spore_agent::AgentEvent;
use spore_harness::application::{AppError, Application, CompactionOutcome};
use spore_harness::config::Config;
use spore_protocol::{
    Command, EVENT_QUEUE_CAPACITY, Event, EventKind, FavoriteUpdate, Page, RequestIds, VERSION,
    decode_request, notification, result,
};
use std::{future::Future, io, panic::AssertUnwindSafe, path::PathBuf, pin::Pin, time::Duration};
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
const AUTO_CONTINUE_PROMPT: &str = "Continue the interrupted task";
/// One event tells the client why a guarded task ended without a result.
const PANIC_NOTICE: &str =
    "The task stopped unexpectedly; the session was kept. Continue or retry the request.";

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
}
async fn send(tx: &mpsc::Sender<Frame>, value: Value) -> io::Result<()> {
    tokio::time::timeout(
        Duration::from_secs(3),
        tx.send(Frame {
            value,
            flushed: None,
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
}
struct Compacting {
    task: JoinHandle<(Application, Result<CompactionOutcome, AppError>)>,
    cancel: CancellationToken,
}
struct DeferredTurn {
    id: String,
    command: Command,
}
struct Authenticating {
    task: JoinHandle<(Application, Result<Value, AppError>)>,
    cancel: CancellationToken,
    id: Option<String>,
    attempt: Option<String>,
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
    authenticating: Option<Authenticating>,
    login_id: Option<String>,
    /// Config and worker used to open the detached side application on demand.
    side_config: Config,
    side_worker: PathBuf,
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
    /// Automatic follow-up turns since the last user prompt. A user prompt
    /// starts a new chain, so the limit bounds automatic work only.
    job_chain: usize,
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
            side: None,
            side_running: None,
            journal: Some(application.journal_handle()),
            guard: application.guard_handle(),
            policy: Some(application.policy_handle()),
            job_chain: 0,
            application: Some(application),
            running: None,
            turn_account: None,
            continued_accounts: Vec::new(),
            compacting: None,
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
            return Application::open_detached(self.side_config.clone(), self.side_worker.clone())
                .await;
        };
        if self.side_matches(session) {
            return self
                .side
                .take()
                .ok_or_else(|| AppError::Config("detached session is unavailable".into()));
        }
        self.side = None;
        Application::open_detached_session(
            self.side_config.clone(),
            self.side_worker.clone(),
            session,
        )
        .await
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

/// What one idle application does about pending completions.
enum JobFollow {
    /// One continuation turn. Acknowledge every event after the turn starts.
    Turn { prompt: String, events: Vec<String> },
    /// Local blocks for off-mode. No provider call is made.
    Block(String),
    /// A chain limit stopped delivery. The events stay paused.
    Limit(usize),
    /// A restriction blocked dispatch. The events stay pending, so lifting the
    /// restriction delivers them once.
    Hold(String),
}

/// Status word used in a follow-up message and in the disabled-mode block.
fn job_status_word(status: spore_protocol::JobStatus) -> &'static str {
    use spore_protocol::JobStatus;
    match status {
        JobStatus::Succeeded => "succeeded",
        JobStatus::Failed => "failed",
        JobStatus::Cancelled => "cancelled",
        JobStatus::Interrupted => "interrupted",
        JobStatus::Running => "running",
    }
}

/// The approved local block for a completion while automatic response is off.
fn job_completion_block(job: &spore_harness::jobs::Continuation) -> String {
    format!(
        "The job {} finished with status {}.\n- Job objective: {}\n- Result: {}\nNext steps: Acknowledge the job and ask to analyze the result",
        job.id,
        job_status_word(job.status),
        job.intent.objective,
        job.result,
    )
}

/// One bounded prompt for every completion of the same objective. Three
/// messages fit under the byte ceiling, so a burst never expands the turn.
fn coalesced_message(batch: &[spore_harness::jobs::Continuation]) -> String {
    if let [only] = batch {
        return spore_harness::jobs::continuation_message(only);
    }
    let mut text = format!(
        "{} jobs finished for the same objective. Continue the authorized objective.\n",
        batch.len()
    );
    for job in batch {
        text.push_str("\n---\n");
        text.push_str(&spore_harness::jobs::continuation_message(job));
    }
    spore_harness::jobs::bounded_excerpt(&text, spore_harness::jobs::MAX_BATCH_BYTES)
}

/// A completion may start a turn only when nothing else owns the
/// application: user work, login, compaction, a side question, or any active
/// turn wins.
fn job_dispatch_allowed(
    running: bool,
    login: bool,
    compacting: bool,
    authenticating: bool,
    side: bool,
) -> bool {
    !(running || login || compacting || authenticating || side)
}

/// Decide what one idle application does about pending completions. The
/// setting is evaluated on every dispatch, so a change applies before the next
/// event and a session that is not active never dispatches.
async fn job_follow(app: &Application, chain: usize) -> io::Result<Option<JobFollow>> {
    let Some(jobs) = app.job_handle() else {
        return Ok(None);
    };
    let session = app.session_id().to_owned();
    // A completion the journal already acknowledges was consumed once. The job
    // store can be reset, copied, or rebound to another session, so the journal
    // is the record that stops it acting twice.
    let mut acknowledged: std::collections::BTreeSet<String> =
        spore_harness::acks::job_events(app.display_records())
            .into_iter()
            .map(str::to_owned)
            .collect();
    acknowledged.extend(spore_harness::acks::observed_job_events(
        app.display_records(),
        &session,
    ));
    // Reconcile before ASK/chain/off-mode decisions as well. Older wait/output
    // results consumed completions without closing their store inbox entries.
    // Persist a journal ack so later context pruning cannot revive those jobs.
    for job in jobs.pending_events(&session).await? {
        if acknowledged.contains(job.event.as_str()) {
            app.journal_handle()
                .append(spore_harness::acks::job_record(
                    &session, &job.id, &job.event,
                ))?;
            jobs.acknowledge_continuation(&session, &job.event).await?;
        }
    }
    // A read-only host cannot run anything, so off-mode presentation applies.
    let automatic = app.config.automatic_job_response && !app.config.read_only_host;
    if automatic {
        // ASK mode stops for approval on every write. An automatic turn would
        // park behind the first approval, so the completion waits for the user.
        // The events stay pending, so switching to ACT delivers them once.
        if app.config.mode == spore_policy::Mode::Ask
            && jobs.pending_continuations(&session).await? > 0
        {
            return Ok(Some(JobFollow::Hold(
                "Automatic job response waits in ASK mode. Switch to ACT or send a message to continue."
                    .into(),
            )));
        }
        if chain >= spore_harness::jobs::MAX_CHAIN_TURNS {
            let pending = jobs
                .claim_continuations(&session, spore_harness::jobs::MAX_PENDING_EVENTS)
                .await?;
            for job in &pending {
                jobs.pause_continuation(&session, &job.event).await?;
            }
            return Ok((!pending.is_empty()).then_some(JobFollow::Limit(pending.len())));
        }
        let all = jobs.pending_events(&session).await?;
        // The journal says these completions were consumed. Close them in the
        // store too, so both records agree and the inbox stays empty.
        for job in all
            .iter()
            .filter(|job| acknowledged.contains(job.event.as_str()))
        {
            let _ = jobs.acknowledge_continuation(&session, &job.event).await;
        }
        let pending: Vec<_> = all
            .into_iter()
            .filter(|job| !acknowledged.contains(job.event.as_str()))
            .collect();
        // One turn carries one objective. Try each objective in age order so a
        // stale batch cannot starve the next one.
        let mut objectives: Vec<&str> = Vec::new();
        for job in &pending {
            let objective = job.intent.objective.as_str();
            if !objectives.contains(&objective) {
                objectives.push(objective);
            }
        }
        for objective in objectives {
            let batch = jobs
                .claim_objective(&session, objective, spore_harness::jobs::MAX_BATCH_EVENTS)
                .await?;
            if batch.is_empty() {
                // Every event of this objective was stale and is now paused.
                continue;
            }
            // A claimed event that the journal already acknowledges is closed in
            // the store as well, so the two records agree.
            let mut batch = batch;
            let (done, kept): (Vec<_>, Vec<_>) = batch
                .drain(..)
                .partition(|job| acknowledged.contains(job.event.as_str()));
            for job in &done {
                let _ = jobs.acknowledge_continuation(&session, &job.event).await;
            }
            let batch = kept;
            if batch.is_empty() {
                continue;
            }
            let events = batch.iter().map(|job| job.event.clone()).collect();
            return Ok(Some(JobFollow::Turn {
                prompt: coalesced_message(&batch),
                events,
            }));
        }
        return Ok(None);
    }
    let pending: Vec<_> = jobs
        .claim_continuations(&session, spore_harness::jobs::MAX_PENDING_EVENTS)
        .await?
        .into_iter()
        .filter(|job| !acknowledged.contains(job.event.as_str()))
        .collect();
    if pending.is_empty() {
        return Ok(None);
    }
    let mut blocks = Vec::new();
    for job in pending {
        blocks.push(job_completion_block(&job));
        // Off mode consumes the event with the block it rendered, so enabling
        // the setting later cannot deliver it a second time.
        jobs.acknowledge_continuation(&session, &job.event).await?;
    }
    Ok(Some(JobFollow::Block(blocks.join("\n\n"))))
}

/// Record in the journal that these completions were consumed. The job store
/// keeps its own state, but the journal is what a resumed session reads, so a
/// reset or copied store cannot hand the same completion to a second turn.
fn acknowledge_jobs(app: &Application, session: &str, events: &[String]) {
    let journal = app.journal_handle();
    for event in events {
        let record = spore_harness::acks::job_record(session, event, event);
        let _ = journal.append(record);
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
    let _ = journal.append(record);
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
        } => EventKind::RequestStarted {
            request_id,
            purpose,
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
) -> io::Result<()> {
    let Some(jobs) = jobs else {
        return Ok(());
    };
    let session_id = jobs.session()?;
    let listed = match jobs.list(&session_id).await {
        Ok(listed) => jobs
            .claim_completions(&session_id)
            .await
            .map(|claimed| (listed, claimed)),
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
) -> io::Result<()> {
    while let Some(queued) = out_rx.recv().await {
        let Frame { value, flushed } = queued;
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
        })
        .await
        .unwrap();
        tx.send(Frame {
            value: json!({"next":true}),
            flushed: None,
        })
        .await
        .unwrap();
        drop(tx);
        let stop = CancellationToken::new();
        let written = write_frames(writer, rx, stop.clone());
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

/// Publish the result of a background compaction.
async fn publish_compaction_outcome(
    outcome: Result<CompactionOutcome, AppError>,
    snapshot: &Value,
    out_tx: &mpsc::Sender<Frame>,
    sequence: &mut u64,
) -> io::Result<()> {
    match outcome {
        Ok(CompactionOutcome::Compacted { through, .. }) => {
            notify(out_tx, sequence, EventKind::ContextArchived { through }).await?;
            let message = format!("Context compacted through page {through}.");
            notify(out_tx, sequence, EventKind::Notice { message }).await?;
            let kind = EventKind::State {
                snapshot: snapshot.clone().into(),
            };
            notify(out_tx, sequence, kind).await
        }
        Ok(CompactionOutcome::Nothing) => {
            let message = "No older interaction to compact.".to_string();
            notify(out_tx, sequence, EventKind::Notice { message }).await
        }
        Err(error) => {
            let message = format!("Compaction failed: {error}");
            notify(out_tx, sequence, EventKind::Notice { message }).await
        }
    }?;
    // A summary request builds copies of the whole context. Return those pages
    // once the reply is published, so the resident set follows the live set.
    spore_harness::memory::release_free_memory();
    Ok(())
}

/// Start a prompt turn on the application and record it as the running turn.
fn start_prompt_turn(
    state: &mut LoopState,
    app: Application,
    prompt: String,
    events_tx: &mpsc::Sender<AgentEvent>,
) {
    let turn = app.next_turn_id();
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let tx = events_tx.clone();
    let events = tx.clone();
    let body = prompt.clone();
    let task = tokio::spawn(guarded(app, Some(events), move |app| {
        Box::pin(async move { app.prompt(&body, tx, task_cancel).await })
    }));
    state.set_running(Running { task, cancel, turn });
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
    // A completion carries the job result, so it serves the turn the goal would
    // otherwise start. The goal counter already advanced above. A block or a
    // chain limit only reports; the goal prompt still runs.
    let follow_notice = match job_follow(&app, state.job_chain).await {
        Ok(Some(JobFollow::Turn { prompt, events })) => {
            return dispatch_job_follow(
                state,
                app,
                JobFollow::Turn { prompt, events },
                events_tx,
                output,
            )
            .await;
        }
        Ok(other) => other.and_then(job_follow_notice),
        Err(error) => Some(format!("Job completion could not be delivered: {error}")),
    };
    if let Some(message) = follow_notice {
        notify(output.0, output.1, EventKind::Notice { message }).await?;
    }
    match next_prompt {
        Some(prompt) => start_prompt_turn(state, app, prompt, events_tx),
        None => state.set_application(app),
    }
    Ok(())
}

/// Local text for a decision that does not start a turn. Off mode never calls
/// the provider. A chain limit reports how many completions wait.
fn job_follow_notice(follow: JobFollow) -> Option<String> {
    match follow {
        JobFollow::Block(text) => Some(format!("Automatic job response is off.\n{text}")),
        JobFollow::Limit(count) => Some(format!(
            "Automatic follow-up paused after {} turns; {count} job completion(s) wait for you. Send a message to continue.",
            spore_harness::jobs::MAX_CHAIN_TURNS
        )),
        JobFollow::Hold(reason) => Some(reason),
        JobFollow::Turn { .. } => None,
    }
}

/// Run one completion decision. A turn acknowledges its event only after it is
/// running, so a failed dispatch leaves the completion for the next attempt.
async fn dispatch_job_follow(
    state: &mut LoopState,
    app: Application,
    follow: JobFollow,
    events_tx: &mpsc::Sender<AgentEvent>,
    output: (&mpsc::Sender<Frame>, &mut u64),
) -> io::Result<()> {
    match follow {
        JobFollow::Turn { prompt, events } => {
            let session = app.session_id().to_owned();
            if let Some(jobs) = app.job_handle() {
                for event in &events {
                    if let Err(error) = jobs.acknowledge_continuation(&session, event).await {
                        notify(
                            output.0,
                            output.1,
                            EventKind::Notice {
                                message: format!("Job completion was not acknowledged: {error}"),
                            },
                        )
                        .await?;
                        break;
                    }
                }
            }
            acknowledge_jobs(&app, &session, &events);
            state.job_chain = state.job_chain.saturating_add(1);
            start_prompt_turn(state, app, prompt, events_tx);
        }
        JobFollow::Block(text) => {
            // The approved off-mode block is a transcript block, not a strip
            // notice, so it keeps the yellow job styling.
            notify(
                output.0,
                output.1,
                EventKind::LocalBlock {
                    kind: "job".into(),
                    text: format!("Automatic job response is off.\n{text}"),
                },
            )
            .await?;
            state.set_application(app);
        }
        JobFollow::Limit(count) => {
            if let Some(message) = job_follow_notice(JobFollow::Limit(count)) {
                notify(output.0, output.1, EventKind::Notice { message }).await?;
            }
            state.set_application(app);
        }
        JobFollow::Hold(reason) => {
            notify(output.0, output.1, EventKind::Notice { message: reason }).await?;
            state.set_application(app);
        }
    }
    Ok(())
}

/// Everything a deferred turn needs besides the loop state.
struct DeferredContext<'a> {
    settings_store: &'a spore_harness::settings_store::Store,
    pending_selections: &'a mut std::collections::VecDeque<Command>,
    snapshot: &'a mut Value,
    history_cache: &'a mut HistoryCache,
    events_tx: &'a mpsc::Sender<AgentEvent>,
}

/// Spawn one background application call and record it as the running turn.
fn spawn_running<F>(
    state: &mut LoopState,
    app: Application,
    events_tx: &mpsc::Sender<AgentEvent>,
    run: F,
) where
    F: for<'a> FnOnce(
            &'a mut Application,
            mpsc::Sender<AgentEvent>,
            CancellationToken,
        )
            -> Pin<Box<dyn Future<Output = Result<String, AppError>> + Send + 'a>>
        + Send
        + 'static,
{
    let turn = app.next_turn_id();
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let tx = events_tx.clone();
    let events = tx.clone();
    let task = tokio::spawn(guarded(app, Some(events), move |app| {
        run(app, tx, task_cancel)
    }));
    state.set_running(Running { task, cancel, turn });
}

/// Start the turn that waited for compaction. A queued prompt starts even if
/// compaction found nothing or failed.
async fn start_deferred_turn(
    state: &mut LoopState,
    deferred: DeferredTurn,
    context: DeferredContext<'_>,
    output: (&mpsc::Sender<Frame>, &mut u64),
) -> io::Result<()> {
    let (out_tx, sequence) = output;
    let Ok(mut app) = state.take_idle() else {
        let reason = "the session is unavailable for the queued turn";
        return send(
            out_tx,
            spore_protocol::error(Some(&deferred.id), -32000, reason),
        )
        .await;
    };
    if matches!(&deferred.command, Command::Prompt { .. }) && !context.pending_selections.is_empty()
    {
        if let Err(error) =
            apply_pending_selections(&mut app, context.settings_store, context.pending_selections)
        {
            *context.snapshot = app.snapshot();
            state.set_application(app);
            let reason = format!("pending selection failed; interaction not started: {error}");
            return send(
                out_tx,
                spore_protocol::error(Some(&deferred.id), -32000, &reason),
            )
            .await;
        }
        publish_selection_state(&app, context.snapshot, out_tx, sequence).await?;
    }
    state.side_config = app.config.clone();
    context.history_cache.replace_from(&app);
    match deferred.command {
        Command::Prompt { text, attachments } => {
            if let Err(error) = app.attach_images(&attachments) {
                state.set_application(app);
                return send(
                    out_tx,
                    spore_protocol::error(Some(&deferred.id), -32000, &error.to_string()),
                )
                .await;
            }
            announce_route(
                &mut app,
                context.events_tx,
                context.snapshot,
                out_tx,
                sequence,
            )
            .await?;
            let accepted = json!({"accepted":true,"turn_id":app.next_turn_id()});
            send(out_tx, result(&deferred.id, accepted)).await?;
            // A user prompt starts a new automatic chain. The completion inbox
            // keeps its events, so nothing is lost by the reset.
            state.job_chain = 0;
            let body = text.clone();
            spawn_running(state, app, context.events_tx, move |app, tx, cancel| {
                Box::pin(async move { app.prompt(&body, tx, cancel).await })
            });
        }
        Command::Btw { text, .. } => {
            let accepted = json!({"accepted":true,"turn_id":app.next_turn_id(),"detached":true});
            send(out_tx, result(&deferred.id, accepted)).await?;
            let body = text.clone();
            spawn_running(state, app, context.events_tx, move |app, tx, cancel| {
                Box::pin(async move { app.btw(&body, tx, cancel).await })
            });
        }
        Command::Request { text } => {
            let accepted = json!({"accepted":true,"turn_id":app.next_turn_id(),"detached":true});
            send(out_tx, result(&deferred.id, accepted)).await?;
            let body = text.clone();
            spawn_running(state, app, context.events_tx, move |app, tx, cancel| {
                Box::pin(async move { app.request(&body, tx, cancel).await })
            });
        }
        _ => unreachable!("only turns are deferred during compaction"),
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
    let (app, _) = current.task.await.map_err(io::Error::other)?;
    *cache.0 = app.snapshot();
    cache.1.replace_from(&app);
    let (notice, next_prompt) = goal_follow(&app, &text, &status, &previous, cache.0);
    state.set_application(app);
    // A turn builds request bodies and history copies that are gone now.
    spore_harness::memory::release_free_memory();
    forward(output.0, event, &current.turn, output.1).await?;
    // This path takes the task before the completion arm runs, so the
    // route-change notice must happen here or the footer keeps the old model.
    if route_changed(&previous, cache.0) {
        let kind = EventKind::State {
            snapshot: cache.0.clone().into(),
        };
        notify(output.0, output.1, kind).await?;
    }
    if let Some(message) = notice {
        notify(output.0, output.1, EventKind::Notice { message }).await?;
    }
    if let Some(prompt) = next_prompt
        && let Some(app) = state.take_application()
    {
        start_prompt_turn(state, app, prompt, events_tx);
    }
    Ok(())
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
        settle_task(current.task, &current.cancel, state).await;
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
    serve_inner(application, input, output, stop, false).await
}

/// Executable-host entry point. Provision missing enabled extensions in the
/// background. Embedded clients retain an explicit opt-in for host mutation.
pub async fn serve_with_extensions<R, W>(
    application: Application,
    input: R,
    output: W,
    stop: CancellationToken,
) -> io::Result<Option<String>>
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
) -> io::Result<Option<String>>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let environment = application.environment.clone();
    let (out_tx, out_rx) = mpsc::channel::<Frame>(EVENT_QUEUE_CAPACITY);
    let writer = tokio::spawn(write_frames(output, out_rx, stop.clone()));
    let (input_tx, mut input_rx) = mpsc::channel(8);
    let reader = tokio::spawn(read_frames(input, input_tx));
    let exec_agent = application.exec_agent();
    let exec_cancel = stop.child_token();
    let mut exec_tasks = tokio::task::JoinSet::new();
    let (exec_tx, mut exec_rx) = mpsc::channel(64);
    let (events_tx, mut events_rx) = mpsc::channel(64);
    let steering = application.steering();
    let tasks = application.tasks();
    let mut task_changes = tasks.as_ref().map(spore_harness::tasks::Tasks::subscribe);
    let questions = application.questions();
    let approvals = application.approvals();
    let mut question_changes = questions.subscribe();
    let job_handle = application.job_handle();
    let mut job_changes = job_handle
        .as_ref()
        .map(spore_harness::jobs::Handle::subscribe);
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
    let mut restart: Option<String> = None;
    // Bounded and connection-local. Accepted selections take effect before the
    // next primary interaction, never between tool/model calls of a running turn.
    let mut pending_selections = std::collections::VecDeque::<Command>::new();
    // A settings save is durable at once and reaches the agent before the next
    // interaction. A running turn keeps the configuration it started with.
    let mut pending_settings: Option<spore_protocol::settings::Update> = None;
    let mut pending_restart: Option<Vec<String>> = None;
    // Runtime toggles sent during a turn. Each one is saved at once and reaches
    // the application when the turn ends.
    let mut pending_toggles: Vec<Toggle> = Vec::new();
    let mut deferred_turn: Option<DeferredTurn> = None;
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
    let outcome: io::Result<()> = async {
        loop{
            let agents_polling = initialized && snapshot["delegation"]["enabled"].as_bool() == Some(true);
            // A `/resume` or a new session changes the id. The cleanup timer must
            // protect the session that this process owns now.
            if let Some(session)=snapshot["session"].as_str().filter(|session|!session.is_empty()) {
                cleanup_session.send_if_modified(|current|{if current==session{false}else{*current=session.to_owned();true}});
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
                restart=Some(session.to_owned());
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
            tokio::select!{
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
                        && let Ok(listed)=spore_harness::delegation::list(&state_dir, Some(session))
                    {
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
                        state.set_running(Running{task,cancel,turn});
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
                changed=question_changes.changed()=>{
                    if changed.is_err() { return Err(io::Error::other("question channel closed")); }
                    if initialized {
                        let (session_id, question) = question_changes.borrow_and_update().clone();
                        sequence += 1;
                        send(&out_tx, notification(&Event { sequence, turn_id: None, kind: EventKind::QuestionState { session_id, question } })).await?;
                    }
                }
                _=async {
                    match job_changes.as_mut() {
                        Some(changes) => { let _ = changes.changed().await; }
                        None => std::future::pending::<()>().await,
                    }
                }=>{
                    if initialized {
                        job_notifications(job_handle.as_ref(), &mut sequence, &out_tx).await?;
                        // A completion may arrive while the server is idle. It
                        // starts one turn only when nothing else owns the
                        // application, so user work always wins.
                        let idle = job_dispatch_allowed(
                            state.running().is_some(),
                            state.login_id.is_some(),
                            state.compacting.is_some(),
                            state.authenticating.is_some(),
                            state.side_running.is_some(),
                        );
                        let follow = if idle {
                            match state.application() {
                                Some(app) => job_follow(app, state.job_chain).await?,
                                None => None,
                            }
                        } else {
                            None
                        };
                        if let Some(follow) = follow
                            && let Some(app) = state.take_application()
                        {
                            dispatch_job_follow(&mut state, app, follow, &events_tx, (&out_tx, &mut sequence)).await?;
                        }
                    }
                }
                _=stop.cancelled()=>break,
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
                    let (app,result)=completed.map_err(io::Error::other)?;
                    if result.is_err(){eprintln!("Turn failed; details are in the terminal protocol event.");}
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
                    // A turn can end on a different route after an automatic
                    // switch. Publish the change so the footer names the model
                    // that will serve the next turn.
                    if route_changed(&previous,&snapshot) {
                        sequence+=1;
                        send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                    }
                    let text=match &result{Ok(text)=>text.clone(),Err(_)=>String::new()};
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
                completed=async{match &mut state.compacting{Some(c)=>(&mut c.task).await,None=>std::future::pending().await}}=>{
                    state.compacting.take();
                    let (app,outcome)=completed.map_err(io::Error::other)?;
                    notify(&out_tx,&mut sequence,EventKind::ContextCompaction{active:false,stage:Some("complete".into())}).await?;
                    snapshot=app.snapshot();history_cache.replace_from(&app);state.set_application(app);
                    publish_compaction_outcome(outcome,&snapshot,&out_tx,&mut sequence).await?;
                    if let Some(deferred)=deferred_turn.take() {
                        start_deferred_turn(&mut state,deferred,DeferredContext{settings_store:&settings_store,pending_selections:&mut pending_selections,snapshot:&mut snapshot,history_cache:&mut history_cache,events_tx:&events_tx},(&out_tx,&mut sequence)).await?;
                    }
                }
                completed=async{match &mut state.authenticating{Some(auth)=>(&mut auth.task).await,None=>std::future::pending().await}}=>{
                    let current=state.authenticating.take().expect("login task");
                    let (app,outcome)=completed.map_err(io::Error::other)?;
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
                    if login_ok {
                        sequence+=1;
                        send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::AccountsState{accounts}})).await?;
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
                                state.authenticating = Some(Authenticating{task,cancel,id:None,attempt:Some(attempt)});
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
                    if state.compacting.is_some() && !matches!(request.command,Command::Cancel|Command::LoginCancel|Command::State|Command::Shutdown|Command::GoalStatus|Command::GoalSet{..}|Command::GoalClear|Command::SetApprovalPolicy{..}|Command::ApplySettings{..}|Command::ApprovalProfile) {
                        if matches!(request.command,Command::Prompt{..}|Command::Request{..}) {
                            if deferred_turn.is_none() {
                                deferred_turn=Some(DeferredTurn{id:request.id,command:request.command});
                                continue;
                            }
                            send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"a turn is already waiting for compaction")).await?;
                            continue;
                        }
                        send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"compaction is in progress; cancel or wait")).await?;continue;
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
                            job_notifications(job_handle.as_ref(), &mut sequence, &out_tx).await?;
                        }
                        Command::Prompt{text,attachments}=>{
                            if state.running().is_some_and(|r|r.task.is_finished()) {
                                let current=state.take_running().expect("finished task");
                                while let Ok(event)=events_rx.try_recv(){forward(&out_tx,event,&current.turn,&mut sequence).await?;}
                                let (app,_)=current.task.await.map_err(io::Error::other)?;
                                snapshot=app.snapshot();state.set_application(app);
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
                            // Attachment paths pass the workspace read policy before the turn starts.
                            if let Err(error)=app.attach_images(&attachments) {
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
                            state.set_running(Running{task,cancel,turn});
                        }
                        Command::LoginCancel=>{
                            let requested=state.authenticating.is_some()||state.login_id.is_some();
                            if let Some(current)=&state.authenticating{current.cancel.cancel();}
                            if let Some(app)=state.application_mut(){app.cancel_login().await;}
                            state.login_id=None;
                            send(&out_tx,result(&request.id,json!({"requested":requested}))).await?;
                        }
                        Command::Cancel=>{
                            if let Some(deferred)=deferred_turn.take() {
                                send(&out_tx,spore_protocol::error(Some(&deferred.id),-32000,"compaction was cancelled before the queued turn started")).await?;
                            }
                            if let Some(current)=&state.running{current.cancel.cancel();}
                            if let Some(current)=&state.side_running{current.cancel.cancel();}
                            if let Some(current)=&state.compacting{current.cancel.cancel();}
                            if let Some(current)=&state.authenticating{current.cancel.cancel();}
                            if let Some(app)=state.application_mut(){app.cancel_login().await;}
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
                            let mut app=match state.take_idle(){Ok(app)=>app,Err(reason)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,reason)).await?;continue;}};
                            sequence+=1;
                            send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::ContextCompaction{active:true,stage:Some("preparing".into())}})).await?;
                            if app.config.compact_background {
                                let cancel=CancellationToken::new();let task_cancel=cancel.clone();
                                send(&out_tx,result(&request.id,json!({"accepted":true,"compacting":true}))).await?;
                                sequence+=1;
                                send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::Notice{message:"Compacting context…".into()}})).await?;
                                let task=tokio::spawn(guarded(app,None,move|app|Box::pin(async move{app.compact_now(task_cancel).await})));
                                state.compacting = Some(Compacting{task,cancel});
                            } else {
                                let outcome=app.compact_now(CancellationToken::new()).await;
                                sequence+=1;
                                send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::ContextCompaction{active:false,stage:Some("complete".into())}})).await?;
                                match outcome {
                                    Ok(CompactionOutcome::Compacted{through,active_from,..})=>{
                                        snapshot=app.snapshot();history_cache.replace_from(&app);state.set_application(app);
                                        sequence+=1;
                                        send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::ContextArchived{through}})).await?;
                                        sequence+=1;
                                        send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::Notice{message:format!("Context compacted through page {through}.")}})).await?;
                                        sequence+=1;
                                        send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::State{snapshot:snapshot.clone().into()}})).await?;
                                        send(&out_tx,result(&request.id,json!({"compacted":true,"through":through,"active_from":active_from}))).await?;
                                    }
                                    Ok(CompactionOutcome::Nothing)=>{
                                        snapshot=app.snapshot();history_cache.replace_from(&app);state.set_application(app);
                                        sequence+=1;
                                        send(&out_tx,notification(&Event{sequence,turn_id:None,kind:EventKind::Notice{message:"No older interaction to compact.".into()}})).await?;
                                        send(&out_tx,result(&request.id,json!({"compacted":false,"reason":"no older interaction"}))).await?;
                                    }
                                    Err(error)=>{
                                        snapshot=app.snapshot();history_cache.replace_from(&app);state.set_application(app);
                                        send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;
                                    }
                                }
                            }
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
                            // An idle application lends its records. Only a read from disk owns a copy.
                            let archive:Option<spore_harness::sessions::ArchiveReader>;
                            // True when this read parsed its own copy of the records.
                            let mut owned=true;
                            let records:std::borrow::Cow<[Value]>=match named {
                                Some(named)=>{
                                    if !spore_protocol::valid_display_session(named){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"invalid session identity")).await?;continue;}
                                    let state_dir=snapshot["state_dir"].as_str().unwrap_or_default();
                                    match spore_harness::sessions::read_live_lite(std::path::Path::new(state_dir),named){
                                        Ok((records,found))=>{archive=found;std::borrow::Cow::Owned(records)}
                                        Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&format!("the detached session could not be read: {error}"))).await?;continue;}
                                    }
                                }
                                None=>if let Some(app)=state.application(){owned=false;archive=app.display_archive();std::borrow::Cow::Borrowed(app.display_records())}else{let state_dir=snapshot["state_dir"].as_str().unwrap_or_default();match spore_harness::sessions::read_live_lite(std::path::Path::new(state_dir),live){Ok((records,found))=>{archive=found;std::borrow::Cow::Owned(records)},Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&format!("the session could not be read: {error}"))).await?;continue;}}},
                            };
                            match history::read_archived(&records,archive.as_ref(),index,direction,offset,tail){Ok(page)=>send(&out_tx,result(&request.id,page)).await?,Err(reason)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&reason)).await?,}
                            // A read from disk holds a full copy for one reply, so
                            // return its pages afterwards. A scroll must not trim
                            // on every step.
                            if owned {
                                state.trim_after_read();
                            }
                        }
                        Command::ApiProxy(action)=>{
                            if !proxy_action_allowed(host_is_read_only(state.application(),&snapshot),&action) {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"read-only inspection does not allow starting the proxy")).await?;continue;
                            }
                            let config=if let Some(app)=state.application.as_mut(){&mut app.config}else{&mut state.side_config};
                            let revision=match settings_store.snapshot(config){Ok(snapshot)=>snapshot.revision,Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;continue;}};
                            let reply=api_proxy.execute(action,config,&settings_store,revision).await;
                            send(&out_tx,match reply {Ok(value)=>result(&request.id,value),Err(reason)=>spore_protocol::error(Some(&request.id),-32000,&reason)}).await?;
                        }
                        Command::GetSettings=>{if let Some(app)=state.application(){match settings_store.snapshot(&app.config){Ok(mut state)=>{api_proxy.annotate(&mut state);settings_snapshot=state},Err(e)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&e.to_string())).await?;continue;}}}send(&out_tx,result(&request.id,serde_json::to_value(&settings_snapshot).expect("settings snapshot"))).await?;}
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
                            let report=tokio::task::spawn_blocking(move||{
                                let mut report=spore_harness::storage::clean(&directory,&policy,current.as_deref());
                                spore_harness::storage::clean_project_tmp(&workspace,&mut report);
                                report
                            }).await;
                            match report {
                                Ok(report)=>send(&out_tx,result(&request.id,report.to_json())).await?,
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&format!("storage cleanup failed: {error}"))).await?,
                            }
                        }
                        Command::ApplySettings(update)=>{
                            if api_proxy.enabled() && update.changes.keys().any(|key|spore_protocol::api_proxy::KEYS.contains(&key.as_str())){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"Disable the API proxy before edits")).await?;continue;}
                            if let Err(reason)=spore_harness::settings::authorize(&update,settings_snapshot.revision,true){send(&out_tx,spore_protocol::error(Some(&request.id),-32000,reason)).await?;continue;}
                            match settings_store.apply(&update) {
                                Ok(_)=>{
                                    extensions.cancel_disabled(&update.changes);
                                    // A turn or a compaction owns the application. The
                                    // save is durable now and reaches the agent before
                                    // the next prompt, so nothing is blocked and the
                                    // running turn keeps its configuration.
                                    if state.application().is_none() {
                                        defer_saved_settings(&mut pending_settings,&mut pending_restart,&update);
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
                                                reply["message"]=json!("Settings saved. They apply at the next interaction; the current turn is unchanged.");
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
                                state.set_running(Running{task,cancel,turn});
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
                            let records=match display_records_for(state.application(),&dir,&session,&history_cache){
                                Ok((records,_))=>records,
                                Err(error)=>{send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&format!("the session could not be read: {error}"))).await?;continue;}
                            };
                            match spore_harness::branching::tree(&state_dir,&session,&records,state.running().is_some()) {
                                Ok(tree)=>send(&out_tx,result(&request.id,tree)).await?,
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?,
                            }
                        }
                        Command::ListJobs{session}=>{
                            match spore_harness::jobs::list(&state_dir, session.as_deref()) {
                                Ok(jobs)=>send(&out_tx,result(&request.id,json!({"jobs":jobs}))).await?,
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?,
                            }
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
                        Command::JobFollowUp{action,event}=>{
                            let Some(jobs)=job_handle.as_ref() else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"jobs are unavailable for this host")).await?;
                                continue;
                            };
                            let Some(active)=state.application() else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"no active session")).await?;
                                continue;
                            };
                            let session=active.session_id().to_owned();
                            if !matches!(action.as_str(),"pause"|"resume"|"cancel"){
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"invalid follow-up action")).await?;
                                continue;
                            }
                            // The panel sends the job ID. A completion event
                            // also works, so a stored event stays addressable.
                            let target=match jobs.open_events(&session).await {
                                Ok(events)=>events.into_iter().find_map(|(candidate,delivery)|{
                                    let matches=candidate.event==event||candidate.id==event;
                                    let state=matches.then_some(match delivery{spore_harness::jobs::Delivery::Paused=>"paused",_=>"pending"});
                                    state.map(|state|(candidate.event,state))
                                }),
                                Err(error)=>{
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?;
                                    continue;
                                }
                            };
                            let Some((target,state_name))=target else {
                                send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"no open completion matches that job")).await?;
                                continue;
                            };
                            let outcome=match action.as_str(){
                                "pause" if state_name=="paused"=>Ok("paused"),
                                "pause"=>jobs.pause_continuation(&session,&target).await.map(|_|"paused"),
                                "resume"=>jobs.resume_continuation(&session,&target).await.map(|_|"pending"),
                                "cancel"=>jobs.cancel_follow_up(&session,&target).await.map(|_|"acknowledged"),
                                _=>{
                                    send(&out_tx,spore_protocol::error(Some(&request.id),-32000,"invalid follow-up action")).await?;
                                    continue;
                                }
                            };
                            match outcome {
                                Ok(delivery)=>send(&out_tx,result(&request.id,json!({"delivery":delivery}))).await?,
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?,
                            }
                            continue;
                        }
                        Command::ListAgents{session}=>{
                            match spore_harness::delegation::list(&state_dir, session.as_deref()) {
                                Ok(agents)=>send(&out_tx,result(&request.id,json!({"agents":agents}))).await?,
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?,
                            }
                            continue;
                        }
                        Command::JobOutput{session,id}=>{
                            match spore_harness::jobs::output(&state_dir,&session,&id) {
                                Ok(value)=>send(&out_tx,result(&request.id,value)).await?,
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?,
                            }
                            continue;
                        }
                        Command::AgentDetail{session,agent}=>{
                            match spore_harness::delegation::detail(&state_dir,&session,&agent) {
                                Ok((summary,transcript))=>send(&out_tx,result(&request.id,json!({"agent":summary,"transcript":transcript}))).await?,
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?,
                            }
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
                                // ASK limits the next tool call of the running turn at once.
                                // ACT waits for the turn to end, so a turn never gains power.
                                let mut at_once=false;
                                if requested==spore_policy::Mode::Ask && let Some(policy)=&state.policy && let Ok(mut live)=policy.write() {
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
                            match Application::account_usage_at(&state_dir).await {
                                Ok(accounts)=>send(&out_tx,result(&request.id,json!({"accounts":accounts}))).await?,
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?,
                            }
                            continue;
                        }
                        Command::ListModels=>{
                            let config=state.application().map(|app|&app.config).unwrap_or(&state.side_config);
                            let current=snapshot["model"].as_str().unwrap_or_else(||if config.script.is_some(){"scripted"}else{config.model_id()});
                            let outcome=Application::list_models_at(config,current);
                            send(&out_tx,match outcome{Ok(models)=>result(&request.id,json!({"models":models})),Err(error)=>spore_protocol::error(Some(&request.id),-32000,&error.to_string())}).await?;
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
                            let config=state.application().map(|app|&app.config).unwrap_or(&state.side_config);
                            let session=snapshot["session"].as_str().unwrap_or_default();
                            let listing=if matches!(request.command,Command::ListSessionTrash) {
                                spore_harness::application::interaction::list_trash_at(config)
                            } else {
                                spore_harness::application::interaction::list_sessions_at(config,session)
                            };
                            match listing {
                                Ok(sessions)=>send(&out_tx,result(&request.id,json!({"sessions":sessions}))).await?,
                                Err(error)=>send(&out_tx,spore_protocol::error(Some(&request.id),-32000,&error.to_string())).await?,
                            }
                            continue;
                        }
                        Command::SelectAccount{..}|Command::LogoutAccount{..}|Command::AddModel{..}|Command::SelectModel{..}|Command::SetThinking{..}|Command::Login{..}|Command::LoginComplete{..}=>{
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
                                Command::AddModel{provider,model}=>app.add_model(&provider,&model).map(|models|json!({"models":models,"added":{"provider":provider,"id":model}})),
                                Command::SelectModel{provider,model}=>apply_selection(app,&settings_store,&Command::SelectModel{provider,model}).map(|()|app.snapshot()),
                                Command::SetThinking{effort}=>app.set_thinking(effort.clone()).and_then(|()|{
                                    let revision=settings_store.snapshot(&app.config).map_err(AppError::Io)?.revision;
                                    let setting=app.config.default_models.as_ref().and_then(|defaults|defaults.routes().find(|(_,route)|app.config.provider==Some(route.provider)&&app.config.model_id()==route.model)).map(|(slot,route)|(format!("default_models.{slot}"),json!(route))).unwrap_or_else(||("reasoning_effort".into(),json!(effort)));
                                    let update=spore_protocol::settings::Update{revision,changes:std::collections::BTreeMap::from([setting])};
                                    settings_store.apply(&update).map_err(AppError::Io)?;
                                    Ok(app.snapshot())
                                }),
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
                                    state.authenticating = Some(Authenticating{task,cancel,id:Some(request.id),attempt:None});continue;
                                }
                                _=>unreachable!(),
                            };
                            let device_login = outcome
                                .as_ref()
                                .is_ok_and(|value| value["method"] == "device");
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
                            if device_login {
                                // The challenge is already visible. Poll in the background so
                                // pending and slow-down responses do not block the command loop.
                                if let Ok(app)=state.take_idle() {
                                    let cancel=CancellationToken::new();let task_cancel=cancel.clone();
                                    let task=tokio::spawn(guarded(app,None,move|app|Box::pin(async move{app.complete_login_device(task_cancel).await})));
                                    state.authenticating = Some(Authenticating{task,cancel,id:None,attempt:Some(request.id)});
                                }
                            }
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
                                        .is_ok_and(|records|records.iter().any(|record|record["type"]=="btw_message"));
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
                            state.set_side_running(Running{task,cancel,turn});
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
                            state.set_running(Running{task,cancel,turn});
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
    let shutdown = environment.shutdown().await.map_err(io::Error::other);
    let jobs_shutdown = match &job_handle {
        Some(jobs) => jobs.shutdown().await,
        None => Ok(()),
    };
    let cleanup = settle_all_tasks(&mut state, &mut events_rx, (&out_tx, &mut sequence)).await;
    reader.abort();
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
mod ack_tests {
    use super::*;
    use spore_harness::jobs::{Authorization, Intent};

    async fn opened(root: &std::path::Path) -> Application {
        std::fs::create_dir_all(root.join("work")).unwrap();
        Application::open(
            Config {
                workspace: root.join("work"),
                state_dir: root.join("state"),
                backend: "none".into(),
                delegation_enabled: false,
                mode: spore_policy::Mode::Act,
                automatic_job_response: true,
                ..Default::default()
            },
            std::env::current_exe().unwrap(),
            None,
        )
        .await
        .unwrap()
    }

    fn intent() -> Intent {
        Intent {
            objective: "finish the build".into(),
            next_step: "read the artifact".into(),
            artifacts: vec![],
            objective_revision: 1,
            authorization: Authorization::User,
            workspace: String::new(),
        }
    }

    /// Start one job that carries a continuation, and park its event back at
    /// pending so a resume would deliver it.
    async fn pending_event(app: &Application) -> (String, String) {
        let session = app.session_id().to_owned();
        let jobs = app.job_handle().unwrap();
        jobs.start_with_intent(&session, "build", "true", 5_000, Some(intent()))
            .await
            .unwrap();
        jobs.wait(&session, "build", 10_000, CancellationToken::new())
            .await
            .unwrap();
        let claimed = jobs.claim_continuations(&session, 16).await.unwrap();
        assert_eq!(claimed.len(), 1);
        let event = claimed[0].event.clone();
        jobs.pause_continuation(&session, &event).await.unwrap();
        jobs.resume_continuation(&session, &event).await.unwrap();
        (session, event)
    }

    #[tokio::test]
    async fn an_unacknowledged_completion_starts_one_turn() {
        let root = tempfile::tempdir().unwrap();
        let app = opened(root.path()).await;
        let (_session, event) = pending_event(&app).await;
        let follow = job_follow(&app, 0).await.unwrap();
        match follow {
            Some(JobFollow::Turn { events, .. }) => assert_eq!(events, vec![event]),
            _ => panic!("an acknowledged completion produced no turn"),
        }
    }

    #[tokio::test]
    async fn an_acknowledged_completion_starts_no_turn() {
        let root = tempfile::tempdir().unwrap();
        let app = opened(root.path()).await;
        let (session, event) = pending_event(&app).await;
        // A history of other acknowledgments must not change exact-once delivery.
        let mut acknowledged: Vec<String> = (0..128)
            .map(|index| format!("old-event-{index:04}"))
            .collect();
        acknowledged.extend([event.clone(), event.clone()]);
        acknowledge_jobs(&app, &session, &acknowledged);
        // The application reads its own records, so reopen it as a resume does.
        drop(app);
        let app = Application::open(
            Config {
                workspace: root.path().join("work"),
                state_dir: root.path().join("state"),
                backend: "none".into(),
                delegation_enabled: false,
                mode: spore_policy::Mode::Act,
                automatic_job_response: true,
                ..Default::default()
            },
            std::env::current_exe().unwrap(),
            Some(&session),
        )
        .await
        .unwrap();
        let events = spore_harness::acks::job_events(app.display_records());
        assert!(events.contains(event.as_str()), "the ack is in the journal");
        assert_eq!(
            events.len(),
            129,
            "duplicate acknowledgments stay deduplicated"
        );
        let follow = job_follow(&app, 0).await.unwrap();
        assert!(follow.is_none(), "a consumed completion started a turn");
        // The store agrees after the decision: the event is closed, not pending.
        let jobs = app.job_handle().unwrap();
        assert!(
            jobs.pending_events(&session).await.unwrap().is_empty(),
            "the acknowledged event stays in the inbox"
        );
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
        state.set_running(Running { task, cancel, turn });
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
    async fn request_timing_events_forward_native_measurements() {
        let (tx, mut rx) = mpsc::channel(6);
        let mut sequence = 0;
        for event in [
            AgentEvent::RequestStarted {
                request_id: 7,
                purpose: "main".into(),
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
            | "job_output" | "list_agents" | "agent_detail" | "usage" | "list_accounts"
            | "goal_status" | "goal_set" | "goal_clear" | "goal_pause" | "goal_list"
            | "goal_save" | "goal_select" | "goal_update" | "goal_delete" | "btw" | "exec"
            | "list_sessions" | "list_session_trash" | "restore_session" | "list_models"
            | "get_settings" | "set_favorite" | "clean_storage" | "login" | "login_complete"
            | "api_proxy" => DuringTurn::Runs,
            // Saved now, applied when the turn or the next interaction ends.
            "apply_settings"
            | "select_model"
            | "select_account"
            | "set_adhd"
            | "set_mode"
            | "set_approval_policy"
            | "set_sandbox"
            | "set_delegation"
            | "set_fallback" => DuringTurn::Deferred,
            // These commands own the application or need a decision to run.
            "prompt" | "new_session" | "resume" | "delete_session" | "branch_session"
            | "rewind_session" | "compact" | "request" | "goal_resume" | "move_account"
            | "logout_account" | "add_model" | "set_thinking" | "shutdown" => DuringTurn::Refused,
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

#[cfg(test)]
mod job_follow_up {
    use super::*;
    use spore_harness::{
        config::Config,
        jobs::{Authorization, Intent},
    };

    fn intent(objective: &str) -> Intent {
        Intent {
            objective: objective.into(),
            next_step: "read the artifact".into(),
            artifacts: Vec::new(),
            objective_revision: 1,
            authorization: Authorization::User,
            workspace: String::new(),
        }
    }

    async fn app(root: &std::path::Path, automatic: bool) -> (Application, tempfile::TempDir) {
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let config = Config {
            workspace: work,
            state_dir: root.join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            automatic_job_response: automatic,
            ..Default::default()
        };
        let app = Application::open(config, std::env::current_exe().unwrap(), None)
            .await
            .unwrap();
        (app, tempfile::tempdir().unwrap())
    }

    async fn finished_job(app: &Application, id: &str, objective: &str) {
        let jobs = app.job_handle().expect("jobs tool is enabled by default");
        let session = app.session_id().to_owned();
        jobs.start_with_intent(&session, id, "printf done", 5_000, Some(intent(objective)))
            .await
            .unwrap();
        jobs.wait(
            &session,
            id,
            5_000,
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn resumed_legacy_wait_results_do_not_restart_completed_work() {
        for action in ["wait", "output"] {
            let root = tempfile::tempdir().unwrap();
            let (mut app, _scratch) = app(root.path(), true).await;
            finished_job(&app, "consumed", "finished work").await;
            finished_job(&app, "unread", "pending work").await;
            let session = app.session_id().to_owned();
            let jobs = app.job_handle().unwrap();
            let summary =
                serde_json::to_value(jobs.status(&session, "consumed").await.unwrap()).unwrap();
            let result = if action == "output" {
                json!({"job":summary})
            } else {
                summary
            };
            // Simulate the old journal: the model already read the terminal
            // result, but the completion inbox was never acknowledged.
            let journal = app.journal_handle();
            journal
                .append(json!({"type":"message","message":{
                    "role":"user","text":"Run the checks"
                }}))
                .unwrap();
            journal
                .append(json!({"type":"message","message":{
                    "role":"assistant","text":"","tool_calls":[{
                        "id":"read-job","name":"jobs","arguments":{"action":action,"id":"consumed"}
                    }]
                }}))
                .unwrap();
            journal.append(json!({"type":"tool_outcome","id":"read-job","message":{
                "role":"tool","tool_call_id":"read-job","is_error":false,"text":result.to_string()
            }})).unwrap();
            journal
                .append(json!({"type":"message","message":{
                    "role":"assistant","text":"Checks reviewed; work complete."
                }}))
                .unwrap();
            let config = app.config.clone();
            app.shutdown().await.unwrap();
            drop(journal);
            drop(jobs);
            drop(app);
            let mut resumed =
                Application::open(config, std::env::current_exe().unwrap(), Some(&session))
                    .await
                    .unwrap();
            resumed.config.mode = spore_policy::Mode::Act;
            let Some(JobFollow::Turn { events, prompt }) = job_follow(&resumed, 0).await.unwrap()
            else {
                panic!("only the unread completion should start a turn")
            };
            assert_eq!(events.len(), 1);
            assert!(events[0].contains(":unread:"));
            assert!(!prompt.contains("finished work"));
            acknowledge_jobs(&resumed, &session, &events);
            let event = format!("{session}:consumed:1");
            // Reconciliation writes a durable ack, not only an in-memory filter.
            resumed.shutdown().await.unwrap();
            let config = resumed.config.clone();
            drop(resumed);
            let mut reopened =
                Application::open(config, std::env::current_exe().unwrap(), Some(&session))
                    .await
                    .unwrap();
            assert!(
                spore_harness::acks::job_events(reopened.display_records())
                    .contains(event.as_str())
            );
            assert!(job_follow(&reopened, 0).await.unwrap().is_none());
            reopened.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn e1_one_completion_becomes_one_turn_and_stays_until_acknowledged() {
        let root = tempfile::tempdir().unwrap();
        let (mut app, _scratch) = app(root.path(), true).await;
        finished_job(&app, "build", "ship the fix").await;
        let follow = job_follow(&app, 0).await.unwrap().expect("one turn");
        let JobFollow::Turn { prompt, events } = follow else {
            panic!("expected a continuation turn")
        };
        assert!(prompt.contains("- Objective: ship the fix"));
        assert!(prompt.contains("<untrusted-job-output>"));
        assert_eq!(events, vec![format!("{}:build:1", app.session_id())]);
        // Claimed but not acknowledged: no second turn is scheduled.
        assert!(job_follow(&app, 1).await.unwrap().is_none());
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn e2_e3_e4_an_active_turn_login_compaction_or_side_question_blocks_dispatch() {
        assert!(job_dispatch_allowed(false, false, false, false, false));
        for (running, login, compacting, authenticating, side) in [
            (true, false, false, false, false),
            (false, true, false, false, false),
            (false, false, true, false, false),
            (false, false, false, true, false),
            (false, false, false, false, true),
        ] {
            assert!(
                !job_dispatch_allowed(running, login, compacting, authenticating, side),
                "{running} {login} {compacting} {authenticating} {side}"
            );
        }
    }

    #[tokio::test]
    async fn jc07_e3_ask_mode_holds_the_completion_until_the_user_acts() {
        let root = tempfile::tempdir().unwrap();
        let (mut app, _scratch) = app(root.path(), true).await;
        app.config.mode = spore_policy::Mode::Ask;
        finished_job(&app, "build", "needs approval").await;
        let follow = job_follow(&app, 0).await.unwrap().expect("hold");
        let JobFollow::Hold(reason) = follow else {
            panic!("ASK mode must not dispatch a turn")
        };
        assert!(reason.contains("ASK mode"), "{reason}");
        let jobs = app.job_handle().unwrap();
        let session = app.session_id().to_owned();
        // The event stays pending, so ACT mode delivers it once.
        assert_eq!(jobs.pending_continuations(&session).await.unwrap(), 1);
        app.config.mode = spore_policy::Mode::Act;
        assert!(matches!(
            job_follow(&app, 0).await.unwrap(),
            Some(JobFollow::Turn { .. })
        ));
    }

    #[tokio::test]
    async fn jc05_the_lifecycle_holds_delivers_once_and_respects_off_mode() {
        let root = tempfile::tempdir().unwrap();
        let (mut app, _scratch) = app(root.path(), true).await;
        // E1: a completion that arrives while the user works stays pending.
        app.config.mode = spore_policy::Mode::Ask;
        finished_job(&app, "build", "inspect the log").await;
        assert!(matches!(
            job_follow(&app, 0).await.unwrap(),
            Some(JobFollow::Hold(_))
        ));
        let jobs = app.job_handle().unwrap();
        let session = app.session_id().to_owned();
        assert_eq!(jobs.pending_continuations(&session).await.unwrap(), 1);
        // E3: the user returns. Exactly one client schedules the continuation.
        app.config.mode = spore_policy::Mode::Act;
        assert!(matches!(
            job_follow(&app, 0).await.unwrap(),
            Some(JobFollow::Turn { .. })
        ));
        assert_eq!(jobs.pending_continuations(&session).await.unwrap(), 0);
        assert!(job_follow(&app, 0).await.unwrap().is_none());
        // E6: off mode renders the approved block, consumes the event, and
        // returns no turn that could start a model request.
        app.config.automatic_job_response = false;
        finished_job(&app, "lint", "check the styles").await;
        let follow = job_follow(&app, 0).await.unwrap().expect("block");
        let JobFollow::Block(text) = follow else {
            panic!("off mode must not dispatch a turn")
        };
        assert!(text.starts_with("The job lint finished with status succeeded."));
        assert!(job_follow(&app, 0).await.unwrap().is_none());
        assert_eq!(jobs.pending_continuations(&session).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn e4_the_chain_limit_pauses_the_event_instead_of_looping() {
        let root = tempfile::tempdir().unwrap();
        let (app, _scratch) = app(root.path(), true).await;
        finished_job(&app, "build", "bounded chain").await;
        let follow = job_follow(&app, spore_harness::jobs::MAX_CHAIN_TURNS)
            .await
            .unwrap()
            .expect("limit");
        assert!(matches!(follow, JobFollow::Limit(1)));
        let jobs = app.job_handle().unwrap();
        let session = app.session_id().to_owned();
        assert_eq!(jobs.pending_continuations(&session).await.unwrap(), 0);
        // The record stays readable after the pause.
        assert_eq!(jobs.list(&session).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn e7_off_mode_renders_the_approved_block_and_consumes_the_event() {
        let root = tempfile::tempdir().unwrap();
        let (app, _scratch) = app(root.path(), false).await;
        finished_job(&app, "build", "inspect the log").await;
        let follow = job_follow(&app, 0).await.unwrap().expect("block");
        let JobFollow::Block(text) = follow else {
            panic!("expected an off-mode block")
        };
        assert!(text.starts_with("The job build finished with status succeeded."));
        assert!(text.contains("- Job objective: inspect the log"));
        assert!(text.contains("Next steps: Acknowledge the job and ask to analyze the result"));
        // The event was consumed with the block, so enabling later is quiet.
        assert!(job_follow(&app, 0).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn e1_same_objective_completions_coalesce_into_one_bounded_turn() {
        let root = tempfile::tempdir().unwrap();
        let (app, _scratch) = app(root.path(), true).await;
        for id in ["one", "two", "three", "four"] {
            finished_job(&app, id, "shared objective").await;
        }
        let follow = job_follow(&app, 0).await.unwrap().expect("batch");
        let JobFollow::Turn { prompt, events } = follow else {
            panic!("expected a batch turn")
        };
        assert_eq!(events.len(), spore_harness::jobs::MAX_BATCH_EVENTS);
        assert!(prompt.starts_with("3 jobs finished for the same objective."));
        for id in ["one", "two", "three"] {
            assert!(prompt.contains(&format!("Job {id} finished")), "{id}");
        }
        assert!(
            !prompt.contains("Job four finished"),
            "the batch stays bounded"
        );
        assert!(prompt.len() <= spore_harness::jobs::MAX_BATCH_BYTES);
        // The fourth completion waits for the next turn.
        let jobs = app.job_handle().unwrap();
        let session = app.session_id().to_owned();
        assert_eq!(jobs.pending_continuations(&session).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn e2_a_different_objective_never_joins_the_batch() {
        let root = tempfile::tempdir().unwrap();
        let (app, _scratch) = app(root.path(), true).await;
        finished_job(&app, "first", "objective one").await;
        finished_job(&app, "second", "objective two").await;
        let follow = job_follow(&app, 0).await.unwrap().expect("first batch");
        let JobFollow::Turn { prompt, events } = follow else {
            panic!("expected a turn")
        };
        assert_eq!(events.len(), 1);
        assert!(prompt.contains("- Objective: objective one"));
        assert!(!prompt.contains("objective two"));
        // The other objective keeps its own event.
        let next = job_follow(&app, 1).await.unwrap().expect("second batch");
        let JobFollow::Turn { prompt, events } = next else {
            panic!("expected the second turn")
        };
        assert_eq!(events.len(), 1);
        assert!(prompt.contains("- Objective: objective two"));
    }

    #[tokio::test]
    async fn e3_a_job_started_by_a_continuation_keeps_the_chain_counter() {
        let root = tempfile::tempdir().unwrap();
        let (app, _scratch) = app(root.path(), true).await;
        finished_job(&app, "first", "chain objective").await;
        assert!(matches!(
            job_follow(&app, 0).await.unwrap(),
            Some(JobFollow::Turn { .. })
        ));
        // The turn started by that dispatch runs at chain 1. A job it starts
        // completes at the same counter, so it still continues.
        finished_job(&app, "second", "chain objective").await;
        assert!(matches!(
            job_follow(&app, 1).await.unwrap(),
            Some(JobFollow::Turn { .. })
        ));
        // At the limit the same event pauses instead.
        finished_job(&app, "third", "chain objective").await;
        assert!(matches!(
            job_follow(&app, spore_harness::jobs::MAX_CHAIN_TURNS)
                .await
                .unwrap(),
            Some(JobFollow::Limit(1))
        ));
    }

    #[tokio::test]
    async fn e4_an_exit_zero_job_never_completes_the_objective() {
        let root = tempfile::tempdir().unwrap();
        let (app, _scratch) = app(root.path(), true).await;
        let goals = spore_harness::goals::Goals::for_session(
            app.config.state_dir.clone(),
            app.session_id(),
        )
        .unwrap();
        assert!(goals.load().unwrap().is_none());
        finished_job(&app, "build", "measured objective").await;
        let follow = job_follow(&app, 0).await.unwrap().expect("turn");
        let JobFollow::Turn { prompt, .. } = follow else {
            panic!("expected a turn")
        };
        assert!(prompt.contains("status succeeded"));
        // The harness reports the result; only the model or the user settles a goal.
        assert!(goals.load().unwrap().is_none());
    }

    #[tokio::test]
    async fn e5_terminal_states_stay_distinct_with_one_event_each() {
        let root = tempfile::tempdir().unwrap();
        let (app, _scratch) = app(root.path(), true).await;
        let jobs = app.job_handle().unwrap();
        let session = app.session_id().to_owned();
        jobs.start_with_intent(
            &session,
            "bad",
            "exit 3",
            5_000,
            Some(intent("failing objective")),
        )
        .await
        .unwrap();
        jobs.wait(
            &session,
            "bad",
            5_000,
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
        let follow = job_follow(&app, 0).await.unwrap().expect("turn");
        let JobFollow::Turn { prompt, events } = follow else {
            panic!("expected a turn")
        };
        assert_eq!(events.len(), 1, "one generation, one event");
        assert!(prompt.contains("finished with status failed"), "{prompt}");
        assert_eq!(
            job_status_word(spore_protocol::JobStatus::Cancelled),
            "cancelled"
        );
        assert_eq!(
            job_status_word(spore_protocol::JobStatus::Interrupted),
            "interrupted"
        );
        assert_eq!(jobs.pending_continuations(&session).await.unwrap(), 0);
    }

    #[test]
    fn e6_the_setting_defaults_on_and_accepts_an_explicit_false() {
        assert!(Config::default().automatic_job_response);
        let saved: Config =
            serde_json::from_value(json!({"automatic_job_response":false})).unwrap();
        assert!(!saved.automatic_job_response);
        let update = spore_protocol::settings::Update {
            revision: 1,
            changes: std::collections::BTreeMap::from([(
                "automatic_job_response".to_string(),
                json!("yes"),
            )]),
        };
        assert!(update.validate().is_err());
        let valid = spore_protocol::settings::Update {
            revision: 1,
            changes: std::collections::BTreeMap::from([(
                "automatic_job_response".to_string(),
                json!(false),
            )]),
        };
        valid.validate().unwrap();
    }
}
