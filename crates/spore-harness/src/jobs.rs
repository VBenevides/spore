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
use spore_protocol::{JobEntry, JobStatus as Status, JobSummary};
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

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn missing_job(session: &str, id: &str) -> io::Error {
    invalid(&format!("job {id} does not exist in session {session}"))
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
/// Finished jobs older than this are deleted and never announced.
pub const JOB_RETENTION_SECONDS: u64 = 24 * 60 * 60;
const MAX_LIST_SESSIONS: usize = 256;
const MAX_LIST_JOBS: usize = 1024;
const MAX_LIST_RECORD_BYTES: u64 = 1_048_576;
/// Job lifetime ceiling: 24 hours. Shell calls keep their two-minute ceiling.
pub const MAX_JOB_TIMEOUT_MS: u64 = 24 * 60 * 60 * 1000;
/// Default wait per call. A long job should use one generous wait instead.
pub const DEFAULT_JOB_WAIT_MS: u64 = 30_000;
/// Wait ceiling: one hour. Waiting longer than a job's own lifetime is pointless.
pub const MAX_JOB_WAIT_MS: u64 = 60 * 60 * 1000;
/// Re-check saved status even if a completion notification is missed.
const JOB_WAIT_RECHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    session_id: String,
    id: String,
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
    output: Option<ExecutionOutput>,
    error: Option<String>,
}
impl Record {
    fn validate(&self) -> io::Result<()> {
        if !valid_id(&self.id, 64)
            || !valid_id(&self.session_id, 80)
            || self.command.is_empty()
            || self.command.len() > 16_384
            || self.command.contains('\0')
            || self.command_preview.chars().count() > 160
            || self.command_preview.contains('\0')
            || !(1..=MAX_JOB_TIMEOUT_MS).contains(&self.timeout_ms)
            || self.sequence > 128
            || (self.status == Status::Running) != (self.sequence == 0)
            || (self.status == Status::Succeeded
                && (self.error.is_some()
                    || self
                        .output
                        .as_ref()
                        .is_none_or(|output| output.exit_code != 0)))
            || (self.status == Status::Interrupted
                && (self.output.is_some() || self.error.is_none()))
            || (matches!(self.status, Status::Failed | Status::Cancelled)
                && self.output.is_none()
                && self.error.is_none())
            || (self.status == Status::Running && (self.output.is_some() || self.error.is_some()))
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
    fn summary(&self, cancelled: bool) -> JobSummary {
        JobSummary {
            session_id: self.session_id.clone(),
            id: self.id.clone(),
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
            status: self.status,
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
    async fn finish(
        self: Arc<Self>,
        id: String,
        token: CancellationToken,
        command: String,
        timeout_ms: u64,
    ) {
        let outcome = self
            .environment
            .execute(
                Operation::ManagedShell {
                    command,
                    timeout_ms,
                    live: Some(self.store.live_base(&id)),
                },
                token.clone(),
            )
            .await;
        let mut state = self.state.lock().await;
        if state.failure.is_some() {
            return;
        }
        let mut record = state.entries[&id].record.clone();
        record.sequence = state.sequence + 1;
        match outcome {
            Ok(output) => {
                record.status = if output.exit_code == 0 {
                    Status::Succeeded
                } else if token.is_cancelled() || output.exit_code == 130 {
                    Status::Cancelled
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
        record.finished_at = unix_seconds();
        if let Err(error) = self.store.save(&record) {
            state.failure = Some(format!("job outcome could not be saved: {error}"));
            self.stop.cancel();
        } else {
            self.store.clear_live(&id);
            state.sequence = record.sequence;
            state.entries.get_mut(&id).expect("owned job").record = record;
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
        for task in tasks {
            task.await.map_err(io::Error::other)?;
        }
        let state = self.state.lock().await;
        Self::healthy(&state)
    }
}
struct Binding {
    current: RwLock<Arc<SessionJobs>>,
    root: PathBuf,
    environment: Arc<dyn ExecutionEnvironment>,
    changed: watch::Sender<u64>,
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
    pub async fn list(&self, session: &str) -> io::Result<Vec<JobSummary>> {
        let selected = self.selected(session)?;
        let state = selected.state.lock().await;
        SessionJobs::healthy(&state)?;
        Ok(state
            .entries
            .values()
            .map(|entry| entry.record.summary(entry.cancel.is_cancelled()))
            .collect())
    }
    pub async fn start(
        &self,
        session: &str,
        id: &str,
        command: &str,
        timeout_ms: u64,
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
        if !(1..=MAX_JOB_TIMEOUT_MS).contains(&timeout_ms) {
            return Err(invalid(
                "jobs start timeout_ms must be between 1 and 86400000",
            ));
        }
        let mut state = selected.state.lock().await;
        SessionJobs::healthy(&state)?;
        if let Some(entry) = state.entries.get(id) {
            if entry.record.command != command || entry.record.timeout_ms != timeout_ms {
                return Err(invalid(
                    "job request identity was reused with different inputs",
                ));
            }
            return Ok(entry.record.summary(entry.cancel.is_cancelled()));
        }
        if selected.stop.is_cancelled() {
            return Err(invalid("job session is stopping"));
        }
        if state.entries.len() >= 128
            || state
                .entries
                .values()
                .filter(|entry| entry.record.status == Status::Running)
                .count()
                >= 4
        {
            return Err(invalid("job resource limit reached"));
        }
        let record = Record {
            session_id: session.into(),
            id: id.into(),
            command: command.into(),
            command_preview: command_preview(command),
            timeout_ms,
            status: Status::Running,
            sequence: 0,
            started_at: unix_seconds(),
            finished_at: 0,
            notified: false,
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
        let state = selected.state.lock().await;
        SessionJobs::healthy(&state)?;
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
}
impl JobTool {
    pub fn new(handle: Handle, policy: ToolPolicy) -> Self {
        Self { handle, policy }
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
    timeout_ms: Option<u64>,
    wait_ms: Option<u64>,
}

/// Check that an action carries only the fields it accepts. Returns whether
/// the action needs a job id.
fn validate_job_fields(args: &Arguments) -> Result<bool, ExecutionError> {
    let action = args.action.as_str();
    let (accepts_command, accepts_timeout, accepts_wait, needs_id) = match action {
        "start" => (true, true, false, true),
        "wait" => (false, false, true, true),
        "status" | "output" | "cancel" => (false, false, false, true),
        "list" => (false, false, false, false),
        _ => return Err(ExecutionError::Denied("unknown managed job action".into())),
    };
    let accepted: Vec<&str> = [
        Some("action"),
        accepts_command.then_some("command"),
        accepts_timeout.then_some("timeout_ms"),
        needs_id.then_some("id"),
        accepts_wait.then_some("wait_ms"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let unexpected: Vec<&str> = [
        (!accepts_command && args.command.is_some()).then_some("command"),
        (!accepts_timeout && args.timeout_ms.is_some()).then_some("timeout_ms"),
        (!accepts_wait && args.wait_ms.is_some()).then_some("wait_ms"),
        (action == "list" && args.id.is_some()).then_some("id"),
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
        let session = self
            .handle
            .session()
            .unwrap_or_else(|_| "unavailable".into());
        ToolDefinition {
            name: "jobs".into(),
            description: format!(
                "Managed shell jobs for session {session}. The harness binds the active session; omit `session`. Actions: start, status, output, cancel, wait, list. `start` accepts command, timeout_ms (default 600000, max 86400000), and id. `wait` accepts wait_ms (default 30000, max 3600000) and id; for long jobs pass one generous wait_ms (for example 600000) and repeat only if the result is still running. Never poll with sleep. status/output/cancel accept id. list accepts no other fields. Use status/wait instead of pgrep -f. Requires ACT and enabled bash."
            ),
            parameters: json!({"type":"object","additionalProperties":false,"required":["action"],"properties":{"action":{"type":"string","enum":["start","status","output","cancel","wait","list"]},"session":{"type":"string","description":"Optional compatibility field; the harness always uses the active session."},"id":{"type":"string","maxLength":64,"description":"Stable job id. Required for start, status, output, cancel, and wait; rejected for list."},"command":{"type":"string","maxLength":16384,"description":"Required for start only. Bounded shell command."},"timeout_ms":{"type":"integer","minimum":1,"maximum":86400000,"default":600000,"description":"start only. Job lifetime in milliseconds; defaults to 600000, maximum 86400000 (24 hours)."},"wait_ms":{"type":"integer","minimum":0,"maximum":3600000,"default":30000,"description":"wait only. Defaults to 30000 ms and may be at most 3600000 ms (one hour). Use one generous wait for long jobs; repeat only if the result is still running."}}}),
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
                json!(
                    self.handle
                        .start(
                            &session,
                            id,
                            args.command.as_deref().unwrap_or(""),
                            args.timeout_ms.unwrap_or(600_000)
                        )
                        .await?
                )
            }
            "list" => json!(self.handle.list(&session).await?),
            "status" => json!(self.handle.status(&session, id).await?),
            "output" => self.handle.output(&session, id).await?,
            "cancel" => json!(self.handle.cancel(&session, id).await?),
            "wait" => json!(
                self.handle
                    .wait(
                        &session,
                        id,
                        args.wait_ms.unwrap_or(DEFAULT_JOB_WAIT_MS),
                        cancel,
                    )
                    .await?
            ),
            _ => unreachable!("action was validated above"),
        };
        Ok(value.to_string())
    }
}
