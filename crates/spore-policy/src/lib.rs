//! Authorization and execution boundaries.

/// Upper bound for non-shell process integrations: one hour.
pub const MAX_COMMAND_TIMEOUT_MS: u64 = 3_600_000;

/// Explicit shell deadline, matching Pi's maximum Node timer duration.
/// A shell operation with timeout_ms = 0 has no deadline.
pub const MAX_SHELL_TIMEOUT_MS: u64 = 2_147_483_647;

pub mod approval_policy;
pub mod approval_profile;
mod ast_search;
mod authorization;
pub mod browser;
pub mod bubblewrap;
pub mod container;
pub mod debugger;
pub mod deny_paths;
mod direct;
pub mod download;
mod environment;
pub mod fake;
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionProfile {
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
    /// Folder that safe downloads write into. The sandbox mounts it read-only
    /// and, when the host allows it, with `noexec`.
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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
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
        query: String,
        kind: SearchKind,
        limit: usize,
        exclude: Vec<String>,
        #[serde(default)]
        regex: bool,
        #[serde(default)]
        case_insensitive: bool,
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
