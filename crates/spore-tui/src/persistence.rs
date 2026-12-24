//! Persistent composer history and per-workspace drafts.
//!
//! State lives in a private `composer.json` below the first usable state directory:
//! `SPORE_STATE_DIR`, `XDG_DATA_HOME/spore`, `$HOME/.local/share/spore`, then a
//! temporary directory. Reads and writes are bounded and never follow a target
//! symlink. A write uses a private temporary file in the same directory followed
//! by an atomic rename, so concurrent instances keep the last complete snapshot.
use crate::commands::{Interaction, Mode};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// File name inside the resolved state directory.
pub const FILE_NAME: &str = "composer.json";
/// Current on-disk schema version.
pub const VERSION: u64 = 2;
/// Largest file accepted or written. Bigger files are ignored, never parsed.
pub const MAX_FILE_BYTES: usize = 256 * 1024;
/// Newest history entries retained.
pub const MAX_HISTORY: usize = 100;
/// Largest single history entry, in UTF-8 bytes.
pub const MAX_HISTORY_ENTRY_BYTES: usize = 16 * 1024;
/// Largest combined history payload, in UTF-8 bytes.
pub const MAX_HISTORY_BYTES: usize = 128 * 1024;
/// Largest single workspace draft, in UTF-8 bytes.
pub const MAX_DRAFT_BYTES: usize = 32 * 1024;
/// Drafts retained across workspaces.
pub const MAX_DRAFTS: usize = 32;
/// Sessions whose prompt history is retained.
pub const MAX_HISTORY_SESSIONS: usize = 16;
/// Combined draft payload, in UTF-8 bytes.
pub const MAX_DRAFTS_BYTES: usize = 64 * 1024;
/// Workspace keys longer than this are replaced by a stable hash.
pub const MAX_WORKSPACE_KEY_BYTES: usize = 512;

const MAX_STORED_KEY_BYTES: usize = 1024;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// State directory search inputs. Keeping them explicit makes resolution
/// deterministic in tests and avoids reading the process environment twice.
#[derive(Clone, Debug, Default)]
pub struct StateSearch {
    pub explicit: Option<PathBuf>,
    pub xdg_data_home: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub temp: Option<PathBuf>,
}

impl StateSearch {
    pub fn from_environment() -> Self {
        fn value(name: &str) -> Option<PathBuf> {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        }
        Self {
            explicit: value("SPORE_STATE_DIR"),
            xdg_data_home: value("XDG_DATA_HOME"),
            home: value("HOME"),
            temp: Some(std::env::temp_dir()),
        }
    }

    /// Resolve in the documented order. The temporary fallback is best effort;
    /// callers degrade closed when the chosen directory cannot be prepared.
    pub fn resolve(&self) -> Option<PathBuf> {
        if let Some(explicit) = self
            .explicit
            .as_ref()
            .filter(|path| !path.as_os_str().is_empty())
        {
            return Some(explicit.clone());
        }
        if let Some(xdg) = self
            .xdg_data_home
            .as_ref()
            .filter(|path| !path.as_os_str().is_empty())
        {
            return Some(xdg.join("spore"));
        }
        if let Some(home) = self
            .home
            .as_ref()
            .filter(|path| !path.as_os_str().is_empty())
        {
            return Some(home.join(".local").join("share").join("spore"));
        }
        self.temp
            .as_ref()
            .filter(|path| !path.as_os_str().is_empty())
            .map(|temp| temp.join("spore"))
    }
}

/// Strip control characters except newline and tab, then cap the result at a
/// UTF-8 boundary. This is shared by history loading, drafts, and the editor.
pub fn bounded_text(text: &str, max_bytes: usize) -> String {
    let clean = crate::sanitize(text);
    if clean.len() <= max_bytes {
        return clean;
    }
    let mut end = max_bytes;
    while end > 0 && !clean.is_char_boundary(end) {
        end -= 1;
    }
    clean[..end].to_owned()
}

/// Append one input-history entry with the same rules as `Editor::remember`:
/// empty text is ignored, consecutive duplicates collapse, and only the newest
/// entries are retained within the per-entry and total byte bounds.
pub fn remember_history(history: &mut Vec<String>, text: &str) {
    let text = bounded_text(text, MAX_HISTORY_ENTRY_BYTES);
    if text.is_empty() || history.last() == Some(&text) {
        return;
    }
    history.push(text);
    while history.len() > MAX_HISTORY {
        history.remove(0);
    }
    let mut total: usize = history.iter().map(String::len).sum();
    while total > MAX_HISTORY_BYTES && !history.is_empty() {
        total -= history.remove(0).len();
    }
}

/// Normalize externally loaded entries without trusting their count or size.
pub fn normalize_history<I>(entries: I) -> Vec<String>
where
    I: IntoIterator<Item = String>,
{
    let mut history = Vec::new();
    for entry in entries {
        remember_history(&mut history, &entry);
    }
    history
}

/// A stable key for one workspace. Canonical paths are preferred because
/// symlinked spellings refer to the same workspace. Unavailable paths use their
/// raw spelling. Very long keys collapse to a deterministic 64-bit hash.
pub fn workspace_key(workspace: &Path) -> String {
    let path = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let raw = path.to_string_lossy();
    if raw.is_empty() {
        return ".".into();
    }
    if raw.len() <= MAX_WORKSPACE_KEY_BYTES {
        return raw.into_owned();
    }
    format!("#{:016x}", fnv1a(raw.as_bytes()))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Composer persistence is limited to the ordinary chat editor. Login input is
/// masked, and the model identifier form is a separate hidden editor.
pub fn persistable_composer(interaction: &Interaction) -> bool {
    matches!(interaction.mode, Mode::Chat)
        && interaction.settings.is_none()
        && !interaction.masked()
        && !matches!(interaction.mode, Mode::ModelInput { .. })
}

#[derive(Default)]
struct DiskData {
    histories: BTreeMap<String, Vec<String>>,
    drafts: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct Disk<'a> {
    version: u64,
    history: &'a BTreeMap<String, Vec<String>>,
    drafts: &'a BTreeMap<String, String>,
}

/// Composer state attached to one state directory and one current workspace.
///
/// Prompt history belongs to one session, so `Up` shows the prompts of the open
/// chat and never of another session. Drafts stay per workspace.
///
/// Loading is best effort: a corrupt, oversized, symlinked, or non-private file
/// produces an empty in-memory state. A write failure closes persistence for the
/// rest of the process instead of retrying or following another path.
#[derive(Clone, Default)]
pub struct Persistence {
    path: Option<PathBuf>,
    histories: BTreeMap<String, Vec<String>>,
    session: Option<String>,
    drafts: BTreeMap<String, String>,
    current: Option<String>,
}

impl Persistence {
    /// Load from the environment-resolved state directory.
    pub fn load() -> Self {
        match StateSearch::from_environment().resolve() {
            Some(directory) => Self::load_at(directory),
            None => Self::default(),
        }
    }

    /// Prepare `directory` and load `composer.json` below it. Missing files are
    /// normal; unusable directories and unsafe targets disable persistence.
    pub fn load_at(directory: impl Into<PathBuf>) -> Self {
        Self::load_file(directory.into().join(FILE_NAME))
    }

    fn load_file(path: PathBuf) -> Self {
        let Some(parent) = path.parent() else {
            return Self::default();
        };
        if ensure_directory(parent).is_err() {
            return Self::default();
        }
        match read_disk(&path) {
            Ok(mut data) => {
                prune_sessions(&mut data.histories, None);
                Self {
                    path: Some(path),
                    histories: data.histories,
                    session: None,
                    drafts: prune_drafts(data.drafts, None),
                    current: None,
                }
            }
            Err(_) => Self::default(),
        }
    }

    /// The file used for saves, or `None` when persistence is closed.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn is_enabled(&self) -> bool {
        self.path.is_some()
    }

    /// The prompts of the selected session. With no selected session the
    /// composer browses no history, so a prompt from another chat never appears.
    pub fn history(&self) -> &[String] {
        self.session
            .as_ref()
            .and_then(|session| self.histories.get(session))
            .map_or(&[], Vec::as_slice)
    }

    /// The selected session identity, if any.
    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// Select the session whose history the composer browses. Returns `true`
    /// only when the selection changed, so the caller reloads the editor once.
    pub fn set_session(&mut self, session: &str) -> bool {
        if !crate::valid_session_id(session) || self.session.as_deref() == Some(session) {
            return false;
        }
        self.session = Some(session.to_owned());
        self.histories.entry(session.to_owned()).or_default();
        true
    }

    /// Select the workspace whose draft is loaded and saved. Returns a non-empty
    /// draft to restore into an empty composer.
    pub fn set_workspace(&mut self, workspace: &Path) -> Option<String> {
        let key = workspace_key(workspace);
        self.current = Some(key.clone());
        self.drafts
            .get(&key)
            .cloned()
            .filter(|draft| !draft.is_empty())
    }

    /// The current workspace draft, if any.
    pub fn draft(&self) -> Option<&str> {
        let key = self.current.as_deref()?;
        self.drafts.get(key).map(String::as_str)
    }

    /// Remember a submitted prompt in memory. The next write, normally
    /// [`clear_draft`](Self::clear_draft) after the same submission, persists it.
    /// A prompt submitted before the session is known is dropped.
    pub fn remember(&mut self, text: &str) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let entry = self.histories.entry(session).or_default();
        remember_history(entry, text);
    }

    /// Store the current workspace draft and atomically rewrite the file.
    /// Empty text removes the draft. A failure closes persistence.
    pub fn save_draft(&mut self, text: &str) -> io::Result<()> {
        self.set_draft(text);
        self.write()
    }

    /// Update only memory; the background owner writes the resulting snapshot.
    pub(crate) fn set_draft(&mut self, text: &str) {
        let Some(key) = self.current.clone() else {
            return;
        };
        let text = bounded_text(text, MAX_DRAFT_BYTES);
        if text.is_empty() {
            self.drafts.remove(&key);
        } else {
            self.drafts.insert(key, text);
        }
        self.drafts = prune_drafts(std::mem::take(&mut self.drafts), self.current.as_deref());
    }

    /// Clear the saved draft for the current workspace and persist immediately.
    pub fn clear_draft(&mut self) -> io::Result<()> {
        self.save_draft("")
    }

    /// Force a bounded atomic write of the in-memory snapshot.
    pub fn save(&mut self) -> io::Result<()> {
        self.write()
    }

    fn write(&mut self) -> io::Result<()> {
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        let bytes = match self.encoded() {
            Ok(bytes) => bytes,
            Err(error) => {
                self.path = None;
                return Err(error);
            }
        };
        match write_private_atomic(&path, &bytes) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.path = None;
                Err(error)
            }
        }
    }

    /// Serialize below [`MAX_FILE_BYTES`], dropping the oldest history of the
    /// selected session, then a whole other session, and then non-current drafts
    /// if escaping would otherwise cross the bound.
    fn encoded(&mut self) -> io::Result<Vec<u8>> {
        self.prune_history();
        loop {
            let bytes = {
                let disk = Disk {
                    version: VERSION,
                    history: &self.histories,
                    drafts: &self.drafts,
                };
                serde_json::to_vec(&disk)
                    .map_err(|_| invalid("composer state serialization failed"))?
            };
            if bytes.len() <= MAX_FILE_BYTES {
                return Ok(bytes);
            }
            if let Some(entries) = self
                .session
                .as_ref()
                .and_then(|session| self.histories.get_mut(session))
                .filter(|entries| !entries.is_empty())
            {
                entries.remove(0);
                continue;
            }
            let removable = self
                .histories
                .keys()
                .find(|key| Some(key.as_str()) != self.session.as_deref())
                .cloned();
            if let Some(key) = removable {
                self.histories.remove(&key);
                continue;
            }
            let removable = self
                .drafts
                .keys()
                .find(|key| Some(key.as_str()) != self.current.as_deref())
                .cloned();
            if let Some(key) = removable {
                self.drafts.remove(&key);
                continue;
            }
            if let Some(value) = self
                .current
                .as_ref()
                .and_then(|key| self.drafts.get_mut(key))
                .filter(|value| !value.is_empty())
            {
                let keep = value.len() / 2;
                let mut end = keep;
                while end > 0 && !value.is_char_boundary(end) {
                    end -= 1;
                }
                value.truncate(end);
                continue;
            }
            if !self.drafts.is_empty() {
                self.drafts.clear();
                continue;
            }
            return Err(invalid("composer state exceeds size limit"));
        }
    }

    /// Keep the stored session count bounded. The selected session is never the
    /// one dropped, so the open chat always keeps its own list.
    fn prune_history(&mut self) {
        prune_sessions(&mut self.histories, self.session.as_deref());
    }
}

fn prune_sessions(histories: &mut BTreeMap<String, Vec<String>>, keep: Option<&str>) {
    histories.retain(|_, entries| !entries.is_empty());
    while histories.len() > MAX_HISTORY_SESSIONS {
        let removable = histories
            .keys()
            .find(|key| Some(key.as_str()) != keep)
            .cloned();
        let Some(key) = removable else {
            break;
        };
        histories.remove(&key);
    }
}

fn prune_drafts(
    mut drafts: BTreeMap<String, String>,
    keep: Option<&str>,
) -> BTreeMap<String, String> {
    drafts.retain(|_, value| !value.is_empty());
    while drafts.len() > MAX_DRAFTS {
        let removable = drafts
            .keys()
            .find(|key| Some(key.as_str()) != keep)
            .cloned();
        let Some(key) = removable else {
            break;
        };
        drafts.remove(&key);
    }
    let mut total: usize = drafts.values().map(String::len).sum();
    while total > MAX_DRAFTS_BYTES && drafts.len() > 1 {
        let removable = drafts
            .keys()
            .find(|key| Some(key.as_str()) != keep)
            .cloned();
        let Some(key) = removable else {
            break;
        };
        total -= drafts.remove(&key).map_or(0, |value| value.len());
    }
    if total > MAX_DRAFTS_BYTES {
        for (key, value) in &mut drafts {
            if keep.is_none_or(|keep| keep == key) {
                let mut end = MAX_DRAFTS_BYTES;
                while end > 0 && !value.is_char_boundary(end) {
                    end -= 1;
                }
                value.truncate(end);
            }
        }
    }
    drafts
}

fn read_disk(path: &Path) -> io::Result<DiskData> {
    Ok(read_private_bytes(path, MAX_FILE_BYTES)?
        .map_or_else(DiskData::default, |bytes| parse_disk(&bytes)))
}

/// Read at most `max` bytes from a private regular file.
///
/// A missing file yields `None`. Symlinks, special files, oversized files, and
/// (on Unix) files accessible by other users are rejected instead of parsed.
/// Unix opens also use `O_NOFOLLOW`, so a target swapped for a symlink after
/// the metadata check is still refused.
pub(crate) fn read_private_bytes(path: &Path, max: usize) -> io::Result<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(invalid("private state must be a regular file"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nofollow_flag());
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid("private state must be a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(invalid("private state file must be owner-only"));
        }
    }
    if metadata.len() > max as u64 {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Ok(None);
    }
    Ok(Some(bytes))
}

/// Read the per-session history object. An entry with an unknown session id or a
/// non-array value is skipped, and each list is bounded like a fresh one.
fn parse_history(root: &serde_json::Map<String, Value>) -> BTreeMap<String, Vec<String>> {
    let mut histories = BTreeMap::new();
    let Some(entries) = root.get("history").and_then(Value::as_object) else {
        return histories;
    };
    for (session, value) in entries {
        if !crate::valid_session_id(session) {
            continue;
        }
        let Some(entries) = value.as_array() else {
            continue;
        };
        let history = normalize_history(
            entries
                .iter()
                .filter_map(|entry| entry.as_str())
                .map(str::to_owned),
        );
        if !history.is_empty() {
            histories.insert(session.clone(), history);
        }
    }
    histories
}

fn valid_draft_key(key: &str) -> bool {
    if key.is_empty() || key.len() > MAX_STORED_KEY_BYTES {
        return false;
    }
    !key.chars().any(char::is_control)
}

fn parse_drafts(root: &serde_json::Map<String, Value>) -> BTreeMap<String, String> {
    let mut drafts = BTreeMap::new();
    let Some(entries) = root.get("drafts").and_then(Value::as_object) else {
        return drafts;
    };
    for (key, value) in entries {
        if !valid_draft_key(key) {
            continue;
        }
        let Some(text) = value.as_str() else {
            continue;
        };
        let text = bounded_text(text, MAX_DRAFT_BYTES);
        if !text.is_empty() {
            drafts.insert(key.clone(), text);
        }
    }
    drafts
}

fn parse_disk(bytes: &[u8]) -> DiskData {
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(bytes) else {
        return DiskData::default();
    };
    match root.get("version").and_then(Value::as_u64) {
        Some(VERSION) => DiskData {
            histories: parse_history(&root),
            drafts: prune_drafts(parse_drafts(&root), None),
        },
        // Version 1 held one flat history list that cannot be attributed to a
        // session. Keep the drafts and drop that list.
        Some(1) => DiskData {
            histories: BTreeMap::new(),
            drafts: prune_drafts(parse_drafts(&root), None),
        },
        _ => DiskData::default(),
    }
}

/// Atomically replace `path` with `bytes` through a private temporary file in
/// the same directory. The parent is created owner-only, the temporary file is
/// mode `0600`, and a symlink or non-file target is refused.
pub(crate) fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("private state needs a parent directory"))?;
    ensure_directory(parent)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(invalid("private state target is not a regular file"));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("state");
    let (temporary_path, mut temporary) = create_temporary(parent, name)?;
    let result = (|| -> io::Result<()> {
        temporary.write_all(bytes)?;
        temporary.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temporary.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    })();
    drop(temporary);
    let result = result.and_then(|()| fs::rename(&temporary_path, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary_path);
        return result;
    }
    // Directory sync makes the rename durable where the filesystem supports it.
    let _ = File::open(parent).and_then(|directory| directory.sync_all());
    Ok(())
}

fn create_temporary(parent: &Path, name: &str) -> io::Result<(PathBuf, File)> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    for _ in 0..32 {
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(".{name}.{}.{sequence}.tmp", std::process::id()));
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(invalid("private state temporary file is unavailable"))
}

fn ensure_directory(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Err(invalid("composer state directory is empty"));
    }
    if !path.exists() {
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
    }
    if !path.is_dir() {
        return Err(invalid("composer state path is not a directory"));
    }
    Ok(())
}

#[cfg(all(unix, target_os = "linux"))]
fn nofollow_flag() -> i32 {
    0o400000
}

#[cfg(all(
    unix,
    any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )
))]
fn nofollow_flag() -> i32 {
    0x100
}

#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))
))]
fn nofollow_flag() -> i32 {
    0
}
