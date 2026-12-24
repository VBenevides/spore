//! Isolated workspace copies for bounded subagents. A child change reaches the parent only through
//! an explicit apply that detects concurrent parent edits.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

pub const MAX_FILES: usize = 2_000;
pub const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_APPLY_FILES: usize = 64;
pub const RESULT_VERSION: u32 = 1;

/// Names that are never copied into a child workspace.
pub const SECRET_NAMES: [&str; 12] = [
    ".env",
    ".netrc",
    ".npmrc",
    ".pgpass",
    ".aws",
    ".ssh",
    ".gnupg",
    ".git",
    "id_rsa",
    "id_ed25519",
    "credentials",
    "auth.json",
];

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Copy a file, or clone it when the file system supports a reflink.
fn clone_or_copy(source: &Path, target: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        // FICLONE shares the data extents, so a large workspace copy costs almost no I/O.
        const FICLONE: libc::c_ulong = 0x4004_9409;
        let input = fs::File::open(source)?;
        let output = fs::File::create(target)?;
        let cloned = unsafe {
            libc::ioctl(
                output.as_raw_fd(),
                FICLONE as libc::Ioctl,
                input.as_raw_fd() as libc::c_ulong,
            )
        };
        if cloned == 0 {
            return Ok(());
        }
        drop(output);
    }
    fs::copy(source, target).map(|_| ())
}

fn digest(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn secret_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SECRET_NAMES.contains(&lower.as_str())
        || lower.starts_with(".env.")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_ed25519")
        || lower == "goal.json"
        || lower == "models.json"
        || lower == "settings.json"
}

/// Build output and host audit history are not child source inputs.
fn generated_directory(name: &str) -> bool {
    matches!(name, "target" | "node_modules" | ".agent-work")
}

fn relative(root: &Path, path: &Path) -> io::Result<String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| invalid("path is outside the workspace"))?;
    let mut text = String::new();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Err(invalid("path contains an unsupported component"));
        };
        if !text.is_empty() {
            text.push('/');
        }
        text.push_str(&part.to_string_lossy());
    }
    if text.is_empty() {
        return Err(invalid("path is the workspace root"));
    }
    Ok(text)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Change {
    /// Workspace-relative path with forward slashes.
    pub path: String,
    pub kind: ChangeKind,
    pub digest: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Result {
    version: u32,
    id: String,
    created_at: u64,
    base: BTreeMap<String, String>,
    applied: Vec<Change>,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// One isolated copy of the parent workspace plus the digests that it started from.
pub struct Subagent {
    id: String,
    root: PathBuf,
    base: BTreeMap<String, String>,
    applied: bool,
}

fn private_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
    }
    #[cfg(not(unix))]
    fs::create_dir_all(path)?;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(invalid("subagent directory must be a real directory"));
    }
    Ok(())
}

/// Copy one parent file into the child root. Returns its relative path and digest.
fn copy_into(parent: &Path, path: &Path, root: &Path) -> io::Result<(String, String)> {
    let relative = relative(parent, path)?;
    let target = root.join(&relative);
    if let Some(directory) = target.parent() {
        private_directory(directory)?;
    }
    clone_or_copy(path, &target)?;
    Ok((relative, digest(path)?))
}

fn copy_workspace_entry(
    parent: &Path,
    root: &Path,
    base: &mut BTreeMap<String, String>,
    total: &mut u64,
    path: &Path,
) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    if !metadata.is_file() {
        return Ok(());
    }
    *total = total.saturating_add(metadata.len());
    if *total > MAX_TOTAL_BYTES || base.len() >= MAX_FILES {
        let _ = fs::remove_dir_all(root);
        return Err(invalid(
            "workspace exceeds the subagent copy limits; reduce the workspace",
        ));
    }
    let (relative, digest) = copy_into(parent, path, root)?;
    base.insert(relative, digest);
    Ok(())
}

/// Copy the regular files of `parent` into `root` and record their digests.
/// A workspace over the copy limits removes `root` and fails.
fn copy_workspace(
    parent: &Path,
    root: &Path,
    base: &mut BTreeMap<String, String>,
) -> io::Result<()> {
    let mut total = 0u64;
    let mut walker = ignore::WalkBuilder::new(parent);
    walker
        .hidden(false)
        .parents(false)
        .git_global(false)
        .require_git(false)
        .follow_links(false)
        .filter_entry(|entry| {
            entry.depth() == 0
                || (!secret_name(&entry.file_name().to_string_lossy())
                    && !(entry.file_type().is_some_and(|kind| kind.is_dir())
                        && generated_directory(&entry.file_name().to_string_lossy())))
        });
    for entry in walker.build() {
        let entry = entry.map_err(io::Error::other)?;
        if entry.depth() == 0 {
            continue;
        }
        copy_workspace_entry(parent, root, base, &mut total, entry.path())?;
    }
    Ok(())
}

/// Remove the neighbour files of a copy that did not finish.
fn discard_staged(staged: &[(PathBuf, PathBuf)]) {
    for (temporary, _) in staged {
        let _ = fs::remove_file(temporary);
    }
}

impl Subagent {
    /// Copy regular files from the parent into a private directory and record their digests.
    /// Secret-like names, symbolic links, and special files are skipped and counted.
    pub fn prepare(state_dir: &Path, parent: &Path) -> io::Result<Self> {
        if !parent.is_dir() {
            return Err(invalid("parent workspace is not a directory"));
        }
        let id = format!("agent-{:016x}", rand::random::<u64>());
        let root = state_dir.join("agents").join(&id);
        private_directory(&state_dir.join("agents"))?;
        private_directory(&root)?;
        let mut base = BTreeMap::new();
        copy_workspace(parent, &root, &mut base)?;
        Ok(Self {
            id,
            root,
            base,
            applied: false,
        })
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    /// The child workspace. A child process must be started with this directory as its workspace.
    pub fn workspace(&self) -> &Path {
        &self.root
    }
    pub fn base(&self) -> &BTreeMap<String, String> {
        &self.base
    }
    /// Digests of every regular file in the child copy. A symbolic link is refused.
    fn current_digests(&self) -> io::Result<BTreeMap<String, String>> {
        let mut current = BTreeMap::new();
        if !self.root.is_dir() {
            return Err(invalid("subagent workspace was removed"));
        }
        let mut stack = vec![self.root.clone()];
        while let Some(directory) = stack.pop() {
            for entry in fs::read_dir(&directory)? {
                let path = entry?.path();
                let metadata = fs::symlink_metadata(&path)?;
                if metadata.file_type().is_symlink() {
                    return Err(invalid("subagent workspace contains a symbolic link"));
                }
                if metadata.is_dir() {
                    if !generated_directory(&path.file_name().unwrap_or_default().to_string_lossy())
                    {
                        stack.push(path);
                    }
                } else if metadata.is_file() {
                    current.insert(relative(&self.root, &path)?, digest(&path)?);
                }
            }
        }
        Ok(current)
    }

    /// Changes in the child copy compared with the recorded base.
    pub fn changed(&self) -> io::Result<Vec<Change>> {
        let current = self.current_digests()?;
        let mut changes = Vec::new();
        for (path, hash) in &current {
            let kind = match self.base.get(path) {
                Some(base) if base == hash => continue,
                Some(_) => ChangeKind::Modified,
                None => ChangeKind::Added,
            };
            changes.push(Change {
                path: path.clone(),
                kind,
                digest: Some(hash.clone()),
            });
        }
        for path in self.base.keys().filter(|path| !current.contains_key(*path)) {
            changes.push(Change {
                path: path.clone(),
                kind: ChangeKind::Deleted,
                digest: None,
            });
        }
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(changes)
    }
    /// Refuse a change whose parent target moved since the copy.
    fn check_target(&self, parent: &Path, change: &Change) -> io::Result<()> {
        let target = parent.join(&change.path);
        match (fs::symlink_metadata(&target), self.base.get(&change.path)) {
            (Ok(metadata), _) if metadata.file_type().is_symlink() => {
                Err(invalid("parent target is a symbolic link"))
            }
            (Ok(_), Some(base)) if digest(&target)? != *base => Err(invalid(
                "parent file changed after the subagent started; review is required",
            )),
            (Ok(_), Some(_)) => Ok(()),
            (Ok(_), None) => Err(invalid(
                "parent gained a file that the subagent did not start from",
            )),
            (Err(error), Some(_)) if error.kind() == io::ErrorKind::NotFound => Err(invalid(
                "parent file was removed after the subagent started; review is required",
            )),
            (Err(error), _) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Remove one deleted file from the parent.
    fn remove_change(&self, parent: &Path, change: &Change) -> io::Result<()> {
        let target = parent.join(&change.path);
        if target.exists() {
            fs::remove_file(&target)?;
        }
        Ok(())
    }

    /// Copy one change to a neighbour file. Nothing in the parent changes until
    /// the caller renames the file into place.
    fn stage_change(
        &self,
        parent: &Path,
        change: &Change,
    ) -> io::Result<Option<(PathBuf, PathBuf)>> {
        if let ChangeKind::Deleted = change.kind {
            return Ok(None);
        }
        let target = parent.join(&change.path);
        let Some(directory) = target.parent() else {
            return Err(invalid("parent target has no directory"));
        };
        private_directory(directory)?;
        let mut input = fs::File::open(self.root.join(&change.path))?;
        // A new file follows the umask, as before.
        let temporary = target.with_extension(format!("spore-apply-{}", std::process::id()));
        let mut output = fs::File::create(&temporary)?;
        if let Err(error) = io::copy(&mut input, &mut output).and_then(|_| output.sync_all()) {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        Ok(Some((temporary, target)))
    }

    /// Apply every change or none. A parent edit after the copy refuses the whole apply.
    /// Every copy is staged before the first rename, so a copy failure leaves the
    /// parent unchanged. A rename that still fails can leave earlier renames applied.
    pub fn apply(&mut self, parent: &Path) -> io::Result<Vec<Change>> {
        if self.applied {
            return Err(invalid("subagent changes were already applied"));
        }
        let changes = self.changed()?;
        if changes.is_empty() {
            return Err(invalid("subagent produced no changes"));
        }
        if changes.len() > MAX_APPLY_FILES {
            return Err(invalid(
                "subagent produced more changes than one apply accepts",
            ));
        }
        // Check every target before writing anything.
        for change in &changes {
            self.check_target(parent, change)?;
        }
        // Stage every copy before the first rename. A staged neighbour is removed
        // on failure, so a copy failure leaves the parent unchanged.
        let mut staged = Vec::new();
        for change in &changes {
            match self.stage_change(parent, change) {
                Ok(Some(pair)) => staged.push(pair),
                Ok(None) => {}
                Err(error) => {
                    discard_staged(&staged);
                    return Err(error);
                }
            }
        }
        for (temporary, target) in &staged {
            if let Err(error) = fs::rename(temporary, target) {
                discard_staged(&staged);
                return Err(error);
            }
        }
        // Delete after the writes, so a failed copy keeps every old file.
        for change in &changes {
            if let ChangeKind::Deleted = change.kind {
                self.remove_change(parent, change)?;
            }
        }
        if let Some(directory) = parent.parent() {
            fs::File::open(directory)?.sync_all()?;
        }
        self.applied = true;
        self.record(&changes)?;
        Ok(changes)
    }
    /// Write a durable provenance record next to the copy.
    fn record(&self, applied: &[Change]) -> io::Result<()> {
        let result = Result {
            version: RESULT_VERSION,
            id: self.id.clone(),
            created_at: now(),
            base: self.base.clone(),
            applied: applied.to_vec(),
        };
        let mut temporary = tempfile::NamedTempFile::new_in(&self.root)?;
        temporary.write_all(
            &serde_json::to_vec(&result)
                .map_err(|_| invalid("subagent provenance serialization failed"))?,
        )?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(self.root.join("result.json"))
            .map_err(|error| error.error)?;
        Ok(())
    }
    /// Remove the child copy. A dropped subagent keeps its copy for inspection.
    pub fn discard(self) -> io::Result<()> {
        fs::remove_dir_all(&self.root)
    }
}

/// Completed and abandoned child copies and their evidence expire after this age.
pub const RETENTION: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 60 * 60);
const MAX_SWEEP_ENTRIES: usize = 20_000;

/// Outcome of one retention sweep. Errors never stop later entries.
#[derive(Debug, Default)]
pub struct SweepReport {
    pub removed: Vec<String>,
    pub errors: Vec<String>,
}

fn agent_name(name: &str) -> bool {
    name.strip_prefix("agent-").is_some_and(|hex| {
        hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn real_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// Newest modification time below a copy. Symbolic links are not followed. A copy that
/// exceeds the walk bound or cannot be read counts as new, so it is kept.
fn newest_activity(root: &Path, now: std::time::SystemTime) -> std::time::SystemTime {
    let mut newest = std::time::SystemTime::UNIX_EPOCH;
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(directory) = stack.pop() {
        let Ok(metadata) = fs::symlink_metadata(&directory) else {
            return now;
        };
        newest = newest.max(metadata.modified().unwrap_or(now));
        let Ok(entries) = fs::read_dir(&directory) else {
            return now;
        };
        for entry in entries {
            seen += 1;
            let Ok(entry) = entry else { return now };
            if seen > MAX_SWEEP_ENTRIES {
                return now;
            }
            let Ok(metadata) = entry.metadata() else {
                return now;
            };
            newest = newest.max(metadata.modified().unwrap_or(now));
            if metadata.is_dir() && !metadata.file_type().is_symlink() {
                stack.push(entry.path());
            }
        }
    }
    newest
}

fn expired(newest: std::time::SystemTime, now: std::time::SystemTime) -> bool {
    now.duration_since(newest).is_ok_and(|age| age >= RETENTION)
}

/// Remove copies and evidence that are at least `RETENTION` old. Ids in `protected` belong to
/// live or unapplied work and are never removed. Only well-formed names that are real
/// directories or regular files are touched, and a symbolic link is never followed.
pub fn sweep(
    state_dir: &Path,
    protected: &std::collections::HashSet<String>,
    now: std::time::SystemTime,
) -> SweepReport {
    let mut report = SweepReport::default();
    let agents = state_dir.join("agents");
    if real_directory(&agents) {
        match fs::read_dir(&agents) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let path = entry.path();
                    if !agent_name(&name) || protected.contains(&name) || !real_directory(&path) {
                        continue;
                    }
                    if !expired(newest_activity(&path, now), now) {
                        continue;
                    }
                    match fs::remove_dir_all(&path) {
                        Ok(()) => report.removed.push(name),
                        Err(error) => report.errors.push(format!("{name}: {error}")),
                    }
                }
            }
            Err(error) => report.errors.push(format!("agents: {error}")),
        }
    }
    let evidence = state_dir.join("delegation");
    if real_directory(&evidence)
        && let Ok(sessions) = fs::read_dir(&evidence)
    {
        for session in sessions.flatten() {
            let directory = session.path();
            if !real_directory(&directory) {
                continue;
            }
            let Ok(files) = fs::read_dir(&directory) else {
                continue;
            };
            for file in files.flatten() {
                let name = file.file_name().to_string_lossy().into_owned();
                let stem = name
                    .strip_suffix(".jsonl")
                    .or_else(|| name.strip_suffix(".json"))
                    .unwrap_or("");
                if !agent_name(stem) || protected.contains(stem) {
                    continue;
                }
                let Ok(metadata) = fs::symlink_metadata(file.path()) else {
                    continue;
                };
                if !metadata.is_file() || !expired(metadata.modified().unwrap_or(now), now) {
                    continue;
                }
                match fs::remove_file(file.path()) {
                    Ok(()) => report.removed.push(name),
                    Err(error) => report.errors.push(format!("{name}: {error}")),
                }
            }
        }
    }
    report
}
