//! Authorization and execution boundaries.

/// Upper bound for non-shell process integrations: one hour.
pub const MAX_COMMAND_TIMEOUT_MS: u64 = 3_600_000;

/// Explicit shell deadline, matching Pi's maximum Node timer duration.
/// A shell operation with timeout_ms = 0 has no deadline.
pub const MAX_SHELL_TIMEOUT_MS: u64 = 2_147_483_647;

/// Deadline for a shell call that omits `timeout_ms`.
pub const DEFAULT_SHELL_TIMEOUT_MS: u64 = 300_000;

/// Time an orphaned process group gets after SIGTERM before SIGKILL.
const ORPHAN_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// True when the process group still has a member.
pub fn group_alive(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    #[cfg(unix)]
    {
        // Signal zero only tests for a live group. The identifier comes from a
        // spore child after process_group(0), never user input.
        unsafe { libc::kill(-(pid as i32), 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// Start time of a process in clock ticks since boot, from `/proc/<pid>/stat`.
/// A caller compares it to catch a reused pid.
pub fn group_start_ticks(pid: u32) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name is in parentheses and may contain spaces.
    let tail = text.rsplit_once(')')?.1;
    // Field 22 counts from one, so it is index 19 after field 2.
    tail.split_whitespace().nth(19)?.parse().ok()
}

/// TCP ports that the process group holds in a listening state. A host
/// without `/proc` returns an empty list.
pub fn group_listeners(pid: u32) -> Vec<u16> {
    group_listeners_in(std::path::Path::new("/proc"), pid)
}

/// The root is a parameter so a test can supply a private `/proc` tree.
pub fn group_listeners_in(root: &std::path::Path, pid: u32) -> Vec<u16> {
    if pid <= 1 {
        return Vec::new();
    }
    let listening = listening_ports(root);
    if listening.is_empty() {
        return Vec::new();
    }
    let mut ports: Vec<u16> = member_pids(root, pid)
        .into_iter()
        .flat_map(|member| socket_inodes(root, member))
        .filter_map(|inode| {
            listening
                .iter()
                .find(|(candidate, _)| *candidate == inode)
                .map(|(_, port)| *port)
        })
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// Listening socket inodes and their TCP ports from the two `/proc/net` tables.
fn listening_ports(root: &std::path::Path) -> Vec<(u64, u16)> {
    let mut found = Vec::new();
    for table in ["net/tcp", "net/tcp6"] {
        let Ok(text) = std::fs::read_to_string(root.join(table)) else {
            continue;
        };
        for line in text.lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (Some(local), Some(state), Some(inode)) =
                (fields.get(1), fields.get(3), fields.get(9))
            else {
                continue;
            };
            if *state != "0A" {
                continue;
            }
            let Some((_, port)) = local.rsplit_once(':') else {
                continue;
            };
            let (Ok(port), Ok(inode)) = (u16::from_str_radix(port, 16), inode.parse()) else {
                continue;
            };
            found.push((inode, port));
        }
    }
    found
}

/// Every pid whose process group is the given one.
fn member_pids(root: &std::path::Path, group: u32) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut members = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some(tail) = text.rsplit_once(')').map(|(_, tail)| tail) else {
            continue;
        };
        // Field 5 is the process group, at index 2 after the command name.
        if tail.split_whitespace().nth(2) == Some(group.to_string().as_str()) {
            members.push(pid);
        }
    }
    members
}

/// Socket inodes that one process holds open.
fn socket_inodes(root: &std::path::Path, pid: u32) -> Vec<u64> {
    let Ok(entries) = std::fs::read_dir(root.join(pid.to_string()).join("fd")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| std::fs::read_link(entry.path()).ok())
        .filter_map(|target| {
            let text = target.to_string_lossy();
            let inner = text.strip_prefix("socket:[")?.strip_suffix(']')?;
            inner.parse().ok()
        })
        .collect()
}

/// Stop a process group that a previous server process recorded.
/// Returns false when the group is gone or the id is unsafe.
pub fn stop_group(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    #[cfg(unix)]
    {
        // Signal zero only tests for a live group. Never trust a stored id when
        // the group is gone, because the pid may belong to another process.
        // The identifier comes from a spore child after process_group(0).
        let alive = unsafe { libc::kill(-(pid as i32), 0) } == 0;
        if !alive {
            return false;
        }
        unsafe {
            libc::kill(-(pid as i32), libc::SIGTERM);
        }
        std::thread::spawn(move || {
            std::thread::sleep(ORPHAN_GRACE);
            // The identifier still comes from the spore child, and the group
            // keeps the id while any member runs.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        });
        true
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

pub mod approval_policy;
pub mod approval_profile;
mod ast_search;
mod authorization;
pub mod browser;
pub mod bubblewrap;
pub mod container;
pub mod counters;
pub mod debugger;
pub mod deny_paths;
mod direct;
pub mod download;
mod environment;
pub mod fake;
mod file_stamp;
pub mod guard;
mod inline_script;
pub mod inspection;
mod job_capture;
pub mod limits;
mod lsp;
mod mcp;
pub mod permission;
pub mod private_tmp;
mod process;
pub mod quota;
pub mod scratch_limit;
pub mod scratch_owner;
mod search;
pub mod session;
mod shell_home;
pub mod ssh_agent;
mod stream;
mod toolchains;
mod verified_edit;
pub use authorization::{Mode, ToolPolicy};
pub use direct::resolve_path;
pub use environment::{
    ALLOWED_SHELL_ENVIRONMENT, inherited_environment, validate_shared_environment,
    validate_shell_environment,
};
pub use permission::PermissionMode;

/// Run the document parser entry point before host initialization.
pub fn document_worker_main() {
    spore_documents::worker::main();
}

/// Selection comes from trusted host configuration, never model arguments.
pub fn select_backend(name: &str) -> Result<Box<dyn ExecutionBackend>, ExecutionError> {
    let worker = std::env::current_exe()?.with_file_name("spore-worker");
    select_backend_with_worker(name, worker)
}

pub fn select_backend_with_worker(
    name: &str,
    worker: PathBuf,
) -> Result<Box<dyn ExecutionBackend>, ExecutionError> {
    match name {
        "none" => Ok(Box::new(direct::DirectBackendWithWorker(worker))),
        "bubblewrap" => Ok(Box::new(bubblewrap::BubblewrapBackend::new(worker))),
        _ => Err(ExecutionError::Denied(format!(
            "execution backend {name:?} is not available; no fallback was selected"
        ))),
    }
}

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use tokio_util::sync::CancellationToken;

#[derive(Debug, thiserror::Error)]
pub enum ExecutionError {
    #[error("execution denied: {0}")]
    Denied(String),
    #[error("execution failed: {0}")]
    Failed(String),
    #[error("operation cancelled")]
    Cancelled,
    #[error("language server failed: {source}; stderr: {stderr}")]
    LanguageServer {
        #[source]
        source: Box<ExecutionError>,
        stderr: String,
    },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Storage for extracted document text. Only the host selects it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentCache {
    /// A private temporary directory that lives as long as the environment.
    #[default]
    Private,
    /// A private directory that the caller owns.
    Directory(PathBuf),
    /// Parse the source for every page.
    Off,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionProfile {
    /// Where extracted document text is kept between page reads.
    #[serde(default)]
    pub document_cache: DocumentCache,
    pub workspace: PathBuf,
    #[serde(default)]
    pub read_only_roots: Vec<PathBuf>,
    /// Extra roots that stay writable inside the sandbox, mounted at their host
    /// paths. A write inside one follows the workspace rules.
    #[serde(default)]
    pub writable_roots: Vec<PathBuf>,
    /// Mount the host HOME read-only at its real path inside a sandbox.
    #[serde(default)]
    pub read_only_home: bool,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    /// Explicitly shared values from the user's environment.env, not inherited secrets.
    #[serde(default)]
    pub shared_environment: BTreeMap<String, String>,
    /// Start host shell commands from the launching shell's environment, minus
    /// credentials and Spore-managed variables. Only the `none` backend reads it.
    #[serde(default)]
    pub inherit_environment: bool,
    /// File tools may reach any host path, not only the workspace and
    /// read-only roots. Only the unconfined `none` backend honors it.
    #[serde(default)]
    pub host_paths: bool,
    /// Stable per-trial HOME/TMPDIR for shell commands; None keeps the per-call temp fallback.
    #[serde(default)]
    pub home: Option<PathBuf>,
    /// Directory owned by this session. Every temporary directory created for
    /// it lives here, so deleting the session deletes its scratch too. None
    /// falls back to the host temporary directory.
    #[serde(default)]
    pub scratch: Option<PathBuf>,
    #[serde(default)]
    pub network: bool,
    /// Explicit host SSH agent socket to forward. None never exposes an agent.
    #[serde(default)]
    pub ssh_agent: Option<PathBuf>,
    /// Host-side admission limits. The worker receives this value but cannot relax it.
    #[serde(default)]
    pub quota: quota::QuotaRequest,
    /// Per-operation CPU and memory limits. An empty value runs unconstrained.
    #[serde(default)]
    pub limits: limits::Limits,
    /// Limit for the scratch of one session, in mebibytes. Zero means no limit.
    /// The host measures the allocated size during an operation, so a fast
    /// writer can pass the limit before the next check.
    #[serde(default)]
    pub scratch_limit_mb: u64,
    /// Permit a feature that needs a sandbox to run without one. Default false.
    #[serde(default)]
    pub allow_unsandboxed: bool,
    /// Paths that stay closed in every approval mode. The file tools check the
    /// resolved path before they open it, so a symlink does not hide a denied
    /// file. Empty means no hard denial; the guard still applies its own rules.
    #[serde(default)]
    pub deny_paths: deny_paths::DenyPaths,
    /// Home directory for the `~/` expansion of the deny patterns. None reads
    /// the process `HOME`.
    #[serde(default)]
    pub deny_home: Option<PathBuf>,
    /// Folder that safe downloads write into. The sandbox mounts it writable
    /// with `noexec` when the host allows that mount.
    #[serde(default)]
    pub download_dir: Option<PathBuf>,
}

impl ExecutionProfile {
    /// The compiled hard denial lists, or None when both lists are empty. A
    /// compile error also gives None, because `validate_environment` rejects an
    /// invalid list before any environment exists.
    pub fn deny_matcher(&self) -> Option<std::sync::Arc<deny_paths::DenyMatcher>> {
        if self.deny_paths.deny_read.is_empty() && self.deny_paths.deny_write.is_empty() {
            return None;
        }
        let home = self
            .deny_home
            .clone()
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))?;
        self.deny_paths.matcher(&home).ok()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Isolation {
    pub backend: String,
    pub filesystem: bool,
    pub network: bool,
}

/// One exact replacement inside a verified multi-hunk edit.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedEditEntry {
    pub old_text: String,
    pub new_text: String,
}

/// One inclusive 1-based line range returned by a successful read.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReadRange {
    pub start: usize,
    pub end: usize,
}

/// One request in a batch read. A request without `offset` and `limit` asks
/// for the file content hash. A request with both asks for the numbered read
/// receipt metadata without returning the text body.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadBatchRequest {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

impl ReadBatchRequest {
    pub fn fingerprint(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            offset: None,
            limit: None,
        }
    }
    pub fn text(path: impl Into<String>, offset: usize, limit: usize) -> Self {
        Self {
            path: path.into(),
            offset: Some(offset),
            limit: Some(limit),
        }
    }
}

/// Result for one batch read request. `error` is set without failing other
/// entries. Text requests return the file version and the clamped range.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadBatchEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub denied: bool,
}

/// Maximum requests in one read batch. The compact result stays inside the
/// worker output bound.
pub const MAX_READ_BATCH: usize = 256;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    /// Batch content hashes and read receipt checks in one sandbox call.
    ReadBatch {
        requests: Vec<ReadBatchRequest>,
    },
    /// Internal SDK adapter read. Bounded UTF-8 bytes, no edit authorization.
    ReadRaw {
        path: String,
    },
    /// Internal SDK adapter read that returns only the requested line slice
    /// while still hashing the whole file for the edit version.
    ReadRawSlice {
        path: String,
        offset: usize,
        limit: usize,
    },
    Read {
        path: String,
        offset: usize,
        limit: usize,
    },
    Write {
        path: String,
        content: String,
    },
    Edit {
        path: String,
        old_text: String,
        new_text: String,
    },
    VerifiedEdit {
        path: String,
        old_text: String,
        new_text: String,
        expected_sha256: String,
        read_start: usize,
        read_end: usize,
        /// All read ranges recorded for this file version. When non-empty, an
        /// edit match may fall inside any one of them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        read_ranges: Vec<ReadRange>,
    },
    /// Replace several non-overlapping exact matches atomically in one write.
    VerifiedEditBatch {
        path: String,
        edits: Vec<VerifiedEditEntry>,
        expected_sha256: String,
        read_start: usize,
        read_end: usize,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        read_ranges: Vec<ReadRange>,
    },
    /// Preflight every file before writes. Commits are ordered, not cross-file atomic.
    VerifiedEditFiles {
        files: Vec<Operation>,
    },
    Inspect {
        command: inspection::Inspection,
        timeout_ms: u64,
    },
    /// One bounded browser session. The adapter runs inside the sandbox.
    Browser {
        program: String,
        arguments: Vec<String>,
        commands: Vec<serde_json::Value>,
        timeout_ms: u64,
    },
    /// One bounded debug-adapter exchange. The adapter runs inside the sandbox.
    Debug {
        program: String,
        arguments: Vec<String>,
        requests: Vec<serde_json::Value>,
        timeout_ms: u64,
    },
    Shell {
        command: String,
        timeout_ms: u64,
    },
    ManagedShell {
        command: String,
        timeout_ms: u64,
        /// Host-side base path. When set, the `none` backend also writes each
        /// stream to `<base>.stdout` and `<base>.stderr` as it arrives, so a
        /// reader can follow a running job. Other backends ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        live: Option<PathBuf>,
    },
    Fingerprint {
        path: String,
    },
    Search {
        path: String,
        #[serde(default)]
        query: String,
        #[serde(default)]
        queries: Vec<String>,
        kind: SearchKind,
        limit: usize,
        #[serde(default)]
        include: Vec<String>,
        exclude: Vec<String>,
        #[serde(default)]
        regex: bool,
        #[serde(default)]
        case_insensitive: bool,
        #[serde(default)]
        context: usize,
        #[serde(default)]
        files_only: bool,
    },
    AstSearch {
        path: String,
        pattern: String,
        language: String,
        limit: usize,
    },
    Mcp {
        program: PathBuf,
        arguments: Vec<String>,
        tool: Option<String>,
        tool_arguments: serde_json::Value,
        expected_schema: Option<serde_json::Value>,
        #[serde(default)]
        action: McpAction,
        #[serde(default)]
        uri: String,
        #[serde(default)]
        prompt: String,
    },
    Lsp {
        path: String,
        program: PathBuf,
        arguments: Vec<String>,
        language: String,
        action: LspAction,
        line: u32,
        character: u32,
        #[serde(default)]
        query: String,
        #[serde(default)]
        new_name: String,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpAction {
    #[default]
    Tools,
    Call,
    Resources,
    ReadResource,
    Prompts,
    GetPrompt,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LspAction {
    Definition,
    References,
    Hover,
    #[serde(rename = "document_symbols", alias = "symbols")]
    Symbols,
    Diagnostics,
    Implementation,
    TypeDefinition,
    SignatureHelp,
    WorkspaceSymbols,
    Formatting,
    Rename,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchKind {
    Files,
    Text,
    Declarations,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecutionOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub truncated: bool,
}

#[async_trait]
pub trait ExecutionEnvironment: Send + Sync {
    fn isolation(&self) -> Isolation;
    /// Workspace root used to normalize tool paths, when the backend exposes one.
    fn workspace(&self) -> Option<&std::path::Path> {
        None
    }
    /// Private output storage, as host and tool-visible paths respectively.
    /// Captures must use this mapping rather than expose a host temporary path.
    fn capture_directory(&self) -> Option<(&std::path::Path, &std::path::Path)> {
        None
    }
    /// Limits this environment actually enforces. Unknown limits are reported, not assumed.
    fn quota(&self) -> quota::QuotaReport {
        quota::QuotaReport::default()
    }
    async fn execute(
        &self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError>;
    /// Start a persistent runtime under this environment's admission budget.
    async fn code_session(
        &self,
        _runtime: session::Runtime,
    ) -> Result<Box<dyn session::CodeSession>, ExecutionError> {
        Err(ExecutionError::Denied(
            "this environment does not support persistent code workers".into(),
        ))
    }
    async fn shutdown(&self) -> Result<(), ExecutionError>;
}

#[async_trait]
pub trait ExecutionBackend: Send + Sync {
    fn name(&self) -> &'static str;
    async fn create(
        &self,
        profile: ExecutionProfile,
    ) -> Result<Arc<dyn ExecutionEnvironment>, ExecutionError>;
    /// Start one session-scoped runtime inside this backend. Unsupported backends refuse.
    async fn code_session(
        &self,
        profile: &ExecutionProfile,
        runtime: session::Runtime,
    ) -> Result<Box<dyn session::CodeSession>, ExecutionError> {
        // The session runs inside the environment, so the environment must
        // outlive it. A sandbox environment removes its output tree when it
        // drops, and the running session reads that tree.
        let environment = self.create(profile.clone()).await?;
        let session = environment.code_session(runtime).await?;
        Ok(Box::new(HeldSession {
            session,
            _environment: environment,
        }))
    }
}

/// A code session that keeps its environment alive. The environment owns the
/// directories that the running session reads.
struct HeldSession {
    session: Box<dyn session::CodeSession>,
    _environment: Arc<dyn ExecutionEnvironment>,
}

#[async_trait]
impl session::CodeSession for HeldSession {
    fn runtime(&self) -> &'static str {
        self.session.runtime()
    }
    async fn run(
        &self,
        code: &str,
        timeout_ms: u64,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        self.session.run(code, timeout_ms, cancel).await
    }
    async fn shutdown(&self) {
        self.session.shutdown().await;
    }
}
