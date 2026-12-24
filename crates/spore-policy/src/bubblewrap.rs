use crate::{
    ExecutionBackend, ExecutionEnvironment, ExecutionError, ExecutionOutput, ExecutionProfile,
    Isolation, Operation, quota,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

pub struct BubblewrapBackend {
    worker: PathBuf,
    scan_limit: usize,
    container: Option<crate::container::Runtime>,
}
pub const DEFAULT_SCAN_LIMIT: usize = 1_000_000;
pub const MAX_SCAN_LIMIT: usize = 1_000_000;
/// Runs the disk watcher for one operation. With no limit it does nothing and
/// passes the caller token through unchanged.
struct ScratchGuard {
    token: CancellationToken,
    done: CancellationToken,
    watcher: Option<tokio::task::JoinHandle<()>>,
    found: std::sync::Arc<std::sync::Mutex<Option<crate::scratch_limit::Exceeded>>>,
    directory: Option<PathBuf>,
}

impl ScratchGuard {
    fn start(limit: Option<u64>, roots: Vec<PathBuf>, cancel: &CancellationToken) -> Self {
        let found = std::sync::Arc::new(std::sync::Mutex::new(None));
        let done = CancellationToken::new();
        let Some(limit) = limit else {
            return Self {
                token: cancel.clone(),
                done,
                watcher: None,
                found,
                directory: None,
            };
        };
        // The child token ends with the caller token, and the watcher can also
        // end it alone. The caller token itself stays untouched.
        let token = cancel.child_token();
        let directory = roots.last().cloned();
        let watcher = tokio::spawn(crate::scratch_limit::watch(
            roots,
            limit,
            crate::scratch_limit::CHECK_INTERVAL,
            done.clone(),
            token.clone(),
            found.clone(),
        ));
        Self {
            token,
            done,
            watcher: Some(watcher),
            found,
            directory,
        }
    }

    fn token(&self) -> CancellationToken {
        self.token.clone()
    }

    /// End the watcher and turn a cancel that the watcher caused into the named
    /// error. A cancel that the caller caused stays a plain cancel.
    fn finish<T>(
        self,
        result: Result<T, ExecutionError>,
        caller: &CancellationToken,
    ) -> Result<T, ExecutionError> {
        self.done.cancel();
        if let Some(watcher) = &self.watcher {
            watcher.abort();
        }
        if caller.is_cancelled() {
            return result;
        }
        let exceeded = self.found.lock().ok().and_then(|mut slot| slot.take());
        match (exceeded, &self.directory) {
            (Some(exceeded), Some(directory)) => {
                Err(ExecutionError::Failed(exceeded.message(directory)))
            }
            _ => result,
        }
    }
}

impl Drop for ScratchGuard {
    /// An abandoned or cancelled operation drops its guard without `finish`. Stop the
    /// watcher here so recurring scans never outlive the operation. A blocking scan that
    /// already started may finish, but it schedules no follow-up.
    fn drop(&mut self) {
        self.done.cancel();
        if let Some(watcher) = &self.watcher {
            watcher.abort();
        }
    }
}

#[cfg(test)]
mod scratch_guard_tests {
    use super::*;

    #[tokio::test]
    async fn dropping_a_below_limit_guard_stops_its_watcher() {
        let root = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let guard = ScratchGuard::start(Some(1 << 40), vec![root.path().into()], &cancel);
        let watcher = guard.watcher.as_ref().unwrap().abort_handle();
        let done = guard.done.clone();
        tokio::task::yield_now().await;
        assert!(!watcher.is_finished());
        drop(guard);
        assert!(done.is_cancelled());
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        assert!(watcher.is_finished());
        assert!(!cancel.is_cancelled(), "the caller token stays untouched");
    }

    #[tokio::test]
    async fn repeated_abandoned_operations_return_to_a_zero_baseline() {
        let root = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let mut handles = Vec::new();
        for _ in 0..32 {
            let guard = ScratchGuard::start(Some(1 << 40), vec![root.path().into()], &cancel);
            handles.push(guard.watcher.as_ref().unwrap().abort_handle());
            drop(guard);
        }
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        assert!(handles.iter().all(|handle| handle.is_finished()));
    }

    #[tokio::test]
    async fn a_dropped_guard_leaves_no_watcher_to_schedule_follow_up_scans() {
        let root = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let guard = ScratchGuard::start(Some(1 << 40), vec![root.path().into()], &cancel);
        let watcher = guard.watcher.as_ref().unwrap().abort_handle();
        // The first interval tick is consumed at start. Drop before the next scan.
        tokio::task::yield_now().await;
        drop(guard);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(watcher.is_finished());
    }

    #[tokio::test]
    async fn normal_finish_keeps_its_result_and_stops_the_watcher() {
        let root = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let guard = ScratchGuard::start(Some(1 << 40), vec![root.path().into()], &cancel);
        let watcher = guard.watcher.as_ref().unwrap().abort_handle();
        let result = guard.finish(Ok(7), &cancel);
        assert_eq!(result.unwrap(), 7);
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        assert!(watcher.is_finished());
    }
}

/// The private `/tmp` of one session on the host. The directory belongs to the
/// session and outlives one environment, so a sandbox switch keeps the files
/// that a build wrote there. The storage cleanup removes it after the session
/// ends. The environment never removes it, because a second environment of the
/// same session may still use it.
struct SessionTmp {
    path: PathBuf,
}

impl SessionTmp {
    /// The directory for this profile, or `None` when the profile has no session
    /// scratch root to take the session id from.
    fn prepare(profile: &ExecutionProfile) -> Result<Option<Self>, ExecutionError> {
        let Some(scratch) = profile.scratch.as_deref() else {
            return Ok(None);
        };
        let Some(id) = scratch.file_name().and_then(|name| name.to_str()) else {
            return Ok(None);
        };
        // The id comes from the name of the scratch root. A root that does not
        // follow the `shell/<session id>` layout has no session to name, so it
        // keeps the in-memory `/tmp`. A name that is not a plain id is never
        // placed into a path.
        if !crate::private_tmp::valid_id(id) {
            return Ok(None);
        }
        // The state directory is two levels above `shell/<id>`.
        let Some(state_tmp) = scratch.parent().map(|shell| shell.join("tmp")) else {
            return Ok(None);
        };
        let placed = crate::private_tmp::place(
            &crate::private_tmp::host_tmp(),
            &state_tmp,
            id,
            &crate::private_tmp::filesystem_kind,
        )?;
        crate::private_tmp::ensure(&placed.path)?;
        if let Some(notice) = placed.notice {
            eprintln!("spore: {notice}");
        }
        Ok(Some(Self { path: placed.path }))
    }
}

/// The private output directory of one environment. It holds the worker home,
/// the tool caches, and the files that a command writes below `/output`. The
/// directory goes away when the last reference to the environment drops, so a
/// job that still holds the environment keeps its data. A killed process never
/// reaches this code, so the storage cleanup also removes an abandoned one.
struct OutputDirectory(PathBuf);

impl OutputDirectory {
    fn create(scratch: Option<&Path>) -> std::io::Result<Self> {
        let path = crate::process::private_directory_in(scratch, "spore-sandbox-output-")?.keep();
        let directory = Self(path);
        // The marker tells the storage cleanup that this process owns the tree.
        // A failure is not fatal: the cleanup then falls back to the age rule.
        let _ = crate::scratch_owner::claim(&directory.0);
        Ok(directory)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for OutputDirectory {
    fn drop(&mut self) {
        remove_output_tree(&self.0);
    }
}

/// Remove a tree that may hold read-only files and directories. A tool such as
/// `go` writes a module cache with no write bit, and a plain removal fails on
/// it. A symlink is unlinked and never followed.
pub fn remove_output_tree(root: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fn open_up(path: &Path, depth: usize) {
        let Ok(metadata) = std::fs::symlink_metadata(path) else {
            return;
        };
        if !metadata.is_dir() || depth > 64 {
            return;
        }
        if metadata.permissions().mode() & 0o700 != 0o700 {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
        }
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.filter_map(Result::ok) {
                open_up(&entry.path(), depth + 1);
            }
        }
    }
    open_up(root, 0);
    let _ = std::fs::remove_dir_all(root);
}

const SANDBOX_DOCUMENTS: &str = "/run/spore-documents";

pub struct BubblewrapEnvironment {
    profile: ExecutionProfile,
    worker: PathBuf,
    masks: Vec<(PathBuf, bool)>,
    /// Write-denied paths that mount read-only: `(host_path, sandbox_target)`.
    read_only_masks: Vec<(PathBuf, PathBuf)>,
    /// The download folder, remounted `noexec` before `bwrap` starts.
    noexec: Option<PathBuf>,
    output: OutputDirectory,
    /// Extracted document text, mounted for read operations only.
    documents: tempfile::TempDir,
    /// The private `/tmp` of this session on the host. `None` keeps the old
    /// in-memory `--tmpfs /tmp`, for a profile with no session scratch root.
    session_tmp: Option<SessionTmp>,
    /// Limit for the scratch of this session, in bytes. `None` means no limit.
    scratch_limit_bytes: Option<u64>,
    lifetime: CancellationToken,
    lsp: tokio::sync::Semaphore,
    container: Option<crate::container::Runtime>,
    ledger: std::sync::Arc<quota::QuotaLedger>,
    quota: quota::QuotaReport,
    /// Host paths that the sandbox maps read-only, resolved once per environment.
    system: Vec<(PathBuf, Option<PathBuf>)>,
    /// Minimal resolver files exposed read-only when shell networking is enabled.
    /// Each entry is `(host_source, sandbox_target)` so a host symlink still
    /// appears at the path glibc expects.
    resolver: Vec<(PathBuf, PathBuf)>,
    /// Canonical host `$HOME`, mounted read-only at the same path in the sandbox.
    home: Option<PathBuf>,
    /// The name that the host gives the home. It differs from `home` when the
    /// host path crosses a symlink, and the sandbox then links it to `home`.
    home_name: Option<PathBuf>,
    toolchains: crate::toolchains::Toolchains,
    toolchain_masks: Vec<(PathBuf, bool)>,
}
impl BubblewrapBackend {
    pub fn with_container(mut self, runtime: crate::container::Runtime) -> Self {
        self.container = Some(runtime);
        self
    }
    pub fn new(worker: PathBuf) -> Self {
        Self {
            worker,
            scan_limit: DEFAULT_SCAN_LIMIT,
            container: None,
        }
    }
    pub fn with_scan_limit(worker: PathBuf, scan_limit: usize) -> Result<Self, ExecutionError> {
        if !(1..=MAX_SCAN_LIMIT).contains(&scan_limit) {
            return Err(ExecutionError::Denied(
                "sandbox scan limit must be between 1 and 1000000".into(),
            ));
        }
        Ok(Self {
            worker,
            scan_limit,
            container: None,
        })
    }
}

pub(super) fn protected(name: &str) -> bool {
    name == ".env"
        || name.starts_with(".env.")
        || [
            ".ssh",
            ".aws",
            ".azure",
            ".kube",
            ".gnupg",
            ".netrc",
            ".npmrc",
            "npmrc",
            "pip.conf",
            "pip.ini",
            ".pypirc",
            ".git-credentials",
            "credentials.toml",
        ]
        .contains(&name)
}
fn scan(
    root: &Path,
    target: &Path,
    masks: &mut Vec<(PathBuf, bool)>,
    count: &mut usize,
    limit: usize,
) -> Result<(), ExecutionError> {
    scan_with_names(root, target, masks, &ScanNames::default(), count, limit)
}

/// Name patterns that scan every directory, derived from deny rules starting
/// with `**/`. The keys identify a cache entry and the matchers test entries.
#[derive(Clone, Default)]
struct ScanNames {
    keys: Vec<String>,
    matchers: Vec<globset::GlobMatcher>,
}

fn deny_name_patterns(paths: &crate::deny_paths::DenyPaths) -> ScanNames {
    let mut names = ScanNames::default();
    for name in paths
        .deny_read
        .iter()
        .filter_map(|rule| rule.strip_prefix("**/"))
        .filter(|name| !name.contains('/'))
    {
        if let Ok(glob) = globset::GlobBuilder::new(name)
            .literal_separator(true)
            .build()
        {
            names.keys.push(name.to_owned());
            names.matchers.push(glob.compile_matcher());
        }
    }
    names
}

#[derive(Clone, Eq, PartialEq)]
struct ChangeStamp {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    mtime: i64,
    #[cfg(unix)]
    mtime_nsec: i64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    #[cfg(not(unix))]
    modified: Option<std::time::SystemTime>,
    #[cfg(not(unix))]
    len: u64,
}

fn change_stamp(path: &Path) -> Option<ChangeStamp> {
    let metadata = fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(ChangeStamp {
            dev: metadata.dev(),
            ino: metadata.ino(),
            mtime: metadata.mtime(),
            mtime_nsec: metadata.mtime_nsec(),
            ctime: metadata.ctime(),
            ctime_nsec: metadata.ctime_nsec(),
        })
    }
    #[cfg(not(unix))]
    {
        Some(ChangeStamp {
            modified: metadata.modified().ok(),
            len: metadata.len(),
        })
    }
}

#[derive(Clone)]
enum DirChild {
    Mask(std::ffi::OsString, bool),
    Dir(std::ffi::OsString),
}

struct CachedDir {
    stamp: ChangeStamp,
    total: usize,
    children: Vec<DirChild>,
}

#[derive(Clone, Eq, PartialEq, Hash)]
struct DirCacheKey {
    root: PathBuf,
    names: Vec<String>,
}

/// Directory scan results keyed by directory metadata. A new environment
/// checks the directory stamp and reuses unchanged results. Recursion still
/// checks every directory, so a change in a nested directory invalidates only
/// that directory.
static DIR_CACHE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<DirCacheKey, std::sync::Arc<CachedDir>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));
const DIR_CACHE_LIMIT: usize = 200_000;

#[allow(clippy::too_many_arguments)]
fn scan_with_names(
    root: &Path,
    target: &Path,
    masks: &mut Vec<(PathBuf, bool)>,
    names: &ScanNames,
    count: &mut usize,
    limit: usize,
) -> Result<(), ExecutionError> {
    let start = change_stamp(root);
    let key = DirCacheKey {
        root: root.to_path_buf(),
        names: names.keys.clone(),
    };
    let cached = start.as_ref().and_then(|stamp| {
        DIR_CACHE.lock().ok().and_then(|cache| {
            cache
                .get(&key)
                .filter(|cached| &cached.stamp == stamp)
                .cloned()
        })
    });
    if let Some(cached) = cached {
        let next = count.saturating_add(cached.total);
        if next > limit {
            *count = next;
            return Err(ExecutionError::Denied(format!(
                "secret-path scan exceeds {limit} entries; narrow mounted roots or explicitly set --sandbox-scan-limit (maximum {MAX_SCAN_LIMIT})"
            )));
        }
        *count = next;
        for child in &cached.children {
            match child {
                DirChild::Mask(name, is_dir) => {
                    masks.push((target.join(name), *is_dir));
                }
                DirChild::Dir(name) => {
                    scan_with_names(
                        &root.join(name),
                        &target.join(name),
                        masks,
                        names,
                        count,
                        limit,
                    )?;
                }
            }
        }
        return Ok(());
    }
    let mut total = 0;
    let mut children = Vec::new();
    for entry in fs::read_dir(root)? {
        total += 1;
        *count += 1;
        if *count > limit {
            return Err(ExecutionError::Denied(format!(
                "secret-path scan exceeds {limit} entries; narrow mounted roots or explicitly set --sandbox-scan-limit (maximum {MAX_SCAN_LIMIT})"
            )));
        }
        let entry = entry?;
        let kind = entry.file_type()?;
        let file_name = entry.file_name();
        let text = file_name.to_string_lossy();
        if protected(&text)
            || names
                .matchers
                .iter()
                .any(|pattern| pattern.is_match(text.as_ref()))
        {
            children.push(DirChild::Mask(file_name, kind.is_dir()));
        } else if kind.is_dir() {
            children.push(DirChild::Dir(file_name));
        }
    }
    let end = change_stamp(root);
    if let (Some(before), Some(after)) = (&start, &end)
        && before == after
        && let Ok(mut cache) = DIR_CACHE.lock()
        && cache.len() < DIR_CACHE_LIMIT
    {
        cache.insert(
            key,
            std::sync::Arc::new(CachedDir {
                stamp: after.clone(),
                total,
                children: children.clone(),
            }),
        );
    }
    for child in &children {
        match child {
            DirChild::Mask(name, is_dir) => {
                masks.push((target.join(name), *is_dir));
            }
            DirChild::Dir(name) => {
                scan_with_names(
                    &root.join(name),
                    &target.join(name),
                    masks,
                    names,
                    count,
                    limit,
                )?;
            }
        }
    }
    Ok(())
}

/// How many hard-denial masks one sandbox accepts. Each mask becomes two
/// `bwrap` arguments, so the list stays bounded and a larger list fails with a
/// named error instead of a truncated confinement.
pub const MAX_DENY_MASKS: usize = 256;

/// The literal part of a deny pattern, below the first glob character. A rule
/// such as `~/.ssh/**` gives `~/.ssh`, so the mask names the path directly
/// instead of walking a whole tree. A rule that starts with `**` has no base;
/// the existing name scan covers the usual secret names such as `.env`.
fn literal_base(rule: &str, home: &Path) -> Option<PathBuf> {
    let expanded = match rule.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if rule.starts_with('/') => PathBuf::from(rule),
        None => return None,
    };
    let text = expanded.to_string_lossy();
    let cut = text.find(['*', '?', '[', '{']).unwrap_or(text.len());
    let base = text[..cut].trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    Some(PathBuf::from(base))
}

/// Mask the deny paths that exist inside one mounted root. `root` is the host
/// directory and `sandbox` its path inside the sandbox.
fn deny_masks(
    deny: &crate::deny_paths::DenyMatcher,
    paths: &crate::deny_paths::DenyPaths,
    home: &Path,
    root: &Path,
    sandbox: &Path,
    empty_masks: &mut Vec<(PathBuf, bool)>,
    read_only_masks: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(), ExecutionError> {
    use crate::deny_paths::Access;
    let mut host = Vec::new();
    for rule in &paths.deny_read {
        if let Some(base) = literal_base(rule, home)
            && base.exists()
        {
            host.push(base);
        }
    }
    let mut writable = Vec::new();
    for rule in &paths.deny_write {
        if let Some(base) = literal_base(rule, home)
            && base.exists()
            && !host.contains(&base)
        {
            writable.push(base);
        }
    }
    for path in host {
        let Some(target) = sandbox_target(&path, root, sandbox) else {
            continue;
        };
        if empty_masks.len() + read_only_masks.len() >= MAX_DENY_MASKS {
            return Err(ExecutionError::Denied(format!(
                "deny-path masks exceed {MAX_DENY_MASKS} entries; narrow a deny pattern"
            )));
        }
        let is_dir = path.is_dir();
        empty_masks.push((target, is_dir));
    }
    for path in writable {
        // A denial of a parent also covers a mounted child. Bind the child
        // itself read-only at its alias, not the parent's contents there.
        let (source, target) = if root.starts_with(&path) {
            (root.to_path_buf(), sandbox.to_path_buf())
        } else if let Some(target) = sandbox_target(&path, root, sandbox) {
            (path.clone(), target)
        } else {
            continue;
        };
        if empty_masks.len() + read_only_masks.len() >= MAX_DENY_MASKS {
            return Err(ExecutionError::Denied(format!(
                "deny-path masks exceed {MAX_DENY_MASKS} entries; narrow a deny pattern"
            )));
        }
        // A write-denied path stays readable and loses the write bit.
        read_only_masks.push((source, target));
    }
    let _ = deny;
    let _ = Access::Read;
    Ok(())
}

/// The sandbox path for a host path inside a mounted root.
fn sandbox_target(path: &Path, root: &Path, sandbox: &Path) -> Option<PathBuf> {
    let relative = path.strip_prefix(root).ok()?;
    if relative.as_os_str().is_empty() {
        return None;
    }
    Some(sandbox.join(relative))
}

#[async_trait]
impl ExecutionBackend for BubblewrapBackend {
    fn name(&self) -> &'static str {
        self.container
            .as_ref()
            .map_or("bubblewrap", |runtime| runtime.name())
    }
    async fn create(
        &self,
        profile: ExecutionProfile,
    ) -> Result<Arc<dyn ExecutionEnvironment>, ExecutionError> {
        let environment = Arc::new(self.prepare(profile)?);
        // Exercise the real runtime before any provider or project action starts.
        environment
            .execute(
                Operation::Shell {
                    command: "true".into(),
                    timeout_ms: 2000,
                },
                CancellationToken::new(),
            )
            .await?;
        Ok(environment)
    }
}

impl BubblewrapBackend {
    /// The read-only home mount, when the profile asks for one.
    fn read_only_home(
        &self,
        profile: &ExecutionProfile,
        masks: &mut Vec<(PathBuf, bool)>,
    ) -> Result<Option<PathBuf>, ExecutionError> {
        if !profile.read_only_home {
            return Ok(None);
        }
        if self.container.is_some() {
            return Err(ExecutionError::Denied(
                "read-only home is available only with the bubblewrap backend".into(),
            ));
        }
        // The profile home is the directory that `~/` patterns name, so the
        // mount and the deny lists always describe the same directory.
        let name =
            home_name(profile).ok_or_else(|| ExecutionError::Denied("HOME is not set".into()))?;
        validate_home_path(&name).map_err(ExecutionError::Denied)?;
        let home = name.canonicalize()?;
        validate_home_path(&home).map_err(ExecutionError::Denied)?;
        if !home.is_dir() {
            return Err(ExecutionError::Denied(
                "read-only home must be a non-root directory".into(),
            ));
        }
        masks.extend(home_masks(&home));
        Ok(Some(home))
    }

    /// Validate a profile and build the confinement view. No process starts here.
    fn prepare(
        &self,
        mut profile: ExecutionProfile,
    ) -> Result<BubblewrapEnvironment, ExecutionError> {
        crate::environment::validate_environment(&profile)?;
        profile.ssh_agent = crate::ssh_agent::validate(&profile)?;
        if self.container.is_some() && profile.ssh_agent.is_some() {
            return Err(ExecutionError::Denied(
                "SSH agent forwarding is unsupported by Docker/Podman: daemon-local socket mounts cannot be guaranteed".into(),
            ));
        }
        profile.workspace = profile.workspace.canonicalize()?;
        if !profile.workspace.is_dir() || profile.workspace == Path::new("/") {
            return Err(ExecutionError::Denied(
                "workspace must be a non-root directory".into(),
            ));
        }
        profile.read_only_roots = profile
            .read_only_roots
            .iter()
            .map(|p| p.canonicalize())
            .collect::<Result<_, _>>()?;
        let worker = self.worker.canonicalize()?;
        let mut masks = vec![];
        let mut count = 0;
        let deny_names = deny_name_patterns(&profile.deny_paths);
        scan_with_names(
            &profile.workspace,
            Path::new("/workspace"),
            &mut masks,
            &deny_names,
            &mut count,
            self.scan_limit,
        )?;
        for (index, root) in profile.read_only_roots.iter().enumerate() {
            if !root.is_dir() {
                return Err(ExecutionError::Denied(
                    "read-only root must be a directory".into(),
                ));
            }
            scan_with_names(
                root,
                &PathBuf::from(format!("/references/{index}")),
                &mut masks,
                &deny_names,
                &mut count,
                self.scan_limit,
            )?;
        }
        let download_dir = profile.download_dir.as_deref();
        let already_noexec = download_dir.is_some_and(folder_is_noexec);
        let noexec_supported = already_noexec || noexec_mount_supported();
        let noexec = download_noexec(download_dir, noexec_supported, already_noexec)?;
        // A networked sandbox binds `/etc/ssl` for the trust store. Server
        // private keys live under `/etc/ssl/private` on some hosts, so that
        // directory stays masked even though the certificates are readable.
        if profile.network && Path::new("/etc/ssl/private").is_dir() {
            masks.push((PathBuf::from("/etc/ssl/private"), true));
        }
        let home = self.read_only_home(&profile, &mut masks)?;
        let home_name = home.as_ref().and_then(|_| home_name(&profile));
        // A writable root below the host home is also bound at the sandbox home,
        // so `~/Projects` reaches it. Every mask below is duplicated for these
        // targets, so the second mount cannot expose a hidden file.
        let aliases = home_aliases(&profile, home.is_some());
        // A name rule such as `**/*.pem` masks each matching entry. The count is
        // bounded, so a huge tree fails with a named error, not a truncated mask.
        let denied_by_name = masks
            .iter()
            .filter(|(path, _)| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        deny_names
                            .matchers
                            .iter()
                            .any(|pattern| pattern.is_match(name))
                    })
            })
            .count();
        if denied_by_name > MAX_DENY_MASKS {
            return Err(ExecutionError::Denied(format!(
                "deny-path masks exceed {MAX_DENY_MASKS} entries; narrow a deny pattern"
            )));
        }
        // PERM-04: the hard denial lists become empty mounts, so no program
        // inside the sandbox can read a denied path, whatever the language.
        let mut read_only_masks = vec![];
        if let Some(deny) = profile.deny_matcher() {
            // The rules name the home. The mounted home is the canonical path,
            // so a rule that names it through a link must match that path.
            let home_for_rules = profile
                .deny_home
                .clone()
                .or_else(|| home.clone())
                .map(|path| path.canonicalize().unwrap_or(path))
                .unwrap_or_else(|| PathBuf::from("/"));
            deny_masks(
                &deny,
                &profile.deny_paths,
                &home_for_rules,
                &profile.workspace,
                Path::new("/workspace"),
                &mut masks,
                &mut read_only_masks,
            )?;
            for (index, root) in profile.read_only_roots.iter().enumerate() {
                deny_masks(
                    &deny,
                    &profile.deny_paths,
                    &home_for_rules,
                    root,
                    &PathBuf::from(format!("/references/{index}")),
                    &mut masks,
                    &mut read_only_masks,
                )?;
            }
            if let Some(home) = &home {
                deny_masks(
                    &deny,
                    &profile.deny_paths,
                    &home_for_rules,
                    home,
                    home,
                    &mut masks,
                    &mut read_only_masks,
                )?;
            }
            for root in &profile.writable_roots {
                deny_masks(
                    &deny,
                    &profile.deny_paths,
                    &home_for_rules,
                    root,
                    root,
                    &mut masks,
                    &mut read_only_masks,
                )?;
            }
            for (root, target) in &aliases {
                deny_masks(
                    &deny,
                    &profile.deny_paths,
                    &home_for_rules,
                    root,
                    target,
                    &mut masks,
                    &mut read_only_masks,
                )?;
            }
        }
        // A writable root keeps its project files writable but never its
        // hooks, its git configuration, or a Spore state directory.
        for (root, target) in profile
            .writable_roots
            .iter()
            .map(|root| (root, root))
            .chain(aliases.iter().map(|(root, target)| (root, target)))
        {
            for relative in [".git/hooks", ".git/config", ".spore"] {
                let Ok(metadata) = root.join(relative).symlink_metadata() else {
                    continue;
                };
                let is_dir = metadata.file_type().is_dir();
                masks.push((root.join(relative), is_dir));
                masks.push((target.join(relative), is_dir));
            }
        }
        let toolchains = if self.container.is_none() {
            crate::toolchains::Toolchains::discover(&profile.workspace, &profile.read_only_roots)?
        } else {
            crate::toolchains::Toolchains::default()
        };
        let mut toolchain_masks = Vec::new();
        for (source, target) in &toolchains.mounts {
            if source.is_dir() {
                scan(
                    source,
                    target,
                    &mut toolchain_masks,
                    &mut count,
                    self.scan_limit,
                )?;
            }
        }
        let output = OutputDirectory::create(profile.scratch.as_deref())?;
        if self.container.is_none() {
            toolchains.prepare(output.path())?;
        }
        let session_tmp = if self.container.is_none() {
            SessionTmp::prepare(&profile)?
        } else {
            None
        };
        crate::scratch_limit::validate(profile.scratch_limit_mb).map_err(ExecutionError::Denied)?;
        let profile_scratch_mb = profile.scratch_limit_mb;
        let backend = self
            .container
            .as_ref()
            .map_or("bubblewrap", |runtime| runtime.name());
        let quota = quota::QuotaReport::refuse(
            profile.quota,
            backend,
            if self.container.is_some() {
                quota::QuotaCapabilities {
                    aggregate_processes: true,
                    memory: true,
                    cpu: true,
                    tmp: true,
                }
            } else {
                quota::QuotaCapabilities {
                    aggregate_processes: true,
                    ..Default::default()
                }
            },
        )
        .map_err(ExecutionError::Denied)?;
        Ok(BubblewrapEnvironment {
            profile,
            worker,
            masks,
            output,
            documents: crate::process::private_directory("spore-documents-")?,
            session_tmp,
            scratch_limit_bytes: crate::scratch_limit::from_setting(profile_scratch_mb),
            lifetime: CancellationToken::new(),
            lsp: tokio::sync::Semaphore::new(1),
            container: self.container.clone(),
            ledger: std::sync::Arc::new(quota::QuotaLedger::default()),
            quota,
            system: system_paths()?,
            resolver: resolver_paths(),
            home,
            home_name,
            toolchains,
            toolchain_masks,
            read_only_masks,
            noexec,
        })
    }
}

/// The name that the host gives the home: the profile home, or `$HOME`.
fn home_name(profile: &ExecutionProfile) -> Option<PathBuf> {
    profile
        .deny_home
        .clone()
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
}

/// Directories that the sandbox builds for itself. A visible home below one of
/// them would hide that directory or be hidden by it.
const RESERVED_HOME_PARENTS: [&str; 13] = [
    "/tmp",
    "/output",
    "/workspace",
    "/references",
    "/usr",
    "/etc",
    "/proc",
    "/dev",
    "/run",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
];

/// Refuse a home that the sandbox cannot mount at its own path.
fn validate_home_path(home: &Path) -> Result<(), String> {
    if !home.is_absolute() {
        return Err(format!(
            "read-only home must be an absolute path; HOME is {}",
            home.display()
        ));
    }
    if home == Path::new("/") {
        return Err("read-only home must be a non-root directory".into());
    }
    if let Some(reserved) = RESERVED_HOME_PARENTS
        .iter()
        .find(|reserved| home.starts_with(reserved))
    {
        return Err(format!(
            "read-only home {} lies below {reserved}, which the sandbox builds itself; set HOME to another directory or turn off Make home visible",
            home.display()
        ));
    }
    Ok(())
}

/// A writable root below the host home, with the sandbox path that makes it
/// reachable through `~/`. With the read-only home the sandbox home is the host
/// home path itself, so such a root needs no second mount. Without it the home
/// is `/output/home`.
fn home_aliases(profile: &ExecutionProfile, read_only_home: bool) -> Vec<(PathBuf, PathBuf)> {
    let Some(home) = home_name(profile) else {
        return Vec::new();
    };
    let target_home = if read_only_home {
        home.clone()
    } else {
        PathBuf::from("/output/home")
    };
    profile
        .writable_roots
        .iter()
        .filter_map(|root| {
            let relative = root.strip_prefix(&home).ok()?;
            let target = target_home.join(relative);
            // The root is bound at its host path already.
            (target != *root).then(|| (root.clone(), target))
        })
        .collect()
}

/// Sensitive host-home entries that stay hidden even when the rest of HOME is
/// mounted read-only for repo inspection. Targets are sandbox paths.
///
/// Spore state stays readable so session journals can be inspected; only the
/// account store is masked, in both the current and the legacy layout.
fn home_masks(home: &Path) -> Vec<(PathBuf, bool)> {
    let mut masks = Vec::new();
    for relative in [
        ".spore/auth",
        ".spore/auth.json",
        ".local/share/spore/auth",
        ".local/share/spore/auth.json",
        ".ssh",
        ".aws",
        ".azure",
        ".config/gh",
        ".cargo/credentials",
        ".cargo/credentials.toml",
        ".npmrc",
        ".netrc",
        ".git-credentials",
        ".pypirc",
        ".kube/config",
    ] {
        let source = home.join(relative);
        let Ok(metadata) = source.symlink_metadata() else {
            continue;
        };
        let is_dir = metadata.file_type().is_dir();
        masks.push((home.join(relative), is_dir));
    }
    masks
}
impl BubblewrapEnvironment {
    /// The host directories that the scratch limit counts: the output tree of
    /// this environment, and the private `/tmp` of the session when it has one.
    fn scratch_roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.output.path().to_path_buf()];
        if let Some(tmp) = &self.session_tmp {
            roots.push(tmp.path.clone());
        }
        roots
    }

    fn sandbox_command(&self, empty: &Path) -> Result<Command, ExecutionError> {
        let mut command = sandbox_mounts(
            &self.profile,
            self.output.path(),
            &self.masks,
            &self.read_only_masks,
            empty,
            &self.system,
            &self.resolver,
            self.home.as_deref(),
            self.session_tmp.as_ref().map(|tmp| tmp.path.as_path()),
        )?;
        self.toolchains.apply(&mut command);
        // Apply masks after all installation mounts so a later parent mount
        // cannot expose a credential hidden by an earlier child mount.
        for (path, is_dir) in &self.toolchain_masks {
            command
                .arg("--ro-bind")
                .arg(if *is_dir {
                    empty
                } else {
                    Path::new("/dev/null")
                })
                .arg(path);
        }
        command.args([
            "--setenv",
            "HOME",
            // `~` must name the home the sandbox really mounted. With the
            // read-only home that is the real host path, so a tool config that
            // holds an absolute path still resolves. Without it the private
            // writable home under `/output` stays the only home.
            self.sandbox_home().to_str().unwrap_or("/output/home"),
            "--setenv",
            "TMPDIR",
            if self.session_tmp.is_some() {
                "/tmp"
            } else {
                "/output"
            },
        ]);
        // The download folder stays readable and loses the execute bit. The
        // remount must happen in a namespace that `bwrap` inherits, so the
        // wrapper runs first and then replaces itself with `bwrap`.
        if let Some(folder) = &self.noexec {
            let mut wrapped = Command::new("unshare");
            wrapped.env_clear().env("PATH", "/usr/bin:/bin").args([
                "-Urm",
                "--propagation",
                "private",
                "sh",
                "-c",
                "folder=$1; shift; mount --bind \"$folder\" \"$folder\" || exit 99; mount -o remount,bind,noexec \"$folder\" || exit 99; exec \"$@\"",
                "sh",
            ]);
            wrapped.arg(folder).arg("bwrap");
            for argument in command.as_std().get_args() {
                wrapped.arg(argument);
            }
            return Ok(wrapped);
        }
        Ok(command)
    }

    /// Sandbox path of the home the inner shell names with `~`.
    fn sandbox_home(&self) -> PathBuf {
        match &self.home {
            Some(home) => home.clone(),
            None => PathBuf::from("/output/home"),
        }
    }

    fn translate(&self, path: &str) -> Result<String, ExecutionError> {
        let path = Path::new(path);
        if !path.is_absolute() {
            return Ok(path.display().to_string());
        }
        if let Ok(relative) = path.strip_prefix(&self.profile.workspace) {
            return Ok(Path::new("/workspace").join(relative).display().to_string());
        }
        // The home keeps its real path. A path that names the home by its host
        // name maps to the canonical mount when the two differ.
        if let Some(home) = &self.home {
            if path.starts_with(home) {
                return Ok(path.display().to_string());
            }
            if let Some(name) = &self.home_name
                && let Ok(relative) = path.strip_prefix(name)
            {
                return Ok(home.join(relative).display().to_string());
            }
        }
        for (index, root) in self.profile.read_only_roots.iter().enumerate() {
            if let Ok(relative) = path.strip_prefix(root) {
                return Ok(PathBuf::from(format!("/references/{index}"))
                    .join(relative)
                    .display()
                    .to_string());
            }
        }
        if path.starts_with("/workspace")
            || path.starts_with("/references")
            || path.starts_with("/output")
            || self
                .home
                .as_ref()
                .is_some_and(|home| path.starts_with(home))
        {
            return Ok(path.display().to_string());
        }
        Err(ExecutionError::Denied(
            "absolute path is outside sandbox roots".into(),
        ))
    }
}
#[async_trait]
impl ExecutionEnvironment for BubblewrapEnvironment {
    async fn code_session(
        &self,
        runtime: crate::session::Runtime,
    ) -> Result<Box<dyn crate::session::CodeSession>, ExecutionError> {
        if self.lifetime.is_cancelled() {
            return Err(ExecutionError::Denied("environment is closed".into()));
        }
        if self.container.is_some() {
            return Err(ExecutionError::Denied(
                "persistent code workers need the bubblewrap runtime, and container backends refuse it".into(),
            ));
        }
        let permit = self.ledger.acquire(self.quota.aggregate_processes)?;
        let empty = crate::process::private_directory("spore-empty-")?;
        let mut command = self.sandbox_command(empty.path())?;
        command
            .args(["--chdir", "/workspace", "--", runtime.program()])
            .args(runtime.launch_arguments());
        Ok(crate::session::admitted(
            crate::session::spawn_command(runtime, command, vec![empty])?,
            permit,
        ))
    }
    fn isolation(&self) -> Isolation {
        Isolation {
            backend: self
                .container
                .as_ref()
                .map_or("bubblewrap", |runtime| runtime.name())
                .into(),
            filesystem: true,
            network: true,
        }
    }
    fn workspace(&self) -> Option<&std::path::Path> {
        Some(std::path::Path::new("/workspace"))
    }
    fn capture_directory(&self) -> Option<(&Path, &Path)> {
        Some((self.output.path(), Path::new("/output")))
    }
    fn quota(&self) -> quota::QuotaReport {
        self.quota.clone()
    }
    async fn execute(
        &self,
        mut operation: Operation,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        if self.lifetime.is_cancelled() {
            return Err(ExecutionError::Denied("environment is closed".into()));
        }
        let _permit = self.ledger.acquire(self.quota.aggregate_processes)?;
        // Classification occurs inside the sandbox. Reserve host parser capacity
        // before launching any read worker, including container-backed workers.
        let _document_permit = if matches!(operation, Operation::Read { .. }) {
            Some(tokio::select! {
                biased;
                _ = self.lifetime.cancelled() => return Err(ExecutionError::Cancelled),
                permit = spore_documents::worker::acquire(&cancel) => permit.map_err(|e| match e { spore_documents::Error::Cancelled => ExecutionError::Cancelled, other => ExecutionError::Failed(other.to_string()) })?,
            })
        } else {
            None
        };
        let _lsp = if matches!(
            operation,
            Operation::Lsp { .. }
                | Operation::Mcp { .. }
                | Operation::Debug { .. }
                | Operation::Browser { .. }
        ) {
            Some(
                self.lsp
                    .try_acquire()
                    .map_err(|_| ExecutionError::Denied("language server is busy".into()))?,
            )
        } else {
            None
        };
        match &mut operation {
            Operation::VerifiedEditFiles { files } => {
                for file in files {
                    match file {
                        Operation::VerifiedEdit { path, .. }
                        | Operation::VerifiedEditBatch { path, .. } => {
                            crate::verified_edit::validate_path(&self.profile, path)?;
                            *path = self.translate(path)?;
                        }
                        _ => {
                            return Err(ExecutionError::Denied(
                                "files accepts only verified edits".into(),
                            ));
                        }
                    }
                }
            }
            Operation::VerifiedEdit { path, .. } | Operation::VerifiedEditBatch { path, .. } => {
                crate::verified_edit::validate_path(&self.profile, path)?;
                *path = self.translate(path)?;
            }
            Operation::ReadBatch { requests } => {
                for request in requests {
                    request.path = self.translate(&request.path)?;
                }
            }
            Operation::Read { path, .. }
            | Operation::ReadRaw { path }
            | Operation::ReadRawSlice { path, .. }
            | Operation::Fingerprint { path }
            | Operation::Write { path, .. }
            | Operation::Edit { path, .. }
            | Operation::Search { path, .. }
            | Operation::AstSearch { path, .. }
            | Operation::Lsp { path, .. } => *path = self.translate(path)?,
            // The adapter program is resolved inside the sandbox by its own absolute path.
            Operation::Debug { .. } | Operation::Browser { .. } => {}
            Operation::Shell { .. }
            | Operation::Inspect { .. }
            | Operation::ManagedShell { .. }
            | Operation::Mcp { .. } => {}
        }
        let timeout = match &operation {
            Operation::Inspect { timeout_ms, .. } => timeout_ms.min(&10_000).saturating_add(2000),
            Operation::Shell { timeout_ms: 0, .. }
            | Operation::Read { .. }
            | Operation::ReadBatch { .. }
            | Operation::Write { .. }
            | Operation::VerifiedEdit { .. }
            | Operation::VerifiedEditBatch { .. }
            | Operation::VerifiedEditFiles { .. }
            | Operation::Search { .. } => 0,
            Operation::Shell { timeout_ms, .. } => timeout_ms
                .saturating_add(2000)
                .min(crate::MAX_SHELL_TIMEOUT_MS + 2000),
            Operation::ManagedShell { timeout_ms, .. } => {
                timeout_ms.saturating_add(4000).min(86_400_000)
            }
            Operation::Debug { timeout_ms, .. } | Operation::Browser { timeout_ms, .. } => {
                timeout_ms
                    .saturating_add(4000)
                    .min(crate::MAX_COMMAND_TIMEOUT_MS + 4000)
            }
            _ => 5000,
        };
        let mut environment = self.toolchains.environment.clone();
        environment.extend(self.profile.environment.clone());
        // The shell of the worker takes `TMPDIR` from its own environment, not
        // from `bwrap`. Name the private `/tmp` there so a build writes to disk.
        if self.session_tmp.is_some() {
            environment.insert("TMPDIR".into(), "/tmp".into());
        }
        // A sandboxed shell must see the home the sandbox really mounted, so a
        // `~/` path reaches it. Without the read-only home, the private home
        // under `/output` stays the only writable one.
        let worker_home = Some(self.sandbox_home());
        let mut worker_roots = self.profile.writable_roots.clone();
        // A root below the host home is also bound at the sandbox home, so the
        // worker allows a write that names `~/<relative>`.
        worker_roots.extend(
            home_aliases(&self.profile, self.home.is_some())
                .into_iter()
                .map(|(_, target)| target),
        );
        // The shell clears its environment, so put the managed socket in the
        // worker's explicit values too. Never let a shared value replace it.
        let mut shared_environment = self.profile.shared_environment.clone();
        shared_environment.remove("SSH_AUTH_SOCK");
        if self.profile.ssh_agent.is_some() {
            shared_environment.insert(
                "SSH_AUTH_SOCK".into(),
                crate::ssh_agent::SANDBOX_SOCKET.into(),
            );
        }
        // Only a read sees the cache, so no command of the agent can write it.
        // Container runtimes build their own mounts and keep no cache.
        let cache_reads = self.container.is_none() && matches!(operation, Operation::Read { .. });
        let worker_profile = ExecutionProfile {
            document_cache: if cache_reads {
                crate::DocumentCache::Directory(SANDBOX_DOCUMENTS.into())
            } else {
                crate::DocumentCache::Off
            },
            allow_unsandboxed: true,
            workspace: "/workspace".into(),
            read_only_roots: self
                .profile
                .read_only_roots
                .iter()
                .cloned()
                .chain(
                    (0..self.profile.read_only_roots.len())
                        .map(|i| PathBuf::from(format!("/references/{i}"))),
                )
                .chain([PathBuf::from("/output")])
                .chain(self.home.clone())
                .collect(),
            environment,
            shared_environment,
            inherit_environment: false,
            host_paths: false,
            home: worker_home,
            read_only_home: false,
            network: false,
            ssh_agent: None,
            quota: quota::QuotaRequest::default(),
            // Recovery captures must survive worker exit and be readable by
            // file tools. /tmp is private shell scratch, not a tool root.
            scratch: Some(PathBuf::from("/output")),
            // Host paths do not exist inside the sandbox, and the guard checked
            // the call before it started. The worker uses the sandbox mounts.
            deny_paths: crate::deny_paths::DenyPaths::empty(),
            deny_home: None,
            // Each writable root is bound at its host path, so the worker
            // allows a write there with the same rule the guard used.
            writable_roots: worker_roots,
            download_dir: self.profile.download_dir.clone(),
            limits: crate::limits::Limits::default(),
            // The host measures the scratch. The worker sees no host paths.
            scratch_limit_mb: 0,
        };
        let capture =
            crate::job_capture::JobCapture::prepare(&mut operation, self.output.path()).await?;
        let request = WorkerRequest {
            profile: worker_profile,
            operation,
        };
        let request_dir = crate::process::private_directory("spore-request-")?;
        let request_path = request_dir.path().join("request.json");
        let bytes =
            serde_json::to_vec(&request).map_err(|e| ExecutionError::Failed(e.to_string()))?;
        fs::File::create(&request_path)?.write_all(&bytes)?;
        let empty = crate::process::private_directory("spore-empty-")?;
        let mut command = self.sandbox_command(empty.path())?;
        command
            .arg("--ro-bind")
            .arg(&request_path)
            .arg("/run/spore-request.json")
            .arg("--ro-bind")
            .arg(&self.worker)
            .arg("/spore-worker");
        if cache_reads {
            command
                .arg("--bind")
                .arg(self.documents.path())
                .arg(SANDBOX_DOCUMENTS);
        }
        command.args([
            "--chdir",
            "/workspace",
            "--",
            "/spore-worker",
            "--execution-worker",
        ]);
        let execution = async {
            if let Some(runtime) = &self.container {
                runtime
                    .execute(
                        &self.profile,
                        &self.worker,
                        self.output.path(),
                        &request_path,
                        &self.masks,
                        empty.path(),
                        timeout,
                        self.quota.request,
                        cancel,
                        self.lifetime.clone(),
                    )
                    .await
            } else {
                // A shell command can fill the disk. When a limit is set, a watcher
                // measures the scratch of this session during the operation and ends
                // it with a named error when the total passes the limit.
                let guard =
                    ScratchGuard::start(self.scratch_limit_bytes, self.scratch_roots(), &cancel);
                // The outer process outlives the operation timeout by a margin, so
                // it takes the long ceiling. The worker inside the sandbox checks
                // the real range of the operation and refuses a value outside it.
                let supervised = crate::process::supervise_with_ceiling(
                    command,
                    timeout,
                    guard.token(),
                    self.lifetime.clone(),
                    1_048_576,
                    self.profile.limits.clone(),
                    true,
                )
                .await;
                guard.finish(supervised, &cancel)
            }
        };
        let output = match capture {
            Some(capture) => capture.run(execution).await?,
            None => execution.await?,
        };
        if output.exit_code != 0 {
            return Err(ExecutionError::Failed(format!(
                "sandbox worker failed: {}",
                output.stderr
            )));
        }
        let result: WorkerResponse = serde_json::from_str(&output.stdout).map_err(|_| {
            ExecutionError::Failed("sandbox worker returned invalid or oversized output".into())
        })?;
        result.output.ok_or_else(|| {
            ExecutionError::Failed(
                result
                    .error
                    .unwrap_or_else(|| "worker returned no result".into()),
            )
        })
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        self.lifetime.cancel();
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct WorkerRequest {
    profile: ExecutionProfile,
    operation: Operation,
}
#[derive(Serialize, Deserialize)]
struct WorkerResponse {
    output: Option<ExecutionOutput>,
    error: Option<String>,
}

/// Called before loading credentials or starting the ordinary server.
pub async fn worker_main() -> Result<(), ExecutionError> {
    use std::io::Read;
    let mut bytes = vec![];
    // The host owns this read-only request file. File writes and edits have
    // no fixed payload ceiling; do not reintroduce one in worker transport.
    fs::File::open("/run/spore-request.json")?.read_to_end(&mut bytes)?;
    let request: WorkerRequest = serde_json::from_slice(&bytes)
        .map_err(|_| ExecutionError::Denied("invalid worker request".into()))?;
    let environment = crate::direct::DirectBackend.create(request.profile).await?;
    let result = environment
        .execute(request.operation, CancellationToken::new())
        .await;
    let response = match result {
        Ok(mut output) => {
            for text in [&mut output.stdout, &mut output.stderr] {
                if text.len() > 65536 {
                    let mut end = 65536;
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    text.truncate(end);
                    output.truncated = true;
                }
            }
            WorkerResponse {
                output: Some(output),
                error: None,
            }
        }
        Err(error) => WorkerResponse {
            output: None,
            error: Some(error.to_string()),
        },
    };
    let rendered =
        serde_json::to_string(&response).map_err(|e| ExecutionError::Failed(e.to_string()))?;
    println!("{rendered}");
    Ok(())
}

/// Confinement mounts shared by the one-shot worker and a session runtime.
/// Resolve the system paths once. They do not change while a session runs.
fn system_paths() -> Result<Vec<(PathBuf, Option<PathBuf>)>, ExecutionError> {
    let mut paths = Vec::new();
    for name in ["bin", "sbin", "lib", "lib64"] {
        let host = PathBuf::from(format!("/{name}"));
        if host.exists() {
            let target = host.symlink_metadata()?.file_type().is_symlink();
            paths.push((
                host.clone(),
                target.then(|| fs::read_link(&host)).transpose()?,
            ));
        }
    }
    Ok(paths)
}

fn resolved_regular_file(path: &Path) -> Option<PathBuf> {
    let target = path.canonicalize().ok()?;
    target.metadata().ok()?.is_file().then_some(target)
}

fn resolved_real_directory(path: &Path) -> Option<PathBuf> {
    let target = path.canonicalize().ok()?;
    target.metadata().ok()?.is_dir().then_some(target)
}

/// Host resolver data for a networked sandbox. Trusted symlinks such as
/// `/etc/resolv.conf -> /run/systemd/resolve/stub-resolv.conf` are followed
/// before checking the type, but only regular files and real directories are
/// selected so a socket or device cannot be bound into the sandbox.
fn resolver_paths() -> Vec<(PathBuf, PathBuf)> {
    let mut paths = Vec::new();
    for candidate in ["/etc/resolv.conf", "/etc/hosts", "/etc/nsswitch.conf"] {
        let target = Path::new(candidate);
        if let Some(source) = resolved_regular_file(target) {
            paths.push((source, target.to_path_buf()));
        }
    }
    // A certificate bundle is useless without its store. `/etc/ssl/certs` holds
    // symlinks into `/etc/ca-certificates` on Debian and into
    // `/usr/share/ca-certificates` elsewhere, so bind both when they exist.
    for candidate in [
        "/etc/ssl",
        "/etc/ca-certificates",
        "/usr/share/ca-certificates",
    ] {
        let path = Path::new(candidate);
        if let Some(source) = resolved_real_directory(path) {
            paths.push((source, path.to_path_buf()));
        }
    }
    paths
}

/// Decide the `noexec` mount for the download folder. A host that cannot make
/// the mount fails closed with a named error, so the sandbox never claims a
/// protection that is absent. A folder that already sits on a `noexec` mount
/// needs no remount.
pub fn download_noexec(
    folder: Option<&Path>,
    supported: bool,
    already_noexec: bool,
) -> Result<Option<PathBuf>, ExecutionError> {
    let Some(folder) = folder else {
        return Ok(None);
    };
    if !folder.is_dir() {
        return Ok(None);
    }
    if already_noexec {
        return Ok(None);
    }
    if !supported {
        return Err(ExecutionError::Denied(format!(
            "the download folder {} needs a noexec mount and this host does not allow one; move the state directory to a noexec mount or allow user namespaces",
            folder.display()
        )));
    }
    Ok(Some(folder.to_path_buf()))
}

/// True when the folder already sits on a mount that refuses execution.
/// The statvfs flag is the same mount option that the remount would add.
#[cfg(target_os = "linux")]
fn folder_is_noexec(folder: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else {
        return false;
    };
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: path is a valid NUL-terminated C string and stats points to
    // writable memory for one statvfs result.
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: statvfs initialized stats on success.
    let stats = unsafe { stats.assume_init() };
    stats.f_flag & libc::ST_NOEXEC != 0
}

#[cfg(not(target_os = "linux"))]
fn folder_is_noexec(_folder: &Path) -> bool {
    false
}

/// True when this host can remount a bind with `noexec` inside a user and mount
/// namespace. Probed once per process on a private temporary directory.
fn noexec_mount_supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let Ok(directory) = crate::process::private_directory("spore-noexec-probe-") else {
            return false;
        };
        let path = directory.path().to_path_buf();
        let status = std::process::Command::new("unshare")
            .args([
                "-Urm",
                "--propagation",
                "private",
                "sh",
                "-c",
                "mount --bind \"$1\" \"$1\" && mount -o remount,bind,noexec \"$1\"",
                "sh",
            ])
            .arg(&path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        matches!(status, Ok(status) if status.success())
    })
}

#[allow(clippy::too_many_arguments)]
fn sandbox_mounts(
    profile: &ExecutionProfile,
    output: &Path,
    masks: &[(PathBuf, bool)],
    read_only_masks: &[(PathBuf, PathBuf)],
    empty: &Path,
    system: &[(PathBuf, Option<PathBuf>)],
    resolver: &[(PathBuf, PathBuf)],
    home: Option<&Path>,
    session_tmp: Option<&Path>,
) -> Result<Command, ExecutionError> {
    let mut command = Command::new("bwrap");
    command.env_clear().env("PATH", "/usr/bin:/bin").args([
        "--unshare-all",
        "--unshare-user",
        "--disable-userns",
        "--die-with-parent",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--clearenv",
        "--ro-bind",
        "/usr",
        "/usr",
    ]);
    if profile.network {
        // `--unshare-all` includes a private network namespace. Sharing the
        // host namespace must be requested immediately afterwards.
        command.arg("--share-net");
        // Resolver files are mounted under a root that otherwise has no /etc.
        command.args(["--dir", "/etc"]);
        for (source, target) in resolver {
            command.arg("--ro-bind").arg(source).arg(target);
        }
    }
    for (host, target) in system {
        match target {
            Some(target) => {
                command.arg("--symlink").arg(target).arg(host);
            }
            None => {
                command.arg("--ro-bind").arg(host).arg(host);
            }
        }
    }
    command.args(["--proc", "/proc", "--dev", "/dev"]);
    // The private `/tmp` of the session lives on disk, so a large build never
    // fills memory. Without one, `/tmp` stays an in-memory filesystem.
    match session_tmp {
        Some(directory) => command.arg("--bind").arg(directory).arg("/tmp"),
        None => command.args(["--tmpfs", "/tmp"]),
    };
    command
        .args(["--dir", "/home", "--dir", "/run", "--bind"])
        .arg(&profile.workspace)
        .arg("/workspace");
    // The read-only home sits at its real path. It must come before every bind
    // that can lie below it: a later bind of the home would hide them. The
    // workspace, each read-only root, and each writable root below the home
    // then stay as they are, and the masks that follow hide the credentials at
    // the same real path.
    if let Some(home) = home {
        command.arg("--ro-bind").arg(home).arg(home);
        // The host may name the home through a link, such as `/home/user` for
        // `/var/home/user`. A command that uses that name must reach the same
        // directory, so the sandbox gets the same link.
        if let Some(name) = home_name(profile)
            && name != home
            && name.is_absolute()
            && name.components().all(|part| {
                matches!(
                    part,
                    std::path::Component::RootDir | std::path::Component::Normal(_)
                )
            })
            && name.canonicalize().is_ok_and(|real| real == home)
        {
            command.arg("--symlink").arg(home).arg(&name);
        }
    }
    // A read-only root is reachable by its host path as well as `/references`,
    // so a shell command that names the project reads it without translation.
    // These binds come first, so a workspace or writable root below one of them
    // keeps the wider permission it already has.
    for root in &profile.read_only_roots {
        command.arg("--ro-bind").arg(root).arg(root);
    }
    // Shell commands name the workspace by its host path. Bind it there too.
    if profile.workspace.is_absolute()
        && !["/workspace", "/output", "/references"]
            .iter()
            .any(|reserved| profile.workspace.starts_with(reserved))
    {
        command
            .arg("--bind")
            .arg(&profile.workspace)
            .arg(&profile.workspace);
    }
    command.arg("--bind").arg(output).arg("/output");
    for (index, root) in profile.read_only_roots.iter().enumerate() {
        command
            .arg("--ro-bind")
            .arg(root)
            .arg(format!("/references/{index}"));
    }
    // The download folder is writable and loses the execute bit inside the
    // sandbox. The noexec remount runs before bwrap starts.
    if let Some(folder) = &profile.download_dir
        && folder.is_dir()
    {
        let target = sandbox_target(folder, &profile.workspace, Path::new("/workspace"))
            .unwrap_or_else(|| folder.clone());
        command.arg("--bind").arg(folder).arg(&target);
    }
    // Extra writable roots keep their host path so a command that names the
    // project still works, and so a nested root stays reachable.
    for root in &profile.writable_roots {
        command.arg("--bind").arg(root).arg(root);
    }
    for (root, target) in home_aliases(profile, home.is_some()) {
        command.arg("--bind").arg(root).arg(target);
    }
    for (path, is_dir) in masks {
        command
            .arg("--ro-bind")
            .arg(if *is_dir {
                empty
            } else {
                Path::new("/dev/null")
            })
            .arg(path);
    }
    // A write-denied path keeps its bytes and loses the write bit.
    for (host, target) in read_only_masks {
        command.arg("--ro-bind").arg(host).arg(target);
    }
    // Validate again for every launch, then mount only the socket after all
    // parent mounts/masks. Its source directory is never exposed.
    if let Some(source) = crate::ssh_agent::validate(profile)? {
        command
            .arg("--ro-bind")
            .arg(source)
            .arg(crate::ssh_agent::SANDBOX_SOCKET)
            .args([
                "--setenv",
                "SSH_AUTH_SOCK",
                crate::ssh_agent::SANDBOX_SOCKET,
            ]);
        // Host verification uses only validated public host keys, not SSH
        // configuration or identities. Never disable strict host-key checks.
        if let Some(known_hosts) = crate::ssh_agent::known_hosts(profile)? {
            use std::io::{Seek, Write};
            use std::os::fd::AsRawFd;
            let mut snapshot = tempfile::tempfile()?;
            snapshot.write_all(&known_hosts)?;
            snapshot.rewind()?;
            let fd = snapshot.as_raw_fd();
            command
                .args(["--dir", "/etc/ssh", "--ro-bind-data"])
                .arg(fd.to_string())
                .arg("/etc/ssh/ssh_known_hosts");
            // Retain the anonymous snapshot until spawn, and pass only this
            // descriptor through exec. Replacing the source cannot expose secrets.
            unsafe {
                command.pre_exec(move || {
                    let flags = libc::fcntl(snapshot.as_raw_fd(), libc::F_GETFD);
                    if flags < 0
                        || libc::fcntl(
                            snapshot.as_raw_fd(),
                            libc::F_SETFD,
                            flags & !libc::FD_CLOEXEC,
                        ) < 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
    }
    Ok(command)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn parent_write_denial_covers_workspace_alias_without_remapping_contents() {
        let parent = tempfile::tempdir().unwrap();
        let workspace = parent.path().join("project");
        fs::create_dir(&workspace).unwrap();
        let mut paths = crate::deny_paths::DenyPaths::empty();
        paths.deny_write.push(parent.path().display().to_string());
        let profile = ExecutionProfile {
            workspace: workspace.clone(),
            deny_paths: paths.clone(),
            deny_home: Some(parent.path().to_path_buf()),
            ..Default::default()
        };
        let matcher = profile.deny_matcher().unwrap();
        let mut masks = Vec::new();
        let mut read_only = Vec::new();
        deny_masks(
            &matcher,
            &paths,
            parent.path(),
            &workspace,
            Path::new("/workspace"),
            &mut masks,
            &mut read_only,
        )
        .unwrap();
        assert_eq!(read_only, vec![(workspace, PathBuf::from("/workspace"))]);
        assert!(masks.is_empty());
    }

    #[test]
    fn directory_scan_cache_masks_a_new_secret_file_in_a_nested_folder() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("nested")).unwrap();
        fs::write(root.path().join("nested/ordinary"), "safe").unwrap();
        let names = ScanNames::default();
        let mut masks = Vec::new();
        let mut count = 0;
        scan_with_names(
            root.path(),
            Path::new("/workspace"),
            &mut masks,
            &names,
            &mut count,
            1000,
        )
        .unwrap();
        assert!(masks.is_empty());
        fs::write(root.path().join("nested/.env"), "secret").unwrap();
        let mut masks = Vec::new();
        let mut count = 0;
        scan_with_names(
            root.path(),
            Path::new("/workspace"),
            &mut masks,
            &names,
            &mut count,
            1000,
        )
        .unwrap();
        assert_eq!(
            masks,
            vec![(PathBuf::from("/workspace/nested/.env"), false)]
        );
    }

    #[test]
    fn directory_scan_cache_reuses_a_large_unchanged_directory() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("root");
        fs::create_dir(&root).unwrap();
        let sources = (0..4)
            .map(|index| {
                let path = fixture.path().join(format!("source-{index}"));
                fs::write(&path, "x").unwrap();
                path
            })
            .collect::<Vec<_>>();
        for index in 0..200_000 {
            fs::hard_link(
                &sources[index % sources.len()],
                root.join(format!("entry-{index}")),
            )
            .unwrap();
        }
        let names = ScanNames::default();
        let mut masks = Vec::new();
        let mut count = 0;
        let started = std::time::Instant::now();
        scan_with_names(
            &root,
            Path::new("/workspace"),
            &mut masks,
            &names,
            &mut count,
            1_000_000,
        )
        .unwrap();
        let first = started.elapsed();
        assert_eq!(count, 200_000);
        assert!(masks.is_empty());
        let mut masks = Vec::new();
        let mut count = 0;
        let started = std::time::Instant::now();
        scan_with_names(
            &root,
            Path::new("/workspace"),
            &mut masks,
            &names,
            &mut count,
            1_000_000,
        )
        .unwrap();
        let second = started.elapsed();
        assert_eq!(count, 200_000);
        assert!(masks.is_empty());
        eprintln!(
            "F-011 second environment scan: first={first:?} second={second:?} ratio={:.4}",
            second.as_secs_f64() / first.as_secs_f64().max(f64::EPSILON)
        );
        assert!(
            second * 10 < first,
            "second scan took {second:?}; first scan took {first:?}"
        );
    }

    #[test]
    fn installation_scans_mask_package_manager_credentials() {
        let root = tempfile::tempdir().unwrap();
        for name in [
            "npmrc",
            "pip.conf",
            "pip.ini",
            ".pypirc",
            ".git-credentials",
        ] {
            fs::write(root.path().join(name), "fake credential").unwrap();
        }
        fs::write(root.path().join("package.json"), "{}").unwrap();
        let mut masks = Vec::new();
        let mut count = 0;
        scan(root.path(), Path::new("/tools"), &mut masks, &mut count, 10).unwrap();
        assert_eq!(count, 6);
        assert_eq!(masks.len(), 5);
        assert!(!masks.iter().any(|(path, _)| path.ends_with("package.json")));
    }

    fn arguments(command: &Command) -> Vec<String> {
        command
            .as_std()
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn ssh_agent_mounts_only_the_socket_and_preserves_ssh_masks() {
        use std::os::unix::net::UnixListener;
        let workspace = tempfile::tempdir().unwrap();
        let agent = tempfile::tempdir().unwrap();
        let socket = agent.path().join("agent.sock");
        let _listener = UnixListener::bind(&socket).unwrap();
        let empty = tempfile::tempdir().unwrap();
        let mut profile = ExecutionProfile {
            workspace: workspace.path().into(),
            deny_home: Some(agent.path().into()),
            ..Default::default()
        };
        let masks = vec![(PathBuf::from("/workspace/.ssh"), true)];
        let build = |profile: &ExecutionProfile| {
            arguments(
                &sandbox_mounts(
                    profile,
                    empty.path(),
                    &masks,
                    &[],
                    empty.path(),
                    &[],
                    &[],
                    None,
                    None,
                )
                .unwrap(),
            )
        };
        let disabled = build(&profile);
        assert!(
            !disabled
                .iter()
                .any(|arg| arg.contains("SSH_AUTH_SOCK") || arg.contains("spore-ssh-agent"))
        );
        profile.ssh_agent = Some(socket.clone());
        let enabled = build(&profile);
        assert!(binds_read_only(
            &enabled,
            &socket.canonicalize().unwrap(),
            Path::new(crate::ssh_agent::SANDBOX_SOCKET)
        ));
        assert!(enabled.windows(3).any(|args| args
            == [
                "--setenv",
                "SSH_AUTH_SOCK",
                crate::ssh_agent::SANDBOX_SOCKET
            ]));
        assert!(
            !enabled
                .iter()
                .any(|arg| arg == &agent.path().to_string_lossy())
        );
        for args in [&disabled, &enabled] {
            assert!(binds_read_only(
                args,
                empty.path(),
                Path::new("/workspace/.ssh")
            ));
        }
        // No directory or extra environment mounts accompany opt-in.
        assert_eq!(enabled.len(), disabled.len() + 6);
    }

    /// Build the argument list without starting Bubblewrap.
    fn mounts(network: bool, resolver: &[(PathBuf, PathBuf)]) -> Vec<String> {
        let workspace = tempfile::tempdir().unwrap();
        let output = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let profile = ExecutionProfile {
            workspace: workspace.path().into(),
            network,
            ..Default::default()
        };
        arguments(
            &sandbox_mounts(
                &profile,
                output.path(),
                &[],
                &[],
                empty.path(),
                &[],
                resolver,
                None,
                None,
            )
            .unwrap(),
        )
    }

    fn binds_read_only(arguments: &[String], source: &Path, target: &Path) -> bool {
        let source = source.to_string_lossy();
        let target = target.to_string_lossy();
        arguments
            .windows(3)
            .any(|window| window[0] == "--ro-bind" && window[1] == source && window[2] == target)
    }

    /// The mount arguments for a profile, with an optional session `/tmp`.
    fn tmp_arguments(session_tmp: Option<&Path>) -> Vec<String> {
        let workspace = tempfile::tempdir().unwrap();
        let output = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let profile = ExecutionProfile {
            workspace: workspace.path().into(),
            ..Default::default()
        };
        arguments(
            &sandbox_mounts(
                &profile,
                output.path(),
                &[],
                &[],
                empty.path(),
                &[],
                &[],
                None,
                session_tmp,
            )
            .unwrap(),
        )
    }

    #[test]
    fn a_session_directory_is_bound_at_tmp_and_replaces_the_memory_mount() {
        let arguments = tmp_arguments(Some(Path::new("/var/session/sandbox_Abc12345")));
        assert!(
            arguments.windows(3).any(|window| {
                window[0] == "--bind"
                    && window[1] == "/var/session/sandbox_Abc12345"
                    && window[2] == "/tmp"
            }),
            "{arguments:?}"
        );
        assert!(
            !arguments.iter().any(|argument| argument == "--tmpfs"),
            "no memory filesystem is mounted"
        );
    }

    #[test]
    fn with_no_session_directory_tmp_stays_a_memory_filesystem() {
        let arguments = tmp_arguments(None);
        assert!(
            arguments
                .windows(2)
                .any(|window| window[0] == "--tmpfs" && window[1] == "/tmp"),
            "{arguments:?}"
        );
        assert!(
            !arguments
                .windows(3)
                .any(|window| window[0] == "--bind" && window[2] == "/tmp")
        );
    }

    #[test]
    fn a_scratch_root_with_no_plain_session_id_keeps_the_memory_tmp() {
        // A random name such as `.tmpAbC` from a temporary directory is not a
        // session id, so the environment keeps the old in-memory `/tmp`.
        for name in [".tmpAb12", "has space", "a.b", "x\u{7f}y"] {
            let scratch = Path::new("/state/shell").join(name);
            let profile = ExecutionProfile {
                scratch: Some(scratch),
                ..Default::default()
            };
            assert!(SessionTmp::prepare(&profile).unwrap().is_none(), "{name:?}");
        }
        let none = ExecutionProfile::default();
        assert!(SessionTmp::prepare(&none).unwrap().is_none());
    }

    #[test]
    fn the_container_backends_never_get_a_session_directory() {
        // Docker and Podman keep their own temporary filesystem. The caller
        // skips the preparation when a container runtime is set, so the helper
        // itself is never reached for them. This test pins that rule.
        let source = include_str!("bubblewrap.rs");
        assert!(
            source.contains("let session_tmp = if self.container.is_none() {"),
            "the session directory is prepared only for the plain backend"
        );
    }

    #[test]
    fn the_certificate_store_is_selected_with_the_bundle() {
        let paths = resolver_paths();
        // `/etc/ssl` alone leaves every hashed link under `certs/` dangling, so
        // HTTPS fails inside a networked sandbox.
        for candidate in ["/etc/ca-certificates", "/usr/share/ca-certificates"] {
            let path = Path::new(candidate);
            if !path.is_dir() {
                continue;
            }
            assert!(
                paths.iter().any(|(_, target)| target == path),
                "{candidate} is mounted read-only"
            );
        }
        assert!(
            paths
                .iter()
                .any(|(_, target)| target == Path::new("/etc/ssl")),
            "/etc/ssl stays mounted"
        );
    }

    #[test]
    fn network_sharing_follows_unshare_and_binds_resolvers_read_only() {
        let resolver = [
            (
                PathBuf::from("/run/systemd/resolve/stub-resolv.conf"),
                PathBuf::from("/etc/resolv.conf"),
            ),
            (PathBuf::from("/etc/ssl"), PathBuf::from("/etc/ssl")),
        ];
        let arguments = mounts(true, &resolver);
        let unshare = arguments
            .iter()
            .position(|argument| argument == "--unshare-all")
            .unwrap();
        let share = arguments
            .iter()
            .position(|argument| argument == "--share-net")
            .unwrap();
        assert!(share > unshare, "--share-net follows --unshare-all");
        for (source, target) in &resolver {
            assert!(
                binds_read_only(&arguments, source, target),
                "{source:?} is mounted read-only at {target:?}"
            );
        }
    }

    #[test]
    fn disabled_network_omits_sharing_and_resolvers() {
        let resolver = [
            (
                PathBuf::from("/run/systemd/resolve/stub-resolv.conf"),
                PathBuf::from("/etc/resolv.conf"),
            ),
            (PathBuf::from("/etc/ssl"), PathBuf::from("/etc/ssl")),
        ];
        let arguments = mounts(false, &resolver);
        assert!(!arguments.iter().any(|argument| argument == "--share-net"));
        for (source, target) in &resolver {
            assert!(
                !binds_read_only(&arguments, source, target),
                "{source:?} is not mounted at {target:?} without network"
            );
        }
    }

    #[test]
    fn enabled_network_keeps_workspace_writable_at_sandbox_path() {
        let workspace = tempfile::tempdir().unwrap();
        let output = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let profile = ExecutionProfile {
            workspace: workspace.path().into(),
            network: true,
            ..Default::default()
        };
        let arguments = arguments(
            &sandbox_mounts(
                &profile,
                output.path(),
                &[],
                &[],
                empty.path(),
                &[],
                &[],
                None,
                None,
            )
            .unwrap(),
        );
        let host = workspace.path().to_string_lossy().into_owned();
        assert!(
            arguments.windows(3).any(|window| {
                window[0] == "--bind" && window[1] == host && window[2] == "/workspace"
            }),
            "workspace stays a writable bind at /workspace"
        );
        assert!(
            !arguments.windows(3).any(|window| {
                window[0] == "--ro-bind" && window[1] == host && window[2] == "/workspace"
            }),
            "network sharing does not make the workspace read-only"
        );
    }

    #[test]
    fn resolver_selection_follows_trusted_symlinks_and_rejects_wrong_file_types() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("resolv.conf");
        fs::write(&file, "nameserver 127.0.0.53\n").unwrap();
        let directory = root.path().join("ssl");
        fs::create_dir(&directory).unwrap();
        let file_link = root.path().join("hosts");
        std::os::unix::fs::symlink(&file, &file_link).unwrap();
        let directory_link = root.path().join("ssl-link");
        std::os::unix::fs::symlink(&directory, &directory_link).unwrap();
        let broken_link = root.path().join("broken");
        std::os::unix::fs::symlink(root.path().join("missing"), &broken_link).unwrap();
        let socket = root.path().join("resolver.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();

        let canonical_file = file.canonicalize().unwrap();
        assert_eq!(resolved_regular_file(&file), Some(canonical_file.clone()));
        assert_eq!(
            resolved_regular_file(&file_link),
            Some(canonical_file.clone()),
            "a symlink to a regular file resolves to its target"
        );
        assert_eq!(
            resolved_real_directory(&directory_link),
            Some(directory.canonicalize().unwrap()),
            "a symlink to a real directory is accepted for /etc/ssl"
        );
        assert_eq!(resolved_regular_file(&root.path().join("missing")), None);
        assert_eq!(resolved_real_directory(&root.path().join("missing")), None);
        assert_eq!(resolved_regular_file(&broken_link), None);
        assert_eq!(resolved_real_directory(&broken_link), None);
        assert_eq!(resolved_regular_file(&directory), None);
        assert_eq!(resolved_real_directory(&file), None);
        assert_eq!(resolved_regular_file(&socket), None);
        assert_eq!(resolved_real_directory(&socket), None);
        assert_eq!(
            resolved_real_directory(&resolved_regular_file(&file_link).unwrap()),
            None,
            "a resolved regular file is not a directory"
        );
    }

    #[test]
    fn symlinked_resolv_conf_is_bound_at_etc_resolv_conf() {
        let root = tempfile::tempdir().unwrap();
        let stub = root.path().join("stub-resolv.conf");
        fs::write(&stub, "nameserver 127.0.0.53\n").unwrap();
        let link = root.path().join("resolv.conf");
        std::os::unix::fs::symlink(&stub, &link).unwrap();

        let source = resolved_regular_file(&link).expect("symlinked resolver is a regular file");
        let expected = stub.canonicalize().unwrap();
        assert_eq!(source, expected, "the source is the symlink target");
        let target = PathBuf::from("/etc/resolv.conf");
        let arguments = mounts(true, &[(source.clone(), target.clone())]);
        assert!(
            binds_read_only(&arguments, &expected, &target),
            "the symlink target is bound at /etc/resolv.conf"
        );
        let expected = expected.to_string_lossy().into_owned();
        assert!(
            !arguments.windows(3).any(|window| {
                window[0] == "--ro-bind" && window[1] == expected && window[2] == expected
            }),
            "the mount target stays /etc/resolv.conf, not the symlink target"
        );
    }

    #[test]
    fn read_only_home_mounts_home_and_masks_hidden_paths() {
        let workspace = tempfile::tempdir().unwrap();
        let output = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".ssh")).unwrap();
        std::fs::create_dir_all(home.path().join(".spore/auth")).unwrap();
        std::fs::create_dir_all(home.path().join(".spore/sessions")).unwrap();
        std::fs::write(home.path().join(".npmrc"), "token\n").unwrap();
        let masks = home_masks(home.path());
        assert!(
            masks
                .iter()
                .any(|(path, is_dir)| path.ends_with(".ssh") && *is_dir)
        );
        assert!(
            masks
                .iter()
                .any(|(path, is_dir)| path.ends_with(".spore/auth") && *is_dir),
            "the account store is masked"
        );
        assert!(
            !masks
                .iter()
                .any(|(path, _)| path.as_path() == home.path().join(".spore")),
            "Spore state itself stays readable"
        );
        assert!(
            !masks
                .iter()
                .any(|(path, _)| path.ends_with(".spore/sessions")),
            "session journals stay readable"
        );
        assert!(
            masks
                .iter()
                .any(|(path, is_dir)| path.ends_with(".npmrc") && !*is_dir)
        );
        let profile = ExecutionProfile {
            workspace: workspace.path().into(),
            read_only_home: true,
            ..Default::default()
        };
        let arguments = arguments(
            &sandbox_mounts(
                &profile,
                output.path(),
                &masks,
                &[],
                empty.path(),
                &[],
                &[],
                Some(home.path()),
                None,
            )
            .unwrap(),
        );
        assert!(
            binds_read_only(&arguments, home.path(), home.path()),
            "home is mounted read-only at its own path: {arguments:?}"
        );
        let host = workspace.path().to_string_lossy().into_owned();
        assert!(arguments.windows(3).any(|window| {
            window[0] == "--bind" && window[1] == host && window[2] == "/workspace"
        }));
        for (target, is_dir) in &masks {
            let source = if *is_dir {
                empty.path().to_string_lossy().into_owned()
            } else {
                "/dev/null".into()
            };
            let target = target.to_string_lossy().into_owned();
            assert!(
                arguments.windows(3).any(|window| {
                    window[0] == "--ro-bind" && window[1] == source && window[2] == target
                }),
                "mask {target} is applied"
            );
        }
    }
    /// The position of the first `--ro-bind` or `--bind` that has this target.
    fn bind_position(arguments: &[String], target: &Path) -> Option<usize> {
        let target = target.to_string_lossy();
        arguments.windows(3).position(|window| {
            (window[0] == "--ro-bind" || window[0] == "--bind") && window[2] == target
        })
    }

    #[test]
    fn sbx02_the_home_mounts_before_the_binds_that_lie_below_it() {
        // The home may not lie below `/tmp`, so the test uses the ignored build
        // tree of the project.
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
        std::fs::create_dir_all(&base).unwrap();
        let root = tempfile::Builder::new().tempdir_in(base).unwrap();
        let home = root.path().join("user");
        let workspace = home.join("Projects/app");
        let writable = home.join("Projects");
        std::fs::create_dir_all(&workspace).unwrap();
        let output = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let profile = ExecutionProfile {
            workspace: workspace.clone(),
            writable_roots: vec![writable.clone()],
            read_only_home: true,
            deny_home: Some(home.clone()),
            ..Default::default()
        };
        let home = home.canonicalize().unwrap();
        let arguments = arguments(
            &sandbox_mounts(
                &profile,
                output.path(),
                &[],
                &[],
                empty.path(),
                &[],
                &[],
                Some(&home),
                None,
            )
            .unwrap(),
        );
        assert!(binds_read_only(&arguments, &home, &home), "{arguments:?}");
        let home_at = bind_position(&arguments, &home).unwrap();
        // A later bind of the home would hide these, so the home comes first.
        for below in [workspace.as_path(), writable.as_path()] {
            let at = bind_position(&arguments, below).unwrap();
            assert!(home_at < at, "{} binds before the home", below.display());
        }
        assert!(
            !arguments.iter().any(|text| text.contains("/home/agent")),
            "no `/home/agent` is left: {arguments:?}"
        );
    }

    #[test]
    fn sbx02_without_the_visible_home_no_home_path_is_mounted() {
        let workspace = tempfile::tempdir().unwrap();
        let output = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let profile = ExecutionProfile {
            workspace: workspace.path().into(),
            ..Default::default()
        };
        let arguments = arguments(
            &sandbox_mounts(
                &profile,
                output.path(),
                &[],
                &[],
                empty.path(),
                &[],
                &[],
                None,
                None,
            )
            .unwrap(),
        );
        assert!(!arguments.iter().any(|text| text.contains("/home/agent")));
    }

    #[test]
    fn sbx02_a_home_the_sandbox_cannot_mount_is_refused() {
        for (home, needle) in [
            ("relative/home", "absolute"),
            ("", "absolute"),
            ("/", "non-root"),
            ("/tmp", "below /tmp"),
            ("/tmp/user", "below /tmp"),
            ("/output/home", "below /output"),
            ("/workspace", "below /workspace"),
            ("/references/0", "below /references"),
            ("/usr/local/home", "below /usr"),
            ("/etc/home", "below /etc"),
            ("/proc/1", "below /proc"),
            ("/dev/shm/user", "below /dev"),
            ("/run/user/1000", "below /run"),
        ] {
            let error = validate_home_path(Path::new(home)).expect_err(home);
            assert!(error.contains(needle), "{home}: {error}");
        }
        for fine in [
            "/home/user",
            "/var/home/user",
            "/root",
            "/Users/me",
            "/tmpfs/user",
        ] {
            assert!(validate_home_path(Path::new(fine)).is_ok(), "{fine}");
        }
    }
}
