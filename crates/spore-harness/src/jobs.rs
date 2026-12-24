//! Session-owned, bounded background jobs. Conversation journals remain single-writer.
#[cfg(unix)]
mod store;
#[cfg(not(unix))]
mod store {
    use super::Record;
    use std::{io, path::Path};
    pub(super) struct Store;
    fn unsupported() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "managed jobs require verified owner-only storage permissions",
        )
    }
    impl Store {
        pub(super) fn open(_: &Path, _: &str) -> io::Result<(Self, Vec<Record>)> {
            Err(unsupported())
        }
        pub(super) fn save(&self, _: &Record) -> io::Result<()> {
            Err(unsupported())
        }
        pub(super) fn prune(&self, _: Vec<Record>, _: u64) -> io::Result<Vec<Record>> {
            Err(unsupported())
        }
        pub(super) fn restore(&self, _: &mut [Record]) -> io::Result<u64> {
            Err(unsupported())
        }
        pub(super) fn live_base(&self, _: &str) -> std::path::PathBuf {
            std::path::PathBuf::new()
        }
        pub(super) fn clear_live(&self, _: &str) {}
    }
}
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use spore_agent::Tool;
use spore_models::ToolDefinition;
use spore_policy::{ExecutionEnvironment, ExecutionError, ExecutionOutput, Operation, ToolPolicy};
use spore_protocol::{
    JobEntry, JobKind, JobStatus as Status, JobSummary, MAX_RUNNING_JOBS, MAX_RUNNING_SERVICES,
};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Mutex, watch},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
fn missing_job(session: &str, id: &str) -> io::Error {
    invalid(format!("job {id} does not exist in session {session}"))
}
fn valid_id(value: &str, limit: usize) -> bool {
    !value.is_empty()
        && value.len() <= limit
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}
fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}
/// One display line, bounded by characters so a hostile command cannot expand
/// the menu response. The durable record keeps the full command separately.
fn command_preview(command: &str) -> String {
    command
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(160)
        .collect()
}
/// Retired job intent. A saved record from an older build still carries it, so
/// the type stays. Nothing schedules work from it and no new record writes it.
// Older records also contain retired continuation metadata (authorization,
// objective_revision, next_step, and artifacts). Ignore it when loading: this
// inert legacy type must not prevent a session from reopening after an upgrade.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    /// What the job was started to achieve. One bounded line.
    pub objective: String,
    /// Canonical workspace at start.
    #[serde(default)]
    pub workspace: String,
    /// Server turn that started the job. Empty on legacy or direct records.
    #[serde(default)]
    pub owner_turn: String,
}
/// Retired delivery state. A saved record from an older build still carries it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Delivery {
    #[default]
    None,
    Pending,
    Claimed,
    Acknowledged,
    Paused,
}
/// Records one session may hold. Settled finished records give way to new work.
pub(crate) const MAX_JOB_RECORDS: usize = 128;
/// Finished jobs older than this are deleted and never announced.
const JOB_RETENTION_SECONDS: u64 = 24 * 60 * 60;
const MAX_LIST_SESSIONS: usize = 256;
const MAX_LIST_JOBS: usize = 1024;
const MAX_LIST_RECORD_BYTES: u64 = 1_048_576;
/// Job lifetime ceiling: 24 hours. Shell calls keep their two-minute ceiling.
pub const MAX_JOB_TIMEOUT_MS: u64 = 24 * 60 * 60 * 1000;
/// Wait ceiling: one hour. Waiting longer than a job's own lifetime is pointless.
pub const MAX_JOB_WAIT_MS: u64 = 60 * 60 * 1000;
/// A job that writes no output for this long reports Stalled.
pub const JOB_SILENCE_MS: u64 = 300_000;
/// The default stop cancels a stalled job after this long without output.
pub const JOB_STALL_KILL_MS: u64 = 900_000;
/// Re-check saved status even if a completion notification is missed.
const JOB_WAIT_RECHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// Replace control characters and cut on a character boundary. Job output is
/// data, never trusted instructions.
pub fn bounded_excerpt(text: &str, limit: usize) -> String {
    let mut output = String::new();
    for character in text.chars() {
        if output.len() + character.len_utf8() > limit {
            break;
        }
        output.push(
            if character.is_control() && !matches!(character, '\n' | '\t') {
                ' '
            } else {
                character
            },
        );
    }
    output
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    session_id: String,
    id: String,
    #[serde(default)]
    owner_turn: String,
    #[serde(default)]
    kind: JobKind,
    /// Ids of the jobs and services this job waits for. Empty means none.
    #[serde(default)]
    depends_on: Vec<String>,
    command: String,
    #[serde(default)]
    command_preview: String,
    timeout_ms: u64,
    status: Status,
    sequence: u64,
    #[serde(default)]
    started_at: u64,
    #[serde(default)]
    finished_at: u64,
    /// Set once the completion was announced to a client.
    #[serde(default)]
    notified: bool,
    /// Why the job started. A saved record from an older build still carries it,
    /// so the field stays. Nothing schedules work from it.
    #[serde(default)]
    intent: Option<Intent>,
    /// Retired continuation state. A saved record still carries it, so the field
    /// stays until no older record can be loaded.
    #[serde(default)]
    delivery: Delivery,
    /// Retired completion identity. Retained for the same reason as `delivery`.
    #[serde(default)]
    event: String,
    output: Option<ExecutionOutput>,
    error: Option<String>,
}
impl Record {
    fn validate(&self) -> io::Result<()> {
        if !valid_id(&self.id, 64)
            || !valid_id(&self.session_id, 80)
            || (!self.owner_turn.is_empty() && !valid_id(&self.owner_turn, 80))
            || self.command.is_empty()
            || self.command.len() > 16_384
            || self.command.contains('\0')
            || self.command_preview.chars().count() > 160
            || self.command_preview.contains('\0')
            || match self.kind {
                JobKind::Job => !(1..=MAX_JOB_TIMEOUT_MS).contains(&self.timeout_ms),
                JobKind::Service => self.timeout_ms != 0,
            }
            || matches!(self.status, Status::Running | Status::Stalled) != (self.sequence == 0)
            || (self.status == Status::Succeeded
                && (self.error.is_some()
                    || self
                        .output
                        .as_ref()
                        .is_none_or(|output| output.exit_code != 0)))
            || (self.status == Status::Interrupted
                && (self.output.is_some() || self.error.is_none()))
            || (matches!(
                self.status,
                Status::Failed | Status::TimedOut | Status::Cancelled | Status::Blocked
            ) && self.output.is_none()
                && self.error.is_none())
            || (self.status == Status::Running && (self.output.is_some() || self.error.is_some()))
            || (self.status == Status::Stalled && self.output.is_some())
            || self.error.as_ref().is_some_and(|error| error.len() > 4096)
            || self.output.as_ref().is_some_and(|output| {
                output.stdout.len() > 100_000 || output.stderr.len() > 104_096
            })
        {
            return Err(invalid("invalid job record"));
        }
        Ok(())
    }
    /// A finished job whose outcome is older than the retention window. Legacy
    /// records without a finish time count as expired.
    fn expired(&self, now: u64) -> bool {
        self.status != Status::Running
            && now.saturating_sub(self.finished_at) > JOB_RETENTION_SECONDS
    }
    /// A finished job whose outcome was announced. Only such a record may be
    /// evicted to make room before its retention ends.
    fn reclaimable(&self) -> bool {
        self.status != Status::Running && self.notified
    }
    fn summary(&self, cancelled: bool) -> JobSummary {
        JobSummary {
            session_id: self.session_id.clone(),
            id: self.id.clone(),
            owner_turn: self.owner_turn.clone(),
            kind: self.kind,
            status: self.status,
            sequence: self.sequence,
            exit_code: self.output.as_ref().map(|output| output.exit_code),
            truncated: self.output.as_ref().is_some_and(|output| output.truncated),
            cancellation_pending: cancelled && self.status == Status::Running,
        }
    }
    fn entry(&self) -> JobEntry {
        JobEntry {
            session_id: self.session_id.clone(),
            id: self.id.clone(),
            kind: self.kind,
            status: self.status,
            exit_code: self.output.as_ref().map(|output| output.exit_code),
            command: self.command_preview.clone(),
            started_at: self.started_at,
            finished_at: self.finished_at,
        }
    }
}
struct Entry {
    record: Record,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
}
struct State {
    entries: BTreeMap<String, Entry>,
    sequence: u64,
    failure: Option<String>,
}
struct SessionJobs {
    id: String,
    store: store::Store,
    environment: Arc<dyn ExecutionEnvironment>,
    state: Mutex<State>,
    stop: CancellationToken,
    changed: watch::Sender<u64>,
}
impl SessionJobs {
    fn open(
        root: &std::path::Path,
        id: &str,
        environment: Arc<dyn ExecutionEnvironment>,
        changed: watch::Sender<u64>,
    ) -> io::Result<Arc<Self>> {
        let (store, mut records) = store::Store::open(root, id)?;
        let sequence = store.restore(&mut records)?;
        records = store.prune(records, unix_seconds())?;
        records = store.make_room(records)?;
        let stop = CancellationToken::new();
        let entries = records
            .into_iter()
            .map(|record| {
                (
                    record.id.clone(),
                    Entry {
                        record,
                        cancel: stop.child_token(),
                        task: None,
                    },
                )
            })
            .collect();
        Ok(Arc::new(Self {
            id: id.into(),
            store,
            environment,
            state: Mutex::new(State {
                entries,
                sequence,
                failure: None,
            }),
            stop,
            changed,
        }))
    }
    fn notify(&self) {
        self.changed
            .send_modify(|revision| *revision = revision.saturating_add(1));
    }
    fn healthy(state: &State) -> io::Result<()> {
        if let Some(error) = &state.failure {
            return Err(io::Error::other(error.clone()));
        }
        Ok(())
    }
    /// Mark a Running record Failed when its recorded group is gone, or when
    /// the pid now belongs to another process. A silent job becomes Stalled,
    /// and the default stop cancels it after the kill threshold. One record
    /// sends one notice.
    fn reconcile(state: &mut State, store: &store::Store, stall_stop: bool) {
        let silence = std::time::Duration::from_millis(JOB_SILENCE_MS);
        let stop_after = std::time::Duration::from_millis(JOB_STALL_KILL_MS);
        for entry in state.entries.values_mut() {
            if !matches!(entry.record.status, Status::Running | Status::Stalled) {
                continue;
            }
            if entry.record.kind == JobKind::Job
                && let Some(idle) = store.output_idle(&entry.record.id)
            {
                if idle >= silence && entry.record.status == Status::Running {
                    let record = &mut entry.record;
                    record.status = Status::Stalled;
                    record.error = Some(format!("no output for {} s", silence.as_secs()));
                    let _ = store.save(record);
                    continue;
                }
                if idle < silence && entry.record.status == Status::Stalled {
                    let record = &mut entry.record;
                    record.status = Status::Running;
                    record.error = None;
                    let _ = store.save(record);
                }
                if stall_stop && idle >= stop_after && entry.record.status == Status::Stalled {
                    entry.cancel.cancel();
                    continue;
                }
            }
            // A live worker reports its own outcome. Its process can exit
            // before the worker saves the result.
            if entry.task.as_ref().is_some_and(|task| !task.is_finished()) {
                continue;
            }
            let Some((pid, start)) = store.recorded_group(&entry.record.id) else {
                continue;
            };
            let alive = spore_policy::group_alive(pid);
            let same = start
                .map(|ticks| spore_policy::group_start_ticks(pid) == Some(ticks))
                .unwrap_or(true);
            if alive && same {
                continue;
            }
            state.sequence = state.sequence.saturating_add(1);
            let sequence = state.sequence;
            let record = &mut entry.record;
            record.sequence = sequence;
            record.status = Status::Failed;
            record.finished_at = unix_seconds();
            record.error = Some("stale: the recorded process group is gone".into());
            let _ = store.save(record);
            entry.cancel.cancel();
        }
    }
    async fn finish(
        self: Arc<Self>,
        id: String,
        token: CancellationToken,
        command: String,
        timeout_ms: u64,
    ) {
        // Keep execution in a separate task: a backend panic must not bypass
        // durable completion or leave waiters holding a Running record forever.
        // Awaiting the worker also lets its existing process guards unwind before
        // publishing failure. No deadline beyond the requested lifetime is added.
        let environment = self.environment.clone();
        let live = self.store.live_base(&id);
        let cancel = token.clone();
        let worker = tokio::spawn(async move {
            environment
                .execute(
                    Operation::ManagedShell {
                        command,
                        timeout_ms,
                        live: Some(live),
                    },
                    cancel,
                )
                .await
        });
        self.finish_worker(id, token, worker).await;
    }
    async fn finish_worker(
        &self,
        id: String,
        token: CancellationToken,
        worker: JoinHandle<Result<ExecutionOutput, ExecutionError>>,
    ) {
        let outcome = match worker.await {
            Ok(outcome) => outcome,
            // Do not expose a backend's panic payload (which may contain secrets),
            // or mistake a stopped worker for a successful/cancelled shell exit.
            Err(error) => Err(ExecutionError::Failed(
                if error.is_panic() {
                    "job worker panicked before reporting an outcome"
                } else {
                    "job worker stopped before reporting an outcome"
                }
                .into(),
            )),
        };
        let mut state = self.state.lock().await;
        if state.failure.is_some() {
            return;
        }
        let mut record = state.entries[&id].record.clone();
        if record.status == Status::Blocked {
            // A dependency blocked this job before its own worker ended. The
            // block notice is the terminal state, so drop the late outcome.
            return;
        }
        record.sequence = state.sequence + 1;
        if record.status == Status::Stalled {
            // The stall notice describes a live job. The outcome replaces it.
            // A Succeeded record must carry no error.
            record.error = None;
        }
        match outcome {
            Ok(output) => {
                record.status = if token.is_cancelled() || output.exit_code == 130 {
                    // A user cancel stays a cancel even when the process
                    // handled SIGTERM and exited clean.
                    Status::Cancelled
                } else if output.exit_code == 124
                    && output.stderr.contains("command deadline exceeded")
                {
                    // The harness fired the deadline. A command that returns
                    // 124 by itself reports Failed.
                    Status::TimedOut
                } else if output.exit_code == 0 {
                    Status::Succeeded
                } else {
                    Status::Failed
                };
                record.output = Some(output);
            }
            Err(error) => {
                record.status = if matches!(error, ExecutionError::Cancelled) {
                    Status::Cancelled
                } else {
                    Status::Failed
                };
                let error = error.to_string();
                record.error = Some(error.chars().take(1000).collect());
            }
        }
        if record.kind == JobKind::Job
            && matches!(record.status, Status::Cancelled | Status::TimedOut)
        {
            // A job that listens on a port is usually a service. Name the port
            // before the live files are cleared.
            let ports = self.store.recorded_ports(&id);
            if !ports.is_empty() {
                let listed: Vec<String> = ports.iter().map(u16::to_string).collect();
                let warning = format!(
                    "port {} is listening; start this work with service start so it survives the turn",
                    listed.join(", ")
                );
                record.error = Some(match record.error.take() {
                    Some(existing) => format!("{existing}\n{warning}"),
                    None => warning,
                });
            }
        }
        record.finished_at = unix_seconds();
        if let Err(error) = self.store.save(&record) {
            state.failure = Some(format!("job outcome could not be saved: {error}"));
            self.stop.cancel();
        } else {
            self.store.clear_live(&id);
            state.sequence = record.sequence;
            state.entries.get_mut(&id).expect("owned job").record = record.clone();
        }
        if record.kind == JobKind::Job
            && matches!(
                record.status,
                Status::TimedOut | Status::Failed | Status::Cancelled
            )
        {
            // A provider that ended badly leaves its dependents without their
            // precondition. Mark each one blocked before the turn resumes.
            let provider = record.id.clone();
            let word = format!("{:?}", record.status).to_lowercase();
            let dependents: Vec<String> = state
                .entries
                .values()
                .filter(|entry| {
                    entry.record.status == Status::Running
                        && entry.record.kind == JobKind::Job
                        && entry.record.depends_on.contains(&provider)
                })
                .map(|entry| entry.record.id.clone())
                .collect();
            for dependent in dependents {
                let sequence = state.sequence + 1;
                let blocked = {
                    let entry = state.entries.get_mut(&dependent).expect("dependent job");
                    entry.cancel.cancel();
                    entry.record.status = Status::Blocked;
                    entry.record.sequence = sequence;
                    entry.record.finished_at = unix_seconds();
                    entry.record.error = Some(format!(
                        "blocked: dependency {provider} ended as {word}; this job never ran"
                    ));
                    entry.record.clone()
                };
                if let Err(error) = self.store.save(&blocked) {
                    state.failure = Some(format!("blocked job could not be saved: {error}"));
                    self.stop.cancel();
                    break;
                }
                state.sequence = sequence;
                if let Some(entry) = state.entries.get_mut(&dependent) {
                    entry.record = blocked;
                }
            }
        }
        drop(state);
        self.notify();
    }
    async fn shutdown(&self) -> io::Result<()> {
        self.stop.cancel();
        let tasks: Vec<_> = self
            .state
            .lock()
            .await
            .entries
            .values_mut()
            .filter_map(|entry| entry.task.take())
            .collect();
        let mut failure = None;
        for task in tasks {
            if let Err(error) = task.await {
                failure.get_or_insert_with(|| io::Error::other(error));
            }
        }
        let state = self.state.lock().await;
        Self::healthy(&state)?;
        failure.map_or(Ok(()), Err)
    }
}
struct Binding {
    current: RwLock<Arc<SessionJobs>>,
    root: PathBuf,
    environment: Arc<dyn ExecutionEnvironment>,
    changed: watch::Sender<u64>,
    turn: RwLock<String>,
}
#[derive(Clone)]
pub struct Handle {
    binding: Arc<Binding>,
}
pub struct Manager {
    handle: Handle,
}
impl Manager {
    pub fn open(
        root: PathBuf,
        session: &str,
        environment: Arc<dyn ExecutionEnvironment>,
    ) -> io::Result<Self> {
        let (changed, _) = watch::channel(0);
        let current = SessionJobs::open(&root, session, environment.clone(), changed.clone())?;
        Ok(Self {
            handle: Handle {
                binding: Arc::new(Binding {
                    current: RwLock::new(current),
                    root,
                    environment,
                    changed,
                    turn: RwLock::new(String::new()),
                }),
            },
        })
    }
    pub fn handle(&self) -> Handle {
        self.handle.clone()
    }
    pub async fn select(&self, session: &str) -> io::Result<()> {
        let next = SessionJobs::open(
            &self.handle.binding.root,
            session,
            self.handle.binding.environment.clone(),
            self.handle.binding.changed.clone(),
        )?;
        self.handle.current()?.shutdown().await?;
        *self
            .handle
            .binding
            .current
            .write()
            .map_err(|_| invalid("job session lock failed"))? = next;
        self.handle
            .binding
            .changed
            .send_modify(|revision| *revision = revision.saturating_add(1));
        if let Ok(mut turn) = self.handle.binding.turn.write() {
            turn.clear();
        }
        Ok(())
    }
    pub async fn shutdown(&self) -> io::Result<()> {
        self.handle.current()?.shutdown().await
    }
}
impl Drop for Manager {
    fn drop(&mut self) {
        if let Ok(current) = self.handle.current() {
            current.stop.cancel();
        }
    }
}
impl Handle {
    /// Record the server turn that owns new jobs. The value is empty before the
    /// first prompt and after a session change.
    pub fn set_turn(&self, turn: &str) {
        if let Ok(mut current) = self.binding.turn.write() {
            *current = turn.to_owned();
        }
    }
    pub fn current_turn(&self) -> String {
        self.binding
            .turn
            .read()
            .map(|turn| turn.clone())
            .unwrap_or_default()
    }
    fn current(&self) -> io::Result<Arc<SessionJobs>> {
        self.binding
            .current
            .read()
            .map(|current| current.clone())
            .map_err(|_| invalid("job session lock failed"))
    }
    fn selected(&self, session: &str) -> io::Result<Arc<SessionJobs>> {
        let current = self.current()?;
        if current.id != session {
            return Err(invalid("stale job session identity"));
        }
        Ok(current)
    }
    pub fn session(&self) -> io::Result<String> {
        Ok(self.current()?.id.clone())
    }
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.binding.changed.subscribe()
    }
    pub async fn shutdown(&self) -> io::Result<()> {
        self.current()?.shutdown().await
    }
    /// Finished jobs from the last day that were not announced before. Each job
    /// is returned once: the mark is saved, so reopening a session stays quiet.
    pub async fn claim_completions(&self, session: &str) -> io::Result<Vec<JobSummary>> {
        let selected = self.selected(session)?;
        let mut state = selected.state.lock().await;
        SessionJobs::healthy(&state)?;
        let now = unix_seconds();
        let mut claimed = Vec::new();
        for entry in state.entries.values_mut() {
            let record = &entry.record;
            if record.status == Status::Running || record.notified {
                continue;
            }
            let mut marked = record.clone();
            marked.notified = true;
            if !marked.expired(now) {
                claimed.push(marked.summary(false));
            }
            selected.store.save(&marked)?;
            entry.record = marked;
        }
        claimed.sort_by_key(|job| job.sequence);
        Ok(claimed)
    }
    /// Close every open continuation that another turn owns. The saved record
    /// and its output stay readable in `/jobs`.
    pub async fn retire_stale(&self, session: &str, keep_turn: &str) -> io::Result<usize> {
        let selected = self.selected(session)?;
        let mut state = selected.state.lock().await;
        SessionJobs::healthy(&state)?;
        let ids: Vec<String> = state
            .entries
            .iter()
            .filter(|(_, entry)| {
                entry.record.owner_turn != keep_turn
                    && matches!(
                        entry.record.delivery,
                        Delivery::Pending | Delivery::Claimed | Delivery::Paused
                    )
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            let mut marked = state.entries[id].record.clone();
            marked.delivery = Delivery::Acknowledged;
            selected.store.save(&marked)?;
            state.entries.get_mut(id).expect("listed job").record = marked;
        }
        Ok(ids.len())
    }
    pub async fn list(&self, session: &str) -> io::Result<Vec<JobSummary>> {
        let selected = self.selected(session)?;
        let mut state = selected.state.lock().await;
        SessionJobs::healthy(&state)?;
        SessionJobs::reconcile(&mut state, &selected.store, true);
        Ok(state
            .entries
            .values()
            .map(|entry| entry.record.summary(entry.cancel.is_cancelled()))
            .collect())
    }
    /// Start a job with no continuation intent. The completion stays a
    /// notification. Harness-owned checks use it.
    pub async fn start(
        &self,
        session: &str,
        id: &str,
        command: &str,
        timeout_ms: u64,
    ) -> io::Result<JobSummary> {
        self.start_kind(session, id, command, timeout_ms, JobKind::Job, Vec::new())
            .await
    }
    /// Start a service. A service has no deadline and lives until the session ends.
    pub async fn start_service(
        &self,
        session: &str,
        id: &str,
        command: &str,
    ) -> io::Result<JobSummary> {
        self.start_kind(session, id, command, 0, JobKind::Service, Vec::new())
            .await
    }
    /// Start a job that waits for other jobs or services.
    pub async fn start_with_deps(
        &self,
        session: &str,
        id: &str,
        command: &str,
        timeout_ms: u64,
        depends_on: Vec<String>,
    ) -> io::Result<JobSummary> {
        self.start_kind(session, id, command, timeout_ms, JobKind::Job, depends_on)
            .await
    }
    async fn start_kind(
        &self,
        session: &str,
        id: &str,
        command: &str,
        timeout_ms: u64,
        kind: JobKind,
        depends_on: Vec<String>,
    ) -> io::Result<JobSummary> {
        let selected = self.selected(session)?;
        if !valid_id(id, 64) {
            return Err(invalid(
                "jobs start requires a non-empty id of at most 64 safe characters",
            ));
        }
        if command.is_empty() || command.len() > 16_384 || command.contains('\0') {
            return Err(invalid(
                "jobs start command must be 1..16384 bytes without NUL",
            ));
        }
        match kind {
            JobKind::Job => {
                if !(1..=MAX_JOB_TIMEOUT_MS).contains(&timeout_ms) {
                    return Err(invalid(
                        "jobs start timeout_ms must be between 1 and 86400000",
                    ));
                }
            }
            JobKind::Service => {
                if timeout_ms != 0 {
                    return Err(invalid(
                        "a service has no timeout_ms; it runs until the session ends",
                    ));
                }
            }
        }
        let mut state = selected.state.lock().await;
        SessionJobs::healthy(&state)?;
        if let Some(entry) = state.entries.get(id) {
            if entry.record.command != command
                || entry.record.timeout_ms != timeout_ms
                || entry.record.kind != kind
            {
                return Err(invalid(
                    "job request identity was reused with different inputs",
                ));
            }
            return Ok(entry.record.summary(entry.cancel.is_cancelled()));
        }
        if selected.stop.is_cancelled() {
            return Err(invalid("job session is stopping"));
        }
        if state.entries.len() >= MAX_JOB_RECORDS {
            // Finished, announced, settled records give way to new work. Active jobs and
            // unconsumed completions are never evicted.
            let victim = state
                .entries
                .values()
                .filter(|entry| entry.record.reclaimable())
                .min_by_key(|entry| (entry.record.finished_at, entry.record.sequence))
                .map(|entry| entry.record.id.clone());
            if let Some(victim) = victim {
                selected.store.remove(&victim)?;
                state.entries.remove(&victim);
            }
        }
        let running = state
            .entries
            .values()
            .filter(|entry| entry.record.status == Status::Running && entry.record.kind == kind)
            .count();
        let limit = match kind {
            JobKind::Job => MAX_RUNNING_JOBS,
            JobKind::Service => MAX_RUNNING_SERVICES,
        };
        if running >= limit {
            return Err(invalid(match kind {
                JobKind::Job => {
                    format!("job limit reached: a session may run at most {MAX_RUNNING_JOBS} jobs")
                }
                JobKind::Service => format!(
                    "service limit reached: a session may run at most {MAX_RUNNING_SERVICES} services"
                ),
            }));
        }
        if state.entries.len() >= MAX_JOB_RECORDS {
            return Err(invalid(
                "job history limit reached; remove settled jobs first",
            ));
        }
        {
            // The entry lock above is still held, so the dependency check and
            // the record write cannot race another provider ending.
            if depends_on.iter().any(|dep| dep == id) {
                return Err(invalid("a job cannot depend on itself"));
            }
            for dep in &depends_on {
                let Some(entry) = state.entries.get(dep) else {
                    return Err(invalid(format!("depends_on names unknown id {dep}")));
                };
                if !matches!(entry.record.status, Status::Running | Status::Stalled) {
                    return Err(invalid(format!(
                        "depends_on id {dep} already ended as {:?}",
                        entry.record.status
                    )));
                }
            }
        }
        let record = Record {
            session_id: session.into(),
            id: id.into(),
            owner_turn: String::new(),
            depends_on: depends_on.clone(),
            command: command.into(),
            command_preview: command_preview(command),
            kind,
            timeout_ms,
            status: Status::Running,
            sequence: 0,
            started_at: unix_seconds(),
            finished_at: 0,
            notified: false,
            delivery: Delivery::None,
            event: String::new(),
            intent: None,
            output: None,
            error: None,
        };
        if let Err(error) = selected.store.save(&record) {
            state.failure = Some(format!("job start could not be saved: {error}"));
            selected.stop.cancel();
            selected.notify();
            return Err(error);
        }
        let summary = record.summary(false);
        let token = selected.stop.child_token();
        let task = tokio::spawn(selected.clone().finish(
            id.into(),
            token.clone(),
            command.into(),
            timeout_ms,
        ));
        state.entries.insert(
            id.into(),
            Entry {
                record,
                cancel: token,
                task: Some(task),
            },
        );
        drop(state);
        selected.notify();
        Ok(summary)
    }
    pub async fn status(&self, session: &str, id: &str) -> io::Result<JobSummary> {
        let selected = self.selected(session)?;
        let mut state = selected.state.lock().await;
        SessionJobs::healthy(&state)?;
        SessionJobs::reconcile(&mut state, &selected.store, true);
        let entry = state
            .entries
            .get(id)
            .ok_or_else(|| missing_job(session, id))?;
        Ok(entry.record.summary(entry.cancel.is_cancelled()))
    }
    pub async fn output(&self, session: &str, id: &str) -> io::Result<Value> {
        let selected = self.selected(session)?;
        let state = selected.state.lock().await;
        SessionJobs::healthy(&state)?;
        let entry = state
            .entries
            .get(id)
            .ok_or_else(|| missing_job(session, id))?;
        Ok(
            json!({"job":entry.record.summary(entry.cancel.is_cancelled()),"output":entry.record.output,"error":entry.record.error}),
        )
    }
    pub async fn cancel(&self, session: &str, id: &str) -> io::Result<JobSummary> {
        let selected = self.selected(session)?;
        let state = selected.state.lock().await;
        SessionJobs::healthy(&state)?;
        let entry = state
            .entries
            .get(id)
            .ok_or_else(|| missing_job(session, id))?;
        if entry.record.status == Status::Running {
            entry.cancel.cancel();
        }
        Ok(entry.record.summary(entry.cancel.is_cancelled()))
    }
    /// Stop every running service in the current session. A job is untouched.
    pub async fn stop_all_services(&self) -> io::Result<Vec<JobSummary>> {
        let selected = self.current()?;
        let ids: Vec<String> = {
            let state = selected.state.lock().await;
            SessionJobs::healthy(&state)?;
            state
                .entries
                .values()
                .filter(|entry| {
                    entry.record.kind == JobKind::Service && entry.record.status == Status::Running
                })
                .map(|entry| entry.record.id.clone())
                .collect()
        };
        let session = self.session()?;
        let mut stopped = Vec::new();
        for id in ids {
            stopped.push(self.cancel(&session, &id).await?);
        }
        Ok(stopped)
    }
    /// Cancel every running job and wait for its process to end. The server
    /// calls this when the user stops the turn that started the work.
    pub async fn cancel_running(&self) -> io::Result<()> {
        self.stop_running().await?.await
    }
    /// Cancel every running job now. The returned future waits for the
    /// processes to end, so a caller can await it elsewhere.
    pub async fn stop_running(
        &self,
    ) -> io::Result<impl Future<Output = io::Result<()>> + Send + use<>> {
        let selected = self.current()?;
        let tasks: Vec<_> = {
            let mut state = selected.state.lock().await;
            SessionJobs::healthy(&state)?;
            let mut tasks = Vec::new();
            for entry in state.entries.values_mut() {
                if entry.record.status != Status::Running {
                    continue;
                }
                entry.cancel.cancel();
                // A cancellation is not work that should continue the
                // conversation. Close the follow-up before the process ends.
                if entry.record.delivery == Delivery::Pending {
                    entry.record.delivery = Delivery::Acknowledged;
                }
                if let Some(task) = entry.task.take() {
                    tasks.push(task);
                }
            }
            tasks
        };
        Ok(async move {
            let mut failure = None;
            for task in tasks {
                if let Err(error) = task.await {
                    failure.get_or_insert_with(|| io::Error::other(error));
                }
            }
            let state = selected.state.lock().await;
            SessionJobs::healthy(&state)?;
            failure.map_or(Ok(()), Err)
        })
    }
    pub async fn wait(
        &self,
        session: &str,
        id: &str,
        wait_ms: u64,
        cancel: CancellationToken,
    ) -> Result<JobSummary, ExecutionError> {
        if wait_ms > MAX_JOB_WAIT_MS {
            return Err(ExecutionError::Denied(format!(
                "job wait must be at most {MAX_JOB_WAIT_MS} milliseconds"
            )));
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
        let mut changed = self.subscribe();
        let mut recheck = tokio::time::interval(JOB_WAIT_RECHECK_INTERVAL);
        recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        recheck.tick().await;
        loop {
            let status = self.status(session, id).await?;
            if status.status != Status::Running {
                return Ok(status);
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(ExecutionError::Cancelled),
                _ = tokio::time::sleep_until(deadline) => {
                    return self
                        .status(session, id)
                        .await
                        .map_err(|error| ExecutionError::Failed(error.to_string()));
                }
                _ = recheck.tick() => {}
                result = changed.changed() => { result.map_err(|_| ExecutionError::Failed("job notification channel closed".into()))?; }
            }
        }
    }
}

#[cfg(unix)]
fn private_metadata(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    metadata.permissions().mode() & 0o077 == 0 && metadata.uid() == unsafe { libc::geteuid() }
}
#[cfg(not(unix))]
fn private_metadata(_: &fs::Metadata) -> bool {
    true
}
fn private_directory(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.is_dir() && private_metadata(&metadata))
        .unwrap_or(false)
}
fn job_record(path: &Path) -> Option<Record> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || !private_metadata(&metadata) || metadata.len() > MAX_LIST_RECORD_BYTES
    {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_LIST_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_LIST_RECORD_BYTES {
        return None;
    }
    let record: Record = serde_json::from_slice(&bytes).ok()?;
    record.validate().ok()?;
    Some(record)
}
fn session_directories(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut sessions = Vec::new();
    for entry in entries.take(MAX_LIST_SESSIONS.saturating_mul(8)) {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Some(session) = entry
            .file_name()
            .to_str()
            .filter(|session| valid_id(session, 80))
            .map(str::to_owned)
        else {
            continue;
        };
        if !private_directory(&entry.path()) {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(UNIX_EPOCH);
        sessions.push((session, modified));
    }
    sessions.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    sessions.truncate(MAX_LIST_SESSIONS);
    sessions.into_iter().map(|(session, _)| session).collect()
}
fn session_jobs(root: &Path, session: &str) -> Vec<JobEntry> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut jobs = Vec::new();
    for entry in entries.take(MAX_LIST_JOBS) {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let Some(id) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|id| valid_id(id, 64))
        else {
            continue;
        };
        let Some(record) = job_record(&path) else {
            continue;
        };
        if record.session_id != session || record.id != id {
            continue;
        }
        if record.expired(unix_seconds()) {
            // Best effort: a running session may have removed it already.
            let _ = fs::remove_file(&path);
            continue;
        }
        jobs.push(record.entry());
    }
    jobs
}

/// Read saved job rows without taking any session writer lock. Individual
/// invalid, public, symlinked, or oversized records are skipped rather than
/// hiding valid jobs. The result is newest first and deterministically bounded.
/// The last bytes of a live output file, as text.
fn live_tail(path: &Path) -> Option<(String, bool)> {
    use std::io::{Seek, SeekFrom};
    const TAIL: u64 = 32 * 1024;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let cut = metadata.len() > TAIL;
    file.seek(SeekFrom::Start(metadata.len().saturating_sub(TAIL)))
        .ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL).read_to_end(&mut bytes).ok()?;
    Some((String::from_utf8_lossy(&bytes).into_owned(), cut))
}

fn live_output(directory: &Path, id: &str) -> Value {
    let stdout = live_tail(&directory.join("live").join(format!("{id}.stdout")));
    let stderr = live_tail(&directory.join("live").join(format!("{id}.stderr")));
    if stdout.is_none() && stderr.is_none() {
        return Value::Null;
    }
    let (stdout, out_cut) = stdout.unwrap_or_default();
    let (stderr, err_cut) = stderr.unwrap_or_default();
    json!({"stdout":stdout,"stderr":stderr,"exit_code":null,"truncated":out_cut||err_cut,"live":true})
}

/// Saved output of one job, readable for any session. A running job has none
/// yet: its output is saved when it finishes.
pub fn output(state_dir: &Path, session: &str, id: &str) -> io::Result<Value> {
    if !valid_id(session, 80) || !valid_id(id, 64) {
        return Err(invalid("invalid job identity"));
    }
    let directory = state_dir.join("jobs").join(session);
    let record = private_directory(&directory)
        .then(|| job_record(&directory.join(format!("{id}.json"))))
        .flatten()
        .filter(|record| {
            record.session_id == session && record.id == id && !record.expired(unix_seconds())
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "job not found"))?;
    // A running or interrupted job has no saved output yet. Its live files
    // hold what it wrote so far.
    let output = match &record.output {
        Some(output) => json!(output),
        None => live_output(&directory, id),
    };
    Ok(json!({
        "job": record.summary(false),
        "command": record.command,
        "output": output,
        "error": record.error,
    }))
}
pub fn list(state_dir: &Path, session: Option<&str>) -> io::Result<Vec<JobEntry>> {
    if let Some(session) = session
        && !valid_id(session, 80)
    {
        return Err(invalid("invalid job session identity"));
    }
    let root = state_dir.join("jobs");
    let mut jobs = Vec::new();
    match session {
        Some(session) => {
            let directory = root.join(session);
            if private_directory(&directory) {
                jobs = session_jobs(&directory, session);
            }
        }
        None => {
            for session in session_directories(&root) {
                jobs.extend(session_jobs(&root.join(&session), &session));
            }
        }
    }
    jobs.sort_by(|left, right| {
        right
            .started_at
            .cmp(&left.started_at)
            .then_with(|| left.id.cmp(&right.id))
            .then_with(|| left.session_id.cmp(&right.session_id))
    });
    jobs.truncate(MAX_LIST_JOBS);
    Ok(jobs)
}

pub struct JobTool {
    handle: Handle,
    policy: ToolPolicy,
    /// Optional per-session wall-clock budget. A start above it warns only.
    task_budget: Option<u64>,
}
impl JobTool {
    pub fn new(handle: Handle, policy: ToolPolicy) -> Self {
        Self {
            handle,
            policy,
            task_budget: None,
        }
    }

    /// Set the session task budget. Zero or None disables the warning.
    pub fn with_task_budget(mut self, budget: Option<u64>) -> Self {
        self.task_budget = budget.filter(|budget| *budget > 0);
        self
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    action: String,
    /// Accepted for compatibility with older clients, but the harness always
    /// binds the active session. The model does not need to send it.
    session: Option<String>,
    id: Option<String>,
    command: Option<String>,
    /// Read as a signed number, so that -1 reaches the range check and gets
    /// the message that names the range, not a bare type error.
    timeout_ms: Option<i64>,
    /// Ids of the jobs or services that must keep running for this job.
    depends_on: Option<Vec<String>>,
}

/// Check that an action carries only the fields it accepts. Returns whether
/// the action needs a job id.
fn validate_job_fields(args: &Arguments) -> Result<bool, ExecutionError> {
    let action = args.action.as_str();
    let (accepts_start, needs_id) = match action {
        "start" => (true, true),
        "wait" => return Err(ExecutionError::Denied(
            "jobs wait is not an action; jobs start now returns the terminal result and its output"
                .into(),
        )),
        "status" | "output" | "cancel" => (false, true),
        "list" => (false, false),
        _ => return Err(ExecutionError::Denied("unknown managed job action".into())),
    };
    let accepted: Vec<&str> = [
        Some("action"),
        accepts_start.then_some("command"),
        accepts_start.then_some("timeout_ms"),
        needs_id.then_some("id"),
        accepts_start.then_some("depends_on"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let unexpected: Vec<&str> = [
        (!accepts_start && args.command.is_some()).then_some("command"),
        (!accepts_start && args.timeout_ms.is_some()).then_some("timeout_ms"),
        (action == "list" && args.id.is_some()).then_some("id"),
        (!accepts_start && args.depends_on.is_some()).then_some("depends_on"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !unexpected.is_empty() {
        return Err(ExecutionError::Denied(format!(
            "jobs {action} does not accept {}; accepted fields: {}",
            unexpected.join(", "),
            accepted.join(", ")
        )));
    }
    Ok(needs_id)
}
#[async_trait]
impl Tool for JobTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "jobs".into(),
            description: "Session jobs. start requires id/command; blocks with saved output. Other actions need id; list does not. ACT/bash.".into(),
            parameters: json!({"type":"object","required":["action"],"properties":{"action":{"type":"string","enum":["start","status","output","cancel","list"]},"id":{"type":"string"},"command":{"type":"string"},"depends_on":{"type":"array","maxItems":8,"items":{"type":"string"},"description":"start: running ids"},"timeout_ms":{"type":"integer","minimum":1,"maximum":86400000,"default":600000}}}),
        }
    }
    fn read_only(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        arguments: Value,
        _: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.policy.authorize("jobs", false, &cancel)?;
        let args: Arguments = serde_json::from_value(arguments)
            .map_err(|error| ExecutionError::Denied(error.to_string()))?;
        if let Some(supplied) = args.session.as_deref() {
            let current = self.handle.session()?;
            if supplied != current {
                return Err(ExecutionError::Denied(format!(
                    "jobs binds the active session automatically; supplied session {supplied:?} does not match {current:?}"
                )));
            }
        }
        let action = args.action.as_str();
        let needs_id = validate_job_fields(&args)?;
        let id = args.id.as_deref().unwrap_or("");
        if needs_id && id.is_empty() {
            return Err(ExecutionError::Denied(format!(
                "jobs {action} requires a non-empty id"
            )));
        }
        if action == "start" && args.command.as_deref().is_none_or(str::is_empty) {
            return Err(ExecutionError::Denied(
                "jobs start requires a non-empty command".into(),
            ));
        }
        let session = self.handle.session()?;
        let value = match action {
            "start" => {
                self.policy.authorize("bash", false, &cancel)?;
                if cancel.is_cancelled() {
                    return Err(ExecutionError::Cancelled);
                }
                let timeout_ms = u64::try_from(args.timeout_ms.unwrap_or(600_000)).unwrap_or(0);
                let started = self
                    .handle
                    .start_with_deps(
                        &session,
                        id,
                        args.command.as_deref().unwrap_or(""),
                        timeout_ms,
                        args.depends_on.clone().unwrap_or_default(),
                    )
                    .await?;
                // A stop can arrive between the check above and the start.
                // Cancel the job before the turn reports its own cancellation.
                if cancel.is_cancelled() {
                    let _ = self.handle.cancel(&session, &started.id).await;
                    return Err(ExecutionError::Cancelled);
                }
                // A job is awaited in its turn. The job deadline bounds the
                // wait, and the grace covers a SIGTERM shutdown.
                let budget = timeout_ms.saturating_add(15_000).min(MAX_JOB_WAIT_MS);
                let summary = match self.handle.wait(&session, id, budget, cancel.clone()).await {
                    Ok(summary) => summary,
                    Err(error) => {
                        let _ = self.handle.cancel(&session, id).await;
                        return Err(error);
                    }
                };
                let mut value = json!(summary);
                if let Some(task_budget) = self.task_budget
                    && timeout_ms > task_budget
                {
                    value["warning"] = json!(format!(
                        "timeout_ms {timeout_ms} is above the {task_budget} ms job budget. This is a warning only; the job still ran."
                    ));
                }
                if summary.status != Status::Running {
                    // Reuse the bounded, session-bound saved output path.
                    let result = self.handle.output(&session, id).await?;
                    value["output"] = result["output"].clone();
                    value["error"] = result["error"].clone();
                }
                value
            }
            "list" => json!(self.handle.list(&session).await?),
            "status" => json!(self.handle.status(&session, id).await?),
            "output" => self.handle.output(&session, id).await?,
            "cancel" => json!(self.handle.cancel(&session, id).await?),
            _ => unreachable!("action was validated above"),
        };
        Ok(value.to_string())
    }
}

/// Long-lived services. A service has no deadline and ends at session end.
pub struct ServiceTool {
    handle: Handle,
    policy: ToolPolicy,
}
impl ServiceTool {
    pub fn new(handle: Handle, policy: ToolPolicy) -> Self {
        Self { handle, policy }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceArguments {
    action: String,
    session: Option<String>,
    id: Option<String>,
    command: Option<String>,
    /// stop only. True stops every running service in the session.
    all: Option<bool>,
}
#[async_trait]
impl Tool for ServiceTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "service".into(),
            description: "Session daemons. start: id/command, returns immediately. stop/output: id; stop all:true omits id. ACT/bash.".into(),
            parameters: json!({"type":"object","required":["action"],"properties":{"action":{"type":"string","enum":["start","stop","list","output"]},"id":{"type":"string"},"all":{"type":"boolean"},"command":{"type":"string"}}}),
        }
    }
    fn read_only(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        arguments: Value,
        _: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.policy.authorize("service", false, &cancel)?;
        let args: ServiceArguments = serde_json::from_value(arguments)
            .map_err(|error| ExecutionError::Denied(error.to_string()))?;
        if let Some(supplied) = args.session.as_deref() {
            let current = self.handle.session()?;
            if supplied != current {
                return Err(ExecutionError::Denied(format!(
                    "service binds the active session automatically; supplied session {supplied:?} does not match {current:?}"
                )));
            }
        }
        let session = self.handle.session()?;
        let action = args.action.as_str();
        if action == "list" {
            if args.id.is_some() {
                return Err(ExecutionError::Denied(
                    "service list does not accept id".into(),
                ));
            }
            let all = self.handle.list(&session).await?;
            let services: Vec<_> = all
                .into_iter()
                .filter(|summary| summary.kind == JobKind::Service)
                .collect();
            return Ok(json!(services).to_string());
        }
        if !matches!(action, "start" | "stop" | "output") {
            return Err(ExecutionError::Denied("unknown service action".into()));
        }
        if args.all.is_some() && action != "stop" {
            return Err(ExecutionError::Denied(
                "service all is valid only for stop".into(),
            ));
        }
        if action == "stop" && args.all == Some(true) {
            if args.id.is_some() {
                return Err(ExecutionError::Denied(
                    "service stop accepts id or all, not both".into(),
                ));
            }
            let stopped = self.handle.stop_all_services().await?;
            return Ok(json!(stopped).to_string());
        }
        let id = args.id.as_deref().unwrap_or("");
        if id.is_empty() {
            return Err(ExecutionError::Denied(format!(
                "service {action} requires a non-empty id"
            )));
        }
        if action != "start" {
            let summary = self.handle.status(&session, id).await?;
            if summary.kind != JobKind::Service {
                return Err(ExecutionError::Denied(format!(
                    "{id} is a job, not a service"
                )));
            }
        }
        match action {
            "start" => {
                if args.command.as_deref().is_none_or(str::is_empty) {
                    return Err(ExecutionError::Denied(
                        "service start requires a non-empty command".into(),
                    ));
                }
                self.policy.authorize("bash", false, &cancel)?;
                if cancel.is_cancelled() {
                    return Err(ExecutionError::Cancelled);
                }
                let started = self
                    .handle
                    .start_service(&session, id, args.command.as_deref().unwrap_or(""))
                    .await?;
                if cancel.is_cancelled() {
                    let _ = self.handle.cancel(&session, id).await;
                    return Err(ExecutionError::Cancelled);
                }
                Ok(json!(started).to_string())
            }
            "stop" => Ok(json!(self.handle.cancel(&session, id).await?).to_string()),
            "output" => Ok(self.handle.output(&session, id).await?.to_string()),
            _ => unreachable!("action was validated above"),
        }
    }
}

#[cfg(all(test, unix))]
mod worker_tests {
    use super::*;

    struct Environment {
        release_panic: tokio::sync::Notify,
    }

    #[async_trait]
    impl ExecutionEnvironment for Environment {
        fn isolation(&self) -> spore_policy::Isolation {
            spore_policy::Isolation {
                backend: "test".into(),
                filesystem: false,
                network: false,
            }
        }
        async fn execute(
            &self,
            operation: Operation,
            cancel: CancellationToken,
        ) -> Result<ExecutionOutput, ExecutionError> {
            let Operation::ManagedShell { command, .. } = operation else {
                panic!("unexpected operation");
            };
            if command == "panic" {
                self.release_panic.notified().await;
                panic!("private backend panic payload");
            }
            cancel.cancelled().await;
            Err(ExecutionError::Cancelled)
        }
        async fn shutdown(&self) -> Result<(), ExecutionError> {
            Ok(())
        }
    }

    fn environment() -> Arc<Environment> {
        Arc::new(Environment {
            release_panic: tokio::sync::Notify::new(),
        })
    }

    #[tokio::test]
    async fn worker_panic_saves_failure_notifies_and_survives_reopen() {
        let root = tempfile::tempdir().unwrap();
        let env = environment();
        let manager = Manager::open(root.path().into(), "session", env.clone()).unwrap();
        let handle = manager.handle();
        handle
            .start("session", "panic", "panic", MAX_JOB_TIMEOUT_MS)
            .await
            .unwrap();
        let mut changed = handle.subscribe();
        changed.borrow_and_update();
        env.release_panic.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), changed.changed())
            .await
            .expect("worker failure must notify without polling")
            .unwrap();
        let failed = handle.status("session", "panic").await.unwrap();
        assert_eq!(failed.status, Status::Failed);
        assert_eq!(failed.sequence, 1);
        assert_eq!(failed.exit_code, None);
        let output = handle.output("session", "panic").await.unwrap();
        assert!(output["output"].is_null());
        let error = output["error"].as_str().unwrap();
        assert!(error.contains("job worker panicked"));
        assert!(!error.contains("private backend panic payload"));
        manager.shutdown().await.unwrap();
        drop(handle);
        drop(manager);
        let manager = Manager::open(root.path().into(), "session", env).unwrap();
        assert_eq!(
            serde_json::to_value(manager.handle().status("session", "panic").await.unwrap())
                .unwrap(),
            serde_json::to_value(failed).unwrap()
        );
        assert_eq!(
            manager
                .handle()
                .claim_completions("session")
                .await
                .unwrap()
                .len(),
            1
        );
        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn stopped_worker_fails_without_expiring_a_live_twenty_four_hour_job() {
        let root = tempfile::tempdir().unwrap();
        let manager = Manager::open(root.path().into(), "session", environment()).unwrap();
        let handle = manager.handle();
        handle
            .start("session", "live", "pending", MAX_JOB_TIMEOUT_MS)
            .await
            .unwrap();
        let selected = handle.current().unwrap();
        // Seed a second registered job whose execution task has stopped. Keep
        // the real, blocked worker alive to catch accidental age-based expiry.
        let token = selected.stop.child_token();
        {
            let mut state = selected.state.lock().await;
            let mut record = state.entries["live"].record.clone();
            record.id = "stopped".into();
            selected.store.save(&record).unwrap();
            state.entries.insert(
                "stopped".into(),
                Entry {
                    record,
                    cancel: token.clone(),
                    task: None,
                },
            );
        }
        let worker = tokio::spawn(std::future::pending::<
            Result<ExecutionOutput, ExecutionError>,
        >());
        worker.abort();
        let mut changed = handle.subscribe();
        changed.borrow_and_update();
        selected
            .finish_worker("stopped".into(), token, worker)
            .await;
        assert!(changed.has_changed().unwrap());
        let stopped = handle.status("session", "stopped").await.unwrap();
        assert_eq!(stopped.status, Status::Failed);
        assert_eq!(stopped.exit_code, None);
        assert!(
            handle.output("session", "stopped").await.unwrap()["error"]
                .as_str()
                .unwrap()
                .contains("job worker stopped")
        );
        assert_eq!(
            handle
                .wait("session", "live", 0, CancellationToken::new())
                .await
                .unwrap()
                .status,
            Status::Running
        );
        handle.cancel_running().await.unwrap();
        assert_eq!(
            handle.status("session", "live").await.unwrap().status,
            Status::Cancelled
        );
        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_stalled_job_that_exits_clean_saves_as_succeeded() {
        let root = tempfile::tempdir().unwrap();
        let manager = Manager::open(root.path().into(), "session", environment()).unwrap();
        let handle = manager.handle();
        handle
            .start("session", "quiet", "pending", 60_000)
            .await
            .unwrap();
        let selected = handle.current().unwrap();
        let token = selected.stop.child_token();
        {
            let mut state = selected.state.lock().await;
            let entry = state.entries.get_mut("quiet").unwrap();
            entry.record.status = Status::Stalled;
            entry.record.error = Some("no output for 300 s".into());
        }
        let worker = tokio::spawn(async {
            Ok(ExecutionOutput {
                stdout: "done".into(),
                stderr: String::new(),
                exit_code: 0,
                truncated: false,
            })
        });
        selected.finish_worker("quiet".into(), token, worker).await;
        let done = handle.status("session", "quiet").await.unwrap();
        assert_eq!(done.status, Status::Succeeded);
        assert!(handle.output("session", "quiet").await.unwrap()["error"].is_null());
        manager.shutdown().await.unwrap();
    }
}

#[cfg(all(test, unix))]
mod stale_tests {
    use super::*;

    fn record(id: &str) -> Record {
        Record {
            session_id: "session".into(),
            id: id.into(),
            owner_turn: String::new(),
            kind: JobKind::Job,
            depends_on: Vec::new(),
            command: "sleep 300".into(),
            command_preview: String::new(),
            timeout_ms: 86_400_000,
            status: Status::Running,
            sequence: 0,
            started_at: unix_seconds(),
            finished_at: 0,
            notified: false,
            intent: None,
            delivery: Delivery::None,
            event: String::new(),
            output: None,
            error: None,
        }
    }

    #[tokio::test]
    async fn a_dead_or_reused_group_record_is_failed_once() {
        let root = tempfile::tempdir().unwrap();
        let (store, records) = store::Store::open(root.path(), "session").unwrap();
        assert!(records.is_empty());
        let mut child = std::process::Command::new("setsid")
            .args(["sleep", "300"])
            .spawn()
            .unwrap();
        let pid = child.id();
        let ticks = spore_policy::group_start_ticks(pid).unwrap();
        let stop = CancellationToken::new();
        let mut state = State {
            entries: BTreeMap::new(),
            sequence: 0,
            failure: None,
        };
        for (id, start) in [("live", Some(ticks)), ("reused", Some(1)), ("nopid", None)] {
            let record = record(id);
            store.save(&record).unwrap();
            let live = store.live_base(id);
            std::fs::write(live.with_file_name(format!("{id}.pid")), pid.to_string()).unwrap();
            if let Some(start) = start {
                std::fs::write(
                    live.with_file_name(format!("{id}.start")),
                    start.to_string(),
                )
                .unwrap();
            }
            state.entries.insert(
                id.into(),
                Entry {
                    record,
                    cancel: stop.child_token(),
                    task: None,
                },
            );
        }
        SessionJobs::reconcile(&mut state, &store, true);
        let status = |state: &State, id: &str| state.entries[id].record.status;
        assert_eq!(status(&state, "live"), Status::Running, "E1");
        assert_eq!(status(&state, "reused"), Status::Failed, "E2");
        assert_eq!(state.entries["reused"].record.sequence, 1, "E4");
        assert_eq!(status(&state, "nopid"), Status::Running, "E3");
        SessionJobs::reconcile(&mut state, &store, true);
        assert_eq!(
            state.entries["reused"].record.sequence, 1,
            "one notice per record"
        );
        // The same gone group, but a worker still owns the job.
        let owned = state.entries.get_mut("reused").unwrap();
        owned.record.status = Status::Running;
        owned.record.sequence = 0;
        owned.cancel = stop.child_token();
        owned.task = Some(tokio::spawn(std::future::pending()));
        SessionJobs::reconcile(&mut state, &store, true);
        assert_eq!(status(&state, "reused"), Status::Running, "owned job");
        assert!(!state.entries["reused"].cancel.is_cancelled(), "owned job");
        let _ = std::process::Command::new("kill")
            .args(["-9", &format!("-{pid}")])
            .status();
        let _ = child.wait();
    }

    fn stale_output(store: &store::Store, id: &str, age_secs: u64) {
        let stale = std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs);
        for stream in ["stdout", "stderr"] {
            let path = store.live_base(id).with_file_name(format!("{id}.{stream}"));
            std::fs::write(&path, "out").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(stale)
                .unwrap();
        }
    }

    #[tokio::test]
    async fn a_silent_job_stalls_once_and_resumes_with_output() {
        let root = tempfile::tempdir().unwrap();
        let (store, _) = store::Store::open(root.path(), "session").unwrap();
        let stop = CancellationToken::new();
        let mut state = State {
            entries: BTreeMap::new(),
            sequence: 0,
            failure: None,
        };
        for (id, status, kind) in [
            ("silent", Status::Running, JobKind::Job),
            ("done", Status::Cancelled, JobKind::Job),
            ("service", Status::Running, JobKind::Service),
        ] {
            let mut record = record(id);
            record.status = status;
            record.kind = kind;
            if kind == JobKind::Service {
                record.timeout_ms = 0;
            }
            if status != Status::Running {
                record.error = Some("cancelled by the user".into());
                record.sequence = 1;
                record.finished_at = unix_seconds();
            }
            store.save(&record).unwrap();
            stale_output(&store, id, 1000);
            state.entries.insert(
                id.into(),
                Entry {
                    record,
                    cancel: stop.child_token(),
                    task: None,
                },
            );
        }
        SessionJobs::reconcile(&mut state, &store, true);
        assert_eq!(state.entries["silent"].record.status, Status::Stalled, "E2");
        let notice = state.entries["silent"].record.error.clone();
        assert!(notice.as_deref().unwrap_or("").contains("no output"), "E4");
        assert_eq!(state.entries["done"].record.status, Status::Cancelled, "E5");
        assert_eq!(
            state.entries["done"].record.sequence, 1,
            "E5: a cancelled job sends no stall notice"
        );
        assert_eq!(
            state.entries["service"].record.status,
            Status::Running,
            "E6"
        );
        SessionJobs::reconcile(&mut state, &store, true);
        assert_eq!(state.entries["silent"].record.error, notice, "E4");
        let path = store.live_base("silent").with_file_name("silent.stdout");
        std::fs::write(&path, "more").unwrap();
        SessionJobs::reconcile(&mut state, &store, true);
        assert_eq!(state.entries["silent"].record.status, Status::Running, "E1");
        assert_eq!(state.entries["silent"].record.error, None);
    }

    #[tokio::test]
    async fn a_stalled_job_stops_only_when_the_stop_is_enabled() {
        let root = tempfile::tempdir().unwrap();
        let (store, _) = store::Store::open(root.path(), "session").unwrap();
        let stop = CancellationToken::new();
        let record = record("silent");
        store.save(&record).unwrap();
        stale_output(&store, "silent", 2000);
        let mut state = State {
            entries: BTreeMap::new(),
            sequence: 0,
            failure: None,
        };
        state.entries.insert(
            "silent".into(),
            Entry {
                record,
                cancel: stop.child_token(),
                task: None,
            },
        );
        SessionJobs::reconcile(&mut state, &store, false);
        assert_eq!(state.entries["silent"].record.status, Status::Stalled);
        assert!(
            !state.entries["silent"].cancel.is_cancelled(),
            "E3: a disabled stop only warns"
        );
        SessionJobs::reconcile(&mut state, &store, true);
        assert!(
            state.entries["silent"].cancel.is_cancelled(),
            "the default stop cancels a job that stays silent"
        );
    }
}
