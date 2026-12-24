//! Optional checks use trusted commands and the session-owned managed-job runtime.
//!
//! Explicit background checks remain authoritative. When none are configured,
//! root-level project markers select a small set of read-only-discoverable
//! checkers for on-demand `checks` runs. Detection never schedules work by
//! itself and never interpolates repository file content into a command.
use crate::{config::Config, jobs::Handle};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use spore_agent::Tool;
use spore_models::ToolDefinition;
use spore_policy::{ExecutionEnvironment, ExecutionError, Operation, ToolPolicy};
use spore_protocol::{JobStatus, JobSummary};
use std::{collections::BTreeSet, fs, io::Read, path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
mod tests;

const AUTO_CHECK_LIMIT: usize = 4;
const AUTO_INPUT_LIMIT: usize = 64;
const AUTO_SCAN_LIMIT: usize = 1024;
const AUTO_SCAN_DEPTH: usize = 5;
const MARKER_LIMIT: u64 = 262_144;
const INPUT_FILE_LIMIT: u64 = 1_048_576;
const SANDBOX_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const RUST_TEST_TIMEOUT_MS: u64 = 90_000;
const RUST_CLIPPY_TIMEOUT_MS: u64 = 60_000;
const NODE_TIMEOUT_MS: u64 = 60_000;
const PYTHON_TIMEOUT_MS: u64 = 60_000;
const GO_TIMEOUT_MS: u64 = 90_000;
const NODE_SCRIPTS: [&str; 3] = ["test", "build", "typecheck"];
const SKIP_DIRS: [&str; 20] = [
    ".git",
    ".hg",
    ".svn",
    ".venv",
    ".tox",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".next",
    ".nuxt",
    "__pycache__",
    "target",
    "node_modules",
    "vendor",
    "dist",
    "build",
    "out",
    "coverage",
    "venv",
    "env",
];

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub configuration: String,
    pub command: String,
    pub inputs: Vec<String>,
    pub timeout_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct DetectedCheck {
    pub name: String,
    pub language: String,
    pub command: String,
    pub timeout_ms: u64,
    #[serde(skip)]
    inputs: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Detection {
    pub languages: Vec<String>,
    pub selection: &'static str,
    pub checkers: Vec<DetectedCheck>,
    pub configured: Vec<String>,
    pub skipped: Vec<String>,
}

impl Detection {
    fn summary(&self) -> Value {
        json!({
            "languages": self.languages,
            "selection": self.selection,
            "checkers": self.checkers.iter().map(|check| check.name.as_str()).collect::<Vec<_>>(),
            "configured": self.configured,
        })
    }
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn root_file(workspace: &Path, name: &str) -> Option<fs::Metadata> {
    fs::symlink_metadata(workspace.join(name))
        .ok()
        .filter(|metadata| metadata.file_type().is_file())
}

fn root_marker(workspace: &Path, name: &str) -> bool {
    root_file(workspace, name).is_some()
}

fn root_directory(workspace: &Path, name: &str) -> bool {
    fs::symlink_metadata(workspace.join(name)).is_ok_and(|metadata| metadata.file_type().is_dir())
}

fn read_root(workspace: &Path, name: &str, limit: u64) -> Option<Vec<u8>> {
    let path = workspace.join(name);
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > limit {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn root_entries(workspace: &Path) -> Vec<std::ffi::OsString> {
    let Ok(entries) = fs::read_dir(workspace) else {
        return vec![];
    };
    let mut names: Vec<_> = entries
        .take(256)
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .collect();
    names.sort();
    names
}

fn python_has_tests(workspace: &Path) -> bool {
    if root_directory(workspace, "tests") || root_directory(workspace, "test") {
        return true;
    }
    root_marker(workspace, "conftest.py")
        || root_entries(workspace).into_iter().any(|name| {
            let name = name.to_string_lossy();
            (name.starts_with("test_") || name.ends_with("_test.py")) && name.ends_with(".py")
        })
}

fn python_has_pytest_config(workspace: &Path) -> bool {
    root_marker(workspace, "pytest.ini")
        || root_marker(workspace, "tox.ini")
        || root_marker(workspace, "conftest.py")
        || read_root(workspace, "pyproject.toml", MARKER_LIMIT)
            .is_some_and(|bytes| String::from_utf8_lossy(&bytes).contains("[tool.pytest"))
        || read_root(workspace, "setup.cfg", MARKER_LIMIT)
            .is_some_and(|bytes| String::from_utf8_lossy(&bytes).contains("[tool:pytest]"))
}

fn dotnet_marker(workspace: &Path) -> bool {
    root_entries(workspace).into_iter().any(|name| {
        let name = name.to_string_lossy().to_ascii_lowercase();
        [".sln", ".csproj", ".fsproj", ".vbproj"]
            .iter()
            .any(|extension| name.ends_with(extension))
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NodeManager {
    Npm,
    Pnpm,
    Yarn,
    Bun,
}

impl NodeManager {
    fn program(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
            Self::Bun => "bun",
        }
    }
}

fn node_manager(workspace: &Path) -> Result<NodeManager, &'static str> {
    let found = [
        (
            NodeManager::Npm,
            root_marker(workspace, "package-lock.json")
                || root_marker(workspace, "npm-shrinkwrap.json"),
        ),
        (NodeManager::Pnpm, root_marker(workspace, "pnpm-lock.yaml")),
        (NodeManager::Yarn, root_marker(workspace, "yarn.lock")),
        (
            NodeManager::Bun,
            root_marker(workspace, "bun.lock") || root_marker(workspace, "bun.lockb"),
        ),
    ];
    let managers: Vec<_> = found
        .into_iter()
        .filter_map(|(manager, present)| present.then_some(manager))
        .collect();
    match managers.as_slice() {
        [manager] => Ok(*manager),
        [] => Err("no recognized package-manager lockfile"),
        _ => Err("multiple package-manager lockfiles are ambiguous"),
    }
}

fn executable_in(path: &str, name: &str) -> bool {
    if name.is_empty() || name.contains('/') || name.contains('\\') {
        return false;
    }
    std::env::split_paths(std::ffi::OsStr::new(path)).any(|directory| {
        let candidate = directory.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let Ok(metadata) = fs::metadata(candidate) else {
            return false;
        };
        if !metadata.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            true
        }
    })
}

fn push_note(notes: &mut Vec<String>, note: impl Into<String>) {
    if notes.len() < 8 {
        notes.push(note.into().chars().take(160).collect());
    }
}

fn push_check(
    checkers: &mut Vec<DetectedCheck>,
    seen: &mut BTreeSet<String>,
    check: DetectedCheck,
) {
    if checkers.len() >= AUTO_CHECK_LIMIT
        || check.name.is_empty()
        || check.name.len() > 24
        || check.command.is_empty()
        || check.command.len() > 128
        || !(1..=110_000).contains(&check.timeout_ms)
        || check.inputs.len() > AUTO_INPUT_LIMIT
    {
        return;
    }
    if seen.insert(check.name.clone()) {
        checkers.push(check);
    }
}

fn collect_sources(
    root: &Path,
    relative: &Path,
    depth: usize,
    extensions: &[&str],
    files: &mut BTreeSet<String>,
    visited: &mut usize,
) {
    if depth > AUTO_SCAN_DEPTH || *visited >= AUTO_SCAN_LIMIT {
        return;
    }
    let Ok(entries) = fs::read_dir(root.join(relative)) else {
        return;
    };
    let mut names: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .collect();
    names.sort();
    for name in names {
        if *visited >= AUTO_SCAN_LIMIT {
            break;
        }
        *visited += 1;
        let child = relative.join(&name);
        match source_entry(root, &child, &name) {
            Entry::Skip => {}
            Entry::Directory => {
                collect_sources(root, &child, depth + 1, extensions, files, visited);
            }
            Entry::File => {
                let wanted = child
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extensions.contains(&extension));
                if wanted && let Some(path) = child.to_str() {
                    files.insert(path.to_string());
                }
            }
        }
    }
}

/// What the source scan does with one directory entry.
enum Entry {
    Skip,
    Directory,
    File,
}

/// Classify an entry. Symlinks, hidden or skipped directories, and large or
/// special files are left out.
fn source_entry(root: &Path, child: &Path, name: &std::ffi::OsStr) -> Entry {
    let Ok(metadata) = fs::symlink_metadata(root.join(child)) else {
        return Entry::Skip;
    };
    if metadata.file_type().is_symlink() {
        return Entry::Skip;
    }
    if metadata.is_dir() {
        let name = name.to_string_lossy();
        if name.starts_with('.') || SKIP_DIRS.contains(&name.as_ref()) {
            return Entry::Skip;
        }
        return Entry::Directory;
    }
    if metadata.is_file() && metadata.len() <= INPUT_FILE_LIMIT {
        Entry::File
    } else {
        Entry::Skip
    }
}

fn language_inputs(workspace: &Path, language: &str) -> Vec<String> {
    let (markers, extensions): (&[&str], &[&str]) = match language {
        "rust" => (
            &["Cargo.toml", "Cargo.lock", "rust-toolchain.toml"],
            &["rs"],
        ),
        "node" => (
            &["package.json", "tsconfig.json"],
            &["js", "jsx", "ts", "tsx", "mjs", "cjs", "vue", "svelte"],
        ),
        "python" => (
            &[
                "pyproject.toml",
                "setup.cfg",
                "requirements.txt",
                "pytest.ini",
                "tox.ini",
                "conftest.py",
            ],
            &["py", "pyi"],
        ),
        "go" => (&["go.mod", "go.sum"], &["go"]),
        _ => (&[], &[]),
    };
    let mut files = BTreeSet::new();
    for marker in markers {
        if root_file(workspace, marker).is_some_and(|metadata| metadata.len() <= INPUT_FILE_LIMIT) {
            files.insert((*marker).to_string());
        }
    }
    let mut visited = 0;
    collect_sources(
        workspace,
        Path::new(""),
        0,
        extensions,
        &mut files,
        &mut visited,
    );
    files.into_iter().take(AUTO_INPUT_LIMIT).collect()
}

/// Root-marker detection and bounded checker selection.
///
/// The executable lookup is injectable so tests are deterministic; production
/// callers pass the managed-shell PATH, not the host PATH.
fn detect_workspace(
    workspace: &Path,
    approvals: &[crate::project_trust::Approval],
    explicit: bool,
    tools: &dyn Fn(&str) -> bool,
) -> Detection {
    let python = [
        "pyproject.toml",
        "setup.cfg",
        "requirements.txt",
        "pytest.ini",
        "tox.ini",
    ]
    .iter()
    .any(|marker| root_marker(workspace, marker));
    let rust = root_marker(workspace, "Cargo.toml");
    let node = root_marker(workspace, "package.json");
    let typescript = node && root_marker(workspace, "tsconfig.json");
    let go = root_marker(workspace, "go.mod");
    let java = root_marker(workspace, "pom.xml") || root_marker(workspace, "build.gradle");
    let kotlin = root_marker(workspace, "build.gradle.kts");
    let ruby = root_marker(workspace, "Gemfile");
    let dotnet = dotnet_marker(workspace);

    let mut detection = Detection {
        languages: Vec::new(),
        selection: "none",
        checkers: Vec::new(),
        configured: Vec::new(),
        skipped: Vec::new(),
    };
    for (present, language) in [
        (rust, "rust"),
        (node, "node"),
        (typescript, "typescript"),
        (python, "python"),
        (go, "go"),
        (java, "java"),
        (kotlin, "kotlin"),
        (ruby, "ruby"),
        (dotnet, "dotnet"),
    ] {
        if present {
            detection.languages.push(language.into());
        }
    }
    if explicit {
        detection.selection = "explicit";
        push_note(
            &mut detection.skipped,
            "auto-detection disabled by configured background_checks",
        );
        return detection;
    }
    for language in ["java", "kotlin", "ruby", "dotnet"] {
        if detection.languages.iter().any(|value| value == language) {
            push_note(
                &mut detection.skipped,
                format!("{language}: detection only; no low-risk automatic checker"),
            );
        }
    }

    let mut seen = BTreeSet::new();
    let mut scan = Scan {
        workspace,
        tools,
        seen: &mut seen,
        detection: &mut detection,
    };
    if rust {
        scan.rust();
    }
    if node {
        scan.node(approvals);
    }
    if python {
        scan.python();
    }
    if go {
        scan.go();
    }
    detection.selection = if detection.checkers.is_empty() {
        "none"
    } else {
        "detected"
    };
    detection
}

/// One detection pass over the workspace root.
struct Scan<'a> {
    workspace: &'a Path,
    tools: &'a dyn Fn(&str) -> bool,
    seen: &'a mut BTreeSet<String>,
    detection: &'a mut Detection,
}

impl Scan<'_> {
    fn add(&mut self, check: DetectedCheck) {
        push_check(&mut self.detection.checkers, self.seen, check);
    }

    fn skip(&mut self, note: impl Into<String>) {
        push_note(&mut self.detection.skipped, note);
    }

    fn rust(&mut self) {
        if !(self.tools)("cargo") {
            self.skip("rust: cargo not found in sandbox PATH");
            return;
        }
        let inputs = language_inputs(self.workspace, "rust");
        self.add(DetectedCheck {
            name: "rust-test".into(),
            language: "rust".into(),
            command: format!("{} {}", quote("cargo"), quote("test")),
            timeout_ms: RUST_TEST_TIMEOUT_MS,
            inputs: inputs.clone(),
        });
        if (self.tools)("cargo-clippy") {
            self.add(DetectedCheck {
                name: "rust-clippy".into(),
                language: "rust".into(),
                command: format!("{} {}", quote("cargo"), quote("clippy")),
                timeout_ms: RUST_CLIPPY_TIMEOUT_MS,
                inputs,
            });
        } else {
            self.skip("rust-clippy: cargo-clippy not found in sandbox PATH");
        }
    }

    fn node(&mut self, approvals: &[crate::project_trust::Approval]) {
        let package = crate::project_trust::approved_bytes(
            self.workspace,
            Path::new("package.json"),
            approvals,
        );
        let bytes = match package {
            Ok((_, bytes, _)) => bytes,
            Err(_) => {
                self.skip("node: package.json is untrusted or changed; add its reviewed hash");
                return;
            }
        };
        let Ok(package) = serde_json::from_slice::<Value>(&bytes) else {
            self.skip("node: package.json is not valid JSON");
            return;
        };
        let scripts = package
            .get("scripts")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let existing = NODE_SCRIPTS
            .iter()
            .copied()
            .filter(|name| {
                scripts
                    .get(*name)
                    .and_then(Value::as_str)
                    .is_some_and(|body| !body.trim().is_empty())
            })
            .collect::<Vec<_>>();
        if existing.is_empty() {
            self.skip("node: no test, build, or typecheck script");
            return;
        }
        let manager = match node_manager(self.workspace) {
            Ok(manager) => manager,
            Err(reason) => {
                self.skip(format!("node: {reason}"));
                return;
            }
        };
        if !(self.tools)(manager.program()) {
            self.skip(format!(
                "node: {} not found in sandbox PATH",
                manager.program()
            ));
            return;
        }
        let inputs = language_inputs(self.workspace, "node");
        for script in existing {
            self.add(DetectedCheck {
                name: format!("node-{script}"),
                language: "node".into(),
                command: format!(
                    "{} {} {}",
                    quote(manager.program()),
                    quote("run"),
                    quote(script)
                ),
                timeout_ms: NODE_TIMEOUT_MS,
                inputs: inputs.clone(),
            });
        }
    }

    fn python(&mut self) {
        if !(python_has_tests(self.workspace) || python_has_pytest_config(self.workspace)) {
            self.skip("python: no root tests or pytest configuration");
            return;
        }
        if !(self.tools)("pytest") {
            self.skip("python: pytest not found in sandbox PATH");
            return;
        }
        let inputs = language_inputs(self.workspace, "python");
        self.add(DetectedCheck {
            name: "python-test".into(),
            language: "python".into(),
            command: quote("pytest"),
            timeout_ms: PYTHON_TIMEOUT_MS,
            inputs,
        });
    }

    fn go(&mut self) {
        if !(self.tools)("go") {
            self.skip("go: go not found in sandbox PATH");
            return;
        }
        let inputs = language_inputs(self.workspace, "go");
        self.add(DetectedCheck {
            name: "go-test".into(),
            language: "go".into(),
            command: format!("{} {} {}", quote("go"), quote("test"), quote("./...")),
            timeout_ms: GO_TIMEOUT_MS,
            inputs,
        });
    }
}

fn sandbox_executable(name: &str) -> bool {
    executable_in(SANDBOX_PATH, name)
}

#[derive(Clone)]
pub struct Checks {
    config: Config,
    jobs: Handle,
    gate: Arc<tokio::sync::Mutex<()>>,
}
struct Identified {
    shell: String,
    revision: String,
    input: String,
    timeout_ms: u64,
    scope: &'static str,
}
impl Checks {
    pub fn new(config: Config, jobs: Handle) -> Self {
        Self {
            config,
            jobs,
            gate: Arc::new(tokio::sync::Mutex::new(())),
        }
    }
    fn policy(&self, cancel: &CancellationToken) -> Result<(), ExecutionError> {
        let policy = ToolPolicy::new(self.config.mode, self.config.tools.clone());
        for name in ["checks", "jobs", "bash"] {
            policy.authorize(name, false, cancel)?;
        }
        Ok(())
    }
    fn detection(&self) -> Detection {
        let explicit = !self.config.background_checks.is_empty();
        let mut detection = detect_workspace(
            &self.config.workspace,
            &self.config.project_trust,
            explicit,
            &sandbox_executable,
        );
        if explicit {
            detection.configured = self.config.background_checks.keys().cloned().collect();
        }
        detection
    }
    fn detected_in(
        &self,
        detection: &Detection,
        name: &str,
    ) -> Result<DetectedCheck, ExecutionError> {
        if !self.config.background_checks.is_empty() {
            return Err(ExecutionError::Denied("unknown configured check".into()));
        }
        detection
            .checkers
            .iter()
            .find(|check| check.name == name)
            .cloned()
            .ok_or_else(|| {
                let available = detection
                    .checkers
                    .iter()
                    .map(|check| check.name.clone())
                    .collect::<Vec<_>>();
                if available.is_empty() {
                    ExecutionError::Denied("no detected checks are available".into())
                } else {
                    ExecutionError::Denied(format!(
                        "unknown detected check; available: {}",
                        available.join(", ")
                    ))
                }
            })
    }
    async fn fingerprint(
        &self,
        paths: &[String],
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        let mut hash = Sha256::new();
        if !paths.is_empty() {
            if cancel.is_cancelled() {
                return Err(ExecutionError::Cancelled);
            }
            let requests = paths
                .iter()
                .map(|path| spore_policy::ReadBatchRequest::fingerprint(path.clone()))
                .collect();
            let output = environment
                .execute(Operation::ReadBatch { requests }, cancel.clone())
                .await?;
            if cancel.is_cancelled() {
                return Err(ExecutionError::Cancelled);
            }
            if output.exit_code != 0 {
                return Err(ExecutionError::Failed(format!(
                    "batch fingerprint exited with code {}",
                    output.exit_code
                )));
            }
            let entries: Vec<spore_policy::ReadBatchEntry> = serde_json::from_str(&output.stdout)
                .map_err(|error| {
                ExecutionError::Failed(format!("invalid batch fingerprint result: {error}"))
            })?;
            if entries.len() != paths.len() {
                return Err(ExecutionError::Failed(
                    "batch fingerprint returned the wrong entry count".into(),
                ));
            }
            for (path, entry) in paths.iter().zip(entries) {
                if let Some(error) = entry.error {
                    return Err(if entry.denied {
                        ExecutionError::Denied(error)
                    } else {
                        ExecutionError::Failed(error)
                    });
                }
                let Some(value) = entry.hash else {
                    return Err(ExecutionError::Failed(
                        "batch fingerprint returned no hash".into(),
                    ));
                };
                hash.update((path.len() as u64).to_le_bytes());
                hash.update(path.as_bytes());
                hash.update(value.as_bytes());
            }
        }
        Ok(format!("{:x}", hash.finalize())[..16].into())
    }
    async fn identity(
        &self,
        name: &str,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<Identified, ExecutionError> {
        self.identity_with(name, environment, cancel, None).await
    }
    async fn identity_with(
        &self,
        name: &str,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
        detection: Option<&Detection>,
    ) -> Result<Identified, ExecutionError> {
        self.policy(&cancel)?;
        if let Some(check) = self.config.background_checks.get(name) {
            let check = check.clone();
            let command = self.config.project_command(
                Path::new(&check.configuration),
                "checks",
                &check.command,
            )?;
            let program = command
                .program()
                .to_str()
                .ok_or_else(|| ExecutionError::Denied("check executable must be UTF-8".into()))?;
            let shell = std::iter::once(program)
                .chain(command.arguments().iter().map(String::as_str))
                .map(quote)
                .collect::<Vec<_>>()
                .join(" ");
            let mut hash = Sha256::new();
            hash.update(command.configuration_sha256());
            hash.update(check.timeout_ms.to_le_bytes());
            let revision = format!("{:x}", hash.finalize())[..16].to_string();
            let input = self.fingerprint(&check.inputs, environment, cancel).await?;
            return Ok(Identified {
                shell,
                revision,
                input,
                timeout_ms: check.timeout_ms,
                scope: "explicit_files",
            });
        }
        let owned_detection;
        let detection = match detection {
            Some(detection) => detection,
            None => {
                owned_detection = self.detection();
                &owned_detection
            }
        };
        let check = self.detected_in(detection, name)?;
        let mut hash = Sha256::new();
        hash.update(b"spore-auto-check-v1\0");
        hash.update(check.command.as_bytes());
        hash.update(check.timeout_ms.to_le_bytes());
        let revision = format!("{:x}", hash.finalize())[..16].to_string();
        let input = self.fingerprint(&check.inputs, environment, cancel).await?;
        Ok(Identified {
            shell: check.command,
            revision,
            input,
            timeout_ms: check.timeout_ms,
            scope: "bounded_language_files",
        })
    }
    async fn baseline(
        &self,
        name: &str,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<(), ExecutionError> {
        let identity = self.identity(name, environment, cancel.clone()).await?;
        let session = self.jobs.session()?;
        let prefix = format!("base-{name}-{}-", identity.revision);
        let jobs = self.jobs.list(&session).await?;
        let existing = jobs
            .iter()
            .find(|job| job.id.starts_with(&prefix))
            .map(|job| job.id.clone());
        let id = existing.unwrap_or_else(|| format!("{prefix}{}", identity.input));
        if !jobs.iter().any(|job| job.id == id) {
            self.jobs
                .start(&session, &id, &identity.shell, identity.timeout_ms)
                .await?;
        }
        let result = self.jobs.wait(&session, &id, 30_000, cancel).await?;
        if result.status == JobStatus::Running {
            self.jobs.cancel(&session, &id).await?;
        }
        Ok(())
    }
    async fn schedule(
        &self,
        name: &str,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<Value, ExecutionError> {
        let identity = self.identity(name, environment, cancel).await?;
        let session = self.jobs.session()?;
        let prefix = format!("check-{name}-{}-", identity.revision);
        let id = format!("{prefix}{}", identity.input);
        for job in self.jobs.list(&session).await? {
            if job.id == format!("base-{name}-{}-{}", identity.revision, identity.input) {
                return Ok(json!(job));
            }
            if job.status == JobStatus::Running && job.id.starts_with(&prefix) && job.id != id {
                self.jobs.cancel(&session, &job.id).await?;
            }
        }
        Ok(json!(
            self.jobs
                .start(&session, &id, &identity.shell, identity.timeout_ms)
                .await?
        ))
    }
    async fn report(
        &self,
        name: &str,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<Value, ExecutionError> {
        let detection = self.detection();
        let identity = self
            .identity_with(name, environment, cancel, Some(&detection))
            .await?;
        let session = self.jobs.session()?;
        let id = format!("check-{name}-{}-{}", identity.revision, identity.input);
        let jobs = self.jobs.list(&session).await?;
        let current = jobs.iter().find(|job| {
            job.id == id
                || job.id == format!("base-{name}-{}-{}", identity.revision, identity.input)
        });
        let baseline = jobs.iter().find(|job| {
            job.id
                .starts_with(&format!("base-{name}-{}-", identity.revision))
        });
        let Some(current) = current else {
            return Ok(json!({
                "check": name,
                "stale": true,
                "message": "no result matches current inputs",
                "detection": detection.summary(),
            }));
        };
        let output = self.jobs.output(&session, &current.id).await?;
        let mut classification = "unclassified";
        let mut baseline_problem = None;
        if current.status == JobStatus::Succeeded {
            classification = "clean";
        }
        if current.status == JobStatus::Failed
            && !current.truncated
            && valid_failure(current)
            && let Some(baseline) = baseline
        {
            if baseline.status == JobStatus::Succeeded {
                classification = "new_failure";
            } else if baseline.status == JobStatus::Failed
                && !baseline.truncated
                && valid_failure(baseline)
            {
                let before = self.jobs.output(&session, &baseline.id).await?;
                if before["output"] == output["output"] && before["error"] == output["error"] {
                    classification = "existing_failure";
                } else {
                    classification = "changed_failure";
                }
            } else {
                baseline_problem = Some(baseline_problem_text(baseline));
            }
        }
        let mut report = json!({
            "check": name,
            "stale": false,
            "classification": classification,
            "input_scope": identity.scope,
            "workspace_snapshot": false,
            "detection": detection.summary(),
            "job": output,
        });
        if let Some(problem) = baseline_problem {
            report["baseline_problem"] = json!(problem);
        }
        Ok(report)
    }
}

/// A checker failure has a positive exit code that is not a timeout (124), a
/// usage error (125), or a cancellation (130). Other codes say nothing about
/// the code under check, so they cannot support a comparison.
fn valid_failure(job: &JobSummary) -> bool {
    job.exit_code
        .is_some_and(|code| code > 0 && ![124, 125, 130].contains(&code))
}

fn baseline_problem_text(baseline: &JobSummary) -> String {
    match (baseline.status, baseline.exit_code) {
        (JobStatus::Failed, Some(code)) if !valid_failure(baseline) => {
            format!("baseline ended with exit code {code}, so it is not a valid comparison")
        }
        (JobStatus::Failed, _) => "baseline output was truncated".into(),
        (status, _) => format!("baseline ended with status {status:?}"),
    }
}

pub(crate) fn wrap(checks: &Checks, tools: Vec<Arc<dyn Tool>>) -> Vec<Arc<dyn Tool>> {
    tools
        .into_iter()
        .map(|inner| {
            if matches!(inner.definition().name.as_str(), "write" | "edit") {
                Arc::new(AfterEdit {
                    checks: checks.clone(),
                    inner,
                }) as Arc<dyn Tool>
            } else {
                inner
            }
        })
        .collect()
}
struct AfterEdit {
    checks: Checks,
    inner: Arc<dyn Tool>,
}
#[async_trait]
impl Tool for AfterEdit {
    fn reset_session(&self) {
        self.inner.reset_session();
    }
    fn definition(&self) -> ToolDefinition {
        self.inner.definition()
    }
    fn read_only(&self) -> bool {
        self.inner.read_only()
    }
    fn prompt_snippet(&self) -> Option<&'static str> {
        self.inner.prompt_snippet()
    }
    async fn execute(
        &self,
        arguments: Value,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        let batch = self.inner.definition().name == "edit" && arguments.get("files").is_some();
        let paths: Vec<_> = arguments
            .get("path")
            .into_iter()
            .chain(
                arguments
                    .get("files")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|file| file.get("path")),
            )
            .filter_map(Value::as_str)
            .map(|path| {
                let path = Path::new(path);
                path.strip_prefix(&self.checks.config.workspace)
                    .unwrap_or(path)
                    .components()
                    .filter(|part| !matches!(part, std::path::Component::CurDir))
                    .collect::<std::path::PathBuf>()
            })
            .collect();
        let names: Vec<_> = self
            .checks
            .config
            .background_checks
            .iter()
            .filter(|(_, check)| {
                paths
                    .iter()
                    .any(|path| check.inputs.iter().any(|input| Path::new(input) == path))
            })
            .map(|(name, _)| name.clone())
            .collect();
        if names.is_empty() {
            return self.inner.execute(arguments, environment, cancel).await;
        }
        let _gate = tokio::select! { guard = self.checks.gate.lock() => guard, _ = cancel.cancelled() => return Err(ExecutionError::Cancelled) };
        let mut notes = Vec::new();
        for name in &names {
            if let Err(error) = self
                .checks
                .baseline(name, environment, cancel.clone())
                .await
            {
                notes.push(json!({"check":name,"baseline_unavailable":error.to_string()}));
            }
        }
        if cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        let written = self
            .inner
            .execute(arguments, environment, cancel.clone())
            .await;
        // A batch error may follow successful writes. Schedule conservatively
        // without changing the tool's partial-result/error contract. Single-file
        // errors retain their previous behavior.
        if written.is_err() && !batch {
            return written;
        }
        for name in names {
            notes.push(
                match self
                    .checks
                    .schedule(&name, environment, cancel.clone())
                    .await
                {
                    Ok(job) => json!({"check":name,"scheduled":job}),
                    Err(error) => json!({"check":name,"check_unavailable":error.to_string()}),
                },
            );
        }
        let written = written?;
        Ok(format!(
            "{written}\n[background-checks]\n{}",
            json!({"write_succeeded":true,"checks":notes})
        ))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    action: String,
    name: Option<String>,
}
#[async_trait]
impl Tool for Checks {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition { name: "checks".into(), description: "Run, inspect, or detect a host-configured compiler/test check. Explicit background_checks stay authoritative. When none are configured, root manifests select a bounded set of checkers (Rust, Node, Python, Go) shown by `detect` or `status` without a name. Detected checkers are never scheduled by edits; run one explicitly. Node scripts require a reviewed package.json hash. Requires ACT, jobs, bash, and sandbox policy.".into(), parameters: json!({"type":"object","additionalProperties":false,"required":["action"],"properties":{"action":{"type":"string","enum":["run","status","detect"]},"name":{"type":"string"}}}) }
    }
    fn read_only(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        arguments: Value,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        let args: Arguments = serde_json::from_value(arguments)
            .map_err(|error| ExecutionError::Denied(error.to_string()))?;
        let value = match args.action.as_str() {
            "run" => {
                let name = args
                    .name
                    .as_deref()
                    .ok_or_else(|| ExecutionError::Denied("check run requires name".into()))?;
                let _gate = tokio::select! { guard = self.gate.lock() => guard, _ = cancel.cancelled() => return Err(ExecutionError::Cancelled) };
                self.baseline(name, environment, cancel.clone()).await?;
                self.schedule(name, environment, cancel).await?
            }
            "status" => match args.name.as_deref() {
                Some(name) => self.report(name, environment, cancel).await?,
                None => {
                    self.policy(&cancel)?;
                    json!(self.detection())
                }
            },
            "detect" => {
                if args.name.is_some() {
                    return Err(ExecutionError::Denied(
                        "check detect does not take a name".into(),
                    ));
                }
                self.policy(&cancel)?;
                json!(self.detection())
            }
            _ => return Err(ExecutionError::Denied("unknown check action".into())),
        };
        Ok(value.to_string())
    }
}
