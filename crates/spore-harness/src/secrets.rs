//! Host-only literal secret discovery and deterministic egress filtering.
//! Values are never logged, persisted, exported, or used as tool authority.
use async_trait::async_trait;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
};
use regex::bytes::{Regex, RegexBuilder};
use serde_json::Value;
use spore_models::{ModelError, ModelEvent, ModelInfo, Provider, Reply, Request};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering::SeqCst},
    },
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub const REPLACEMENT: &str = "[SECRET REDACTED]";
const MAX_ENTRIES: usize = 200_000;
const MAX_DEPTH: usize = 32;
const MAX_FILES: usize = 256;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_VALUE_BYTES: usize = 32 * 1024;
const MAX_VALUES: usize = 4096;
const MAX_PATTERN_BYTES: usize = 8 * 1024 * 1024;
/// Shorter values give hex and partial Base64 forms that match ordinary text.
const MIN_ENCODED_BYTES: usize = 8;

fn refused() -> io::Error {
    io::Error::other("secret discovery failed or exceeded its safety limits")
}

/// Name the path that stopped discovery. Values never appear in the message.
fn refused_at(path: &Path, reason: &str) -> io::Error {
    io::Error::other(format!("{} ({reason}: {})", refused(), path.display()))
}

/// Container engines unpack images here. The files come from the images, not
/// from the project, and one store can exceed the entry limit by itself.
fn image_layers(name: &std::ffi::OsStr, path: &Path) -> bool {
    name.to_str().is_some_and(|name| {
        name.starts_with("io.containerd.") || (name == "overlay2" && path.join("l").is_dir())
    })
}

/// An entry may be left out when it disappeared, or when permissions already
/// keep its text from this user: another owner, or no permission bits at all.
fn may_skip(error: &io::Error, owner_and_mode: Option<(u32, u32)>, user: u32) -> bool {
    match error.kind() {
        io::ErrorKind::NotFound => true,
        io::ErrorKind::PermissionDenied => {
            owner_and_mode.is_some_and(|(owner, mode)| owner != user || mode & 0o777 == 0)
        }
        _ => false,
    }
}

/// Substring matching is intentional: normalization removes punctuation and case.
/// This also matches names such as MONKEY. Values, not names, are replaced.
pub fn sensitive_name(name: &str) -> bool {
    let normalized: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    [
        "key",
        "secret",
        "token",
        "password",
        "passwd",
        "passphrase",
        "credential",
        "authorization",
        "connectionstring",
        "databaseurl",
        "cookie",
    ]
    .iter()
    .any(|part| normalized.contains(part))
}

/// One decoded byte and the source range it came from.
type Decoded = (u8, usize, usize);

/// Percent-decode `text`.
fn percent_decoded(text: &[u8]) -> impl Iterator<Item = Decoded> + '_ {
    let hex = |byte: u8| char::from(byte).to_digit(16);
    let mut index = 0;
    std::iter::from_fn(move || {
        let first = *text.get(index)?;
        let escape = match text.get(index..index + 3) {
            Some([b'%', high, low]) => hex(*high).zip(hex(*low)),
            _ => None,
        };
        let (byte, length) = match escape {
            Some((high, low)) => ((high * 16 + low) as u8, 3),
            None => (first, 1),
        };
        let start = index;
        index += length;
        Some((byte, start, index))
    })
}

/// Remove line breaks, plain or JSON-escaped, so wrapped Base64 still matches.
fn unwrapped(text: &[u8]) -> impl Iterator<Item = Decoded> + '_ {
    let mut index = 0;
    std::iter::from_fn(move || {
        loop {
            match (*text.get(index)?, text.get(index + 1)) {
                (b'\n' | b'\r', _) => index += 1,
                (b'\\', Some(b'n' | b'r')) => index += 2,
                (byte, _) => {
                    index += 1;
                    return Some((byte, index - 1, index));
                }
            }
        }
    })
}

/// Add the source spans of the matches in a decoded form of a text. Only the
/// decoded bytes are kept. A second pass finds the source offsets of matches, so
/// no offset map is stored for the whole text.
fn decoded_spans<I: Iterator<Item = Decoded>>(
    matcher: &Regex,
    length: usize,
    decoded: impl Fn() -> I,
    spans: &mut Vec<(usize, usize)>,
) {
    let mut bytes = Vec::with_capacity(length);
    bytes.extend(decoded().map(|(byte, _, _)| byte));
    let mut source = decoded().enumerate();
    for found in matcher.find_iter(&bytes) {
        let Some((_, (_, start, mut end))) = source.find(|(index, _)| *index == found.start())
        else {
            break;
        };
        if found.end() - 1 > found.start()
            && let Some((_, last)) = source.find(|(index, _)| *index == found.end() - 1)
        {
            end = last.2;
        }
        spans.push((start, end));
    }
}

struct Matchers {
    all: Regex,
    base64: Regex,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    matcher: Option<Arc<Matchers>>,
}
impl Snapshot {
    pub fn redact(&self, text: &str) -> String {
        self.redacted(text).unwrap_or_else(|| text.to_owned())
    }
    /// The redacted text, or `None` when the text holds no secret.
    fn redacted(&self, text: &str) -> Option<String> {
        let matchers = self.matcher.as_ref()?;
        let source = text.as_bytes();
        let mut spans: Vec<_> = matchers
            .all
            .find_iter(source)
            .map(|found| (found.start(), found.end()))
            .collect();
        if source.contains(&b'%') {
            let decoded = || percent_decoded(source);
            decoded_spans(&matchers.all, source.len(), decoded, &mut spans);
        }
        if source
            .iter()
            .any(|byte| matches!(byte, b'\n' | b'\r' | b'\\'))
        {
            let decoded = || unwrapped(source);
            decoded_spans(&matchers.base64, source.len(), decoded, &mut spans);
        }
        // Preserve existing markers, but still replace a known value that
        // spans one. Splitting on the marker would miss such values.
        let markers: Vec<_> = text.match_indices(REPLACEMENT).collect();
        spans.retain(|(start, end)| {
            let index = markers.partition_point(|(at, _)| at <= start);
            index == 0 || *end > markers[index - 1].0 + REPLACEMENT.len()
        });
        if spans.is_empty() {
            return None;
        }
        spans.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (start, end) in spans {
            match merged.last_mut() {
                Some(last) if start < last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        let mut result = String::new();
        let mut cursor = 0;
        for (start, end) in merged {
            result.push_str(&text[cursor..start]);
            result.push_str(REPLACEMENT);
            cursor = end;
        }
        result.push_str(&text[cursor..]);
        Some(result)
    }
    fn holds_secret(&self, message: &spore_models::Message) -> bool {
        let text = |text: &str| self.redacted(text).is_some();
        text(&message.text)
            || message
                .tool_calls
                .iter()
                .any(|call| self.json_holds_secret(&call.arguments))
            || message
                .provider_data
                .as_ref()
                .is_some_and(|data| self.json_holds_secret(data))
            || message
                .images
                .iter()
                .any(|image| image.source.as_deref().is_some_and(text))
    }
    fn json_holds_secret(&self, value: &Value) -> bool {
        match value {
            Value::String(text) => self.redacted(text).is_some(),
            Value::Array(items) => items.iter().any(|item| self.json_holds_secret(item)),
            Value::Object(fields) => fields.values().any(|item| self.json_holds_secret(item)),
            _ => false,
        }
    }
    /// Rewrite text values, never structural JSON field names or numeric types.
    pub fn json(&self, value: &mut Value) {
        match value {
            Value::String(text) => {
                if let Some(redacted) = self.redacted(text) {
                    *text = redacted;
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.json(item)),
            Value::Object(fields) => fields.values_mut().for_each(|item| self.json(item)),
            _ => {}
        }
    }
    /// Redact strings by default; retain explicitly structural identities and
    /// paths required by the client. This is separate from model request text.
    pub fn display(&self, value: &mut Value) {
        match value {
            Value::String(text) => *text = self.redact(text),
            Value::Array(items) => items.iter_mut().for_each(|item| self.display(item)),
            Value::Object(fields) => {
                let image = fields.contains_key("media_type") && fields.contains_key("data");
                for (key, item) in fields {
                    let structural = matches!(
                        key.as_str(),
                        "jsonrpc"
                            | "id"
                            | "session"
                            | "session_id"
                            | "turn_id"
                            | "owner_turn"
                            | "request_id"
                            | "tool_id"
                            | "tool_call_id"
                            | "role"
                            | "kind"
                            | "type"
                            | "status"
                            | "event"
                            | "method"
                            | "provider"
                            | "model"
                            | "route"
                            | "thinking"
                            | "reasoning_effort"
                            | "media_type"
                            | "workspace"
                            | "state_dir"
                            | "path"
                    ) || (image && matches!(key.as_str(), "data" | "source"));
                    if !structural || !item.is_string() {
                        self.display(item);
                    }
                }
            }
            _ => {}
        }
    }
    pub fn request(&self, request: &mut Request) {
        request.system = self.redact(&request.system);
        // Messages are shared between a request and its copies. Write only the
        // ones that hold a secret.
        let secret: Vec<usize> = (0..request.messages.len())
            .filter(|&index| self.holds_secret(&request.messages[index]))
            .collect();
        for index in secret {
            let message = &mut request.messages[index];
            message.text = self.redact(&message.text);
            for call in &mut message.tool_calls {
                self.json(&mut call.arguments);
            }
            if let Some(data) = &mut message.provider_data {
                self.json(data);
            }
            for image in &mut message.images {
                if let Some(source) = &mut image.source {
                    *source = self.redact(source);
                }
            }
        }
        for tool in &mut request.tools {
            tool.description = self.redact(&tool.description);
            self.json(&mut tool.parameters);
        }
    }
}

#[derive(Default)]
struct State {
    known: BTreeSet<String>,
    snapshot: Snapshot,
    warning: Option<String>,
}
/// One instance is shared by all model routes and server output for a session.
/// Previously seen values stay protected after a file is changed or removed.
pub struct SecretFilter {
    workspace: PathBuf,
    excluded: PathBuf,
    state: Mutex<State>,
    /// Refresh requests so far. A walk serves every request made before it starts.
    requests: AtomicU64,
    walk: Mutex<Walk>,
}

#[derive(Default)]
struct Walk {
    /// The last request that the last walk served.
    served: u64,
    error: Option<String>,
    /// Dotenv files whose values are already known.
    files: Files,
    walks: u64,
    reads: u64,
}
type Files = BTreeMap<PathBuf, (Stamp, Instant)>;

/// Unchanged files are read again after this time.
const REUSE_LIMIT: Duration = Duration::from_secs(30);
/// A file that changed this recently can change again within one timestamp
/// tick, so its stamp is not trusted.
const SETTLE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    mode: u32,
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl Stamp {
    #[cfg(unix)]
    fn of(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            mode: metadata.mode(),
            length: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
    fn settled(&self) -> bool {
        let Ok(changed) = u64::try_from(self.changed.0) else {
            return false;
        };
        SystemTime::UNIX_EPOCH
            .checked_add(Duration::new(changed, self.changed.1 as u32))
            .and_then(|changed| changed.elapsed().ok())
            .is_some_and(|age| age >= SETTLE)
    }
}
impl SecretFilter {
    /// The filter for one workspace. All users of the same workspace in this
    /// process share it, so their scans and known values are shared.
    pub fn new(workspace: PathBuf, excluded: PathBuf) -> Arc<Self> {
        static SHARED: Mutex<BTreeMap<(PathBuf, PathBuf), Weak<SecretFilter>>> =
            Mutex::new(BTreeMap::new());
        let excluded = excluded.canonicalize().unwrap_or(excluded);
        let mut shared = SHARED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        shared.retain(|_, filter| filter.strong_count() > 0);
        let key = (workspace.clone(), excluded.clone());
        if let Some(filter) = shared.get(&key).and_then(Weak::upgrade) {
            return filter;
        }
        let filter = Arc::new(Self {
            workspace,
            excluded,
            state: Mutex::new(State::default()),
            requests: AtomicU64::new(0),
            walk: Mutex::new(Walk::default()),
        });
        shared.insert(key, Arc::downgrade(&filter));
        filter
    }
    pub fn cached(&self) -> io::Result<Snapshot> {
        Ok(self.state.lock().map_err(|_| refused())?.snapshot.clone())
    }
    pub fn refresh(&self) -> io::Result<Snapshot> {
        let request = self.requests.fetch_add(1, SeqCst) + 1;
        let mut walk = self.walk.lock().map_err(|_| refused())?;
        // A walk that started before this request can miss a new secret, so
        // only a later one is shared.
        if walk.served < request {
            walk.served = self.requests.load(SeqCst);
            walk.error = self.scan(&mut walk).err().map(|error| error.to_string());
        }
        match &walk.error {
            Some(error) => Err(io::Error::other(error.clone())),
            None => self.cached(),
        }
    }
    fn scan(&self, walk: &mut Walk) -> io::Result<()> {
        walk.walks += 1;
        let _timer = spore_policy::counters::scan_timer();
        let mut values = BTreeSet::new();
        for (name, value) in std::env::vars_os() {
            if sensitive_name(&name.to_string_lossy()) {
                let value = value.into_string().map_err(|_| refused())?;
                add_value(&mut values, value)?;
            }
        }
        let mut scan = Scan {
            values: &mut values,
            entries: 0,
            files: 0,
            bytes: 0,
            excluded: &self.excluded,
            known: &walk.files,
            seen: Files::new(),
            reads: 0,
        };
        let scanned = scan.workspace(&self.workspace);
        let (seen, reads) = (scan.seen, scan.reads);
        walk.reads += reads;
        // Values collected before a failure are still masked.
        let mut state = self.state.lock().map_err(|_| refused())?;
        let mut known = state.known.clone();
        known.extend(values);
        if known.len() > MAX_VALUES {
            return Err(refused());
        }
        if known != state.known {
            let snapshot = compile(&known)?;
            state.known = known;
            state.snapshot = snapshot;
        }
        // Their values are now known, so these files need no new read.
        walk.files = seen;
        scanned
    }
    /// A failed scan must not stop the session or hide its text. It keeps the
    /// masking of values already known and warns once for each new error.
    pub async fn refreshed(self: &Arc<Self>) -> io::Result<Snapshot> {
        let filter = self.clone();
        let result = tokio::task::spawn_blocking(move || filter.refresh())
            .await
            .map_err(|_| refused())?;
        let warning = result.as_ref().err().map(ToString::to_string);
        let mut state = self.state.lock().map_err(|_| refused())?;
        if warning != state.warning {
            if let Some(warning) = &warning {
                eprintln!("Warning: {warning}. Only known secret values are masked.");
            }
            state.warning = warning;
        }
        Ok(result.unwrap_or_else(|_| state.snapshot.clone()))
    }
}
fn add_value(values: &mut BTreeSet<String>, value: String) -> io::Result<()> {
    if value.is_empty() {
        return Ok(());
    }
    if value.len() > MAX_VALUE_BYTES || value.contains('\0') {
        return Err(refused());
    }
    values.insert(value);
    if values.len() > MAX_VALUES {
        return Err(refused());
    }
    Ok(())
}
/// Every text form of one value, and whether the form is Base64.
fn variants(value: &str) -> Vec<(String, bool)> {
    let spaced = value
        .chars()
        .map(|ch| ch.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let mut variants = vec![
        (value.to_owned(), false),
        (value.chars().rev().collect(), false),
        (spaced, false),
    ];
    for engine in [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD] {
        variants.push((engine.encode(value), true));
    }
    if value.len() < MIN_ENCODED_BYTES {
        return variants;
    }
    // Inside longer encoded text the value starts at one of three byte
    // offsets. Keep the characters that depend on the value alone.
    for offset in 0..3 {
        let mut shifted = vec![0; offset];
        shifted.extend_from_slice(value.as_bytes());
        let start = (offset * 8).div_ceil(6);
        let end = shifted.len() * 8 / 6;
        for engine in [STANDARD_NO_PAD, URL_SAFE_NO_PAD] {
            variants.push((engine.encode(&shifted)[start..end].to_owned(), true));
        }
    }
    let pairs: Vec<_> = value.bytes().map(|byte| format!("{byte:02x}")).collect();
    for separator in ["", ":", " "] {
        let hex = pairs.join(separator);
        variants.push((hex.to_ascii_uppercase(), false));
        variants.push((hex, false));
    }
    variants
}

fn matcher(patterns: &BTreeSet<String>) -> io::Result<Regex> {
    let mut patterns: Vec<_> = patterns.iter().collect();
    patterns.sort_by(|left, right| right.len().cmp(&left.len()).then(left.cmp(right)));
    let pattern = patterns
        .iter()
        .map(|value| regex::escape(value))
        .collect::<Vec<_>>()
        .join("|");
    RegexBuilder::new(&pattern)
        .size_limit(128 * 1024 * 1024)
        .build()
        .map_err(|_| refused())
}

fn compile(values: &BTreeSet<String>) -> io::Result<Snapshot> {
    let mut all = BTreeSet::new();
    let mut base64 = BTreeSet::new();
    let mut bytes = 0usize;
    for value in values {
        for (variant, is_base64) in variants(value) {
            if is_base64 {
                base64.insert(variant.clone());
            }
            // Tool results often contain JSON encoded inside a text field.
            // Cover that escaping before the enclosing request is serialized.
            let escaped = serde_json::to_string(&variant).map_err(|_| refused())?;
            for candidate in [variant, escaped[1..escaped.len() - 1].to_owned()] {
                if !candidate.is_empty() && all.insert(candidate.clone()) {
                    bytes = bytes.checked_add(candidate.len()).ok_or_else(refused)?;
                    if bytes > MAX_PATTERN_BYTES {
                        return Err(refused());
                    }
                }
            }
        }
    }
    if all.is_empty() {
        return Ok(Snapshot::default());
    }
    Ok(Snapshot {
        matcher: Some(Arc::new(Matchers {
            all: matcher(&all)?,
            base64: matcher(&base64)?,
        })),
    })
}

struct Scan<'a> {
    values: &'a mut BTreeSet<String>,
    entries: usize,
    files: usize,
    bytes: usize,
    excluded: &'a Path,
    known: &'a Files,
    seen: Files,
    reads: u64,
}
impl Scan<'_> {
    #[cfg(unix)]
    fn workspace(&mut self, root: &Path) -> io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let root = root
            .canonicalize()
            .map_err(|_| refused_at(root, "cannot resolve workspace"))?;
        if root.as_path() == self.excluded {
            return Ok(());
        }
        let directory = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&root)
            .map_err(|_| refused_at(&root, "cannot open workspace"))?;
        self.directory(&directory, &root, 0)
    }
    #[cfg(not(unix))]
    fn workspace(&mut self, _: &Path) -> io::Result<()> {
        Err(refused())
    }
    #[cfg(unix)]
    fn directory(&mut self, directory: &File, path: &Path, depth: usize) -> io::Result<()> {
        use std::os::{
            fd::{AsRawFd, FromRawFd},
            unix::{ffi::OsStrExt, fs::MetadataExt},
        };
        let entries = std::fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))
            .map_err(|_| refused_at(path, "cannot list directory"))?;
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Err(refused_at(path, "cannot list directory")),
            };
            self.entries += 1;
            if self.entries > MAX_ENTRIES {
                return Err(refused_at(path, "too many entries"));
            }
            let name = entry.file_name();
            let child = path.join(&name);
            if child == self.excluded {
                continue;
            }
            let kind = match entry.file_type() {
                Ok(kind) => kind,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Err(refused_at(&child, "cannot inspect entry")),
            };
            if kind.is_symlink() {
                continue;
            }
            let env_file =
                name == ".env" || name.to_str().is_some_and(|name| name.starts_with(".env."));
            if kind.is_dir() {
                if matches!(
                    name.to_str(),
                    Some(
                        ".git"
                            | ".spore"
                            | "node_modules"
                            | "target"
                            | ".venv"
                            | "venv"
                            | "__pycache__"
                    )
                ) || image_layers(&name, &child)
                {
                    continue;
                }
                if depth >= MAX_DEPTH {
                    return Err(refused_at(&child, "directory nesting is too deep"));
                }
            } else if !kind.is_file() || !env_file {
                continue;
            }
            let entry_name = std::ffi::CString::new(name.as_bytes()).map_err(|_| refused())?;
            let flags = libc::O_RDONLY
                | libc::O_NOFOLLOW
                | libc::O_NONBLOCK
                | libc::O_CLOEXEC
                | if kind.is_dir() { libc::O_DIRECTORY } else { 0 };
            // Each child is opened relative to a held directory descriptor. A
            // rename or symlink swap cannot escape the selected workspace.
            let fd = unsafe { libc::openat(directory.as_raw_fd(), entry_name.as_ptr(), flags) };
            if fd < 0 {
                let error = io::Error::last_os_error();
                let held = Path::new("/proc/self/fd")
                    .join(directory.as_raw_fd().to_string())
                    .join(&name);
                let owner_and_mode = std::fs::symlink_metadata(held)
                    .ok()
                    .map(|metadata| (metadata.uid(), metadata.mode()));
                // SAFETY: geteuid has no preconditions and cannot fail.
                if may_skip(&error, owner_and_mode, unsafe { libc::geteuid() }) {
                    continue;
                }
                return Err(refused_at(&child, "cannot open"));
            }
            let mut file = unsafe { File::from_raw_fd(fd) };
            if kind.is_dir() {
                self.directory(&file, &child, depth + 1)?;
            } else {
                self.files += 1;
                let failed = |reason| refused_at(&child, reason);
                let metadata = file.metadata().map_err(|_| failed("cannot inspect"))?;
                if self.files > MAX_FILES || !metadata.is_file() || metadata.len() > MAX_FILE_BYTES
                {
                    return Err(failed("dotenv file limit"));
                }
                let stamp = Stamp::of(&metadata);
                if let Some((known, read_at)) = self.known.get(&child)
                    && *known == stamp
                    && read_at.elapsed() < REUSE_LIMIT
                {
                    self.bytes += metadata.len() as usize;
                    if self.bytes > MAX_SOURCE_BYTES {
                        return Err(failed("dotenv size limit"));
                    }
                    self.seen.insert(child, (stamp, *read_at));
                    continue;
                }
                self.reads += 1;
                let mut bytes = Vec::new();
                (&mut file)
                    .take(MAX_FILE_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| failed("cannot read"))?;
                self.bytes += bytes.len();
                if bytes.len() as u64 > MAX_FILE_BYTES || self.bytes > MAX_SOURCE_BYTES {
                    return Err(failed("dotenv size limit"));
                }
                let text = std::str::from_utf8(&bytes).map_err(|_| failed("not UTF-8"))?;
                parse_env(text, self.values).map_err(|_| failed("invalid dotenv file"))?;
                if stamp.settled() {
                    self.seen.insert(child, (stamp, Instant::now()));
                }
            }
        }
        Ok(())
    }
}

/// Literal dotenv syntax: export, comments, quotes, multiline quoted values,
/// and double-quoted escapes. No shell execution or variable interpolation.
fn parse_env(text: &str, values: &mut BTreeSet<String>) -> io::Result<()> {
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let line = line.trim_start_matches('\u{feff}').trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line
            .strip_prefix("export ")
            .or_else(|| line.strip_prefix("export\t"))
            .unwrap_or(line)
            .trim_start();
        let Some((name, raw)) = line.split_once('=') else {
            continue;
        };
        let mut raw = raw.trim_start().to_owned();
        let quote = raw.chars().next().filter(|ch| matches!(ch, '\'' | '"'));
        let value = if let Some(quote) = quote {
            let mut end = None;
            loop {
                let mut escaped = false;
                for (index, ch) in raw.char_indices().skip(1) {
                    if ch == quote && !escaped {
                        end = Some(index);
                        break;
                    }
                    escaped = ch == '\\' && !escaped && quote == '"';
                }
                if end.is_some() {
                    break;
                }
                let next = lines.next().ok_or_else(refused)?;
                raw.push('\n');
                raw.push_str(next);
                if raw.len() > MAX_VALUE_BYTES + 2 {
                    return Err(refused());
                }
            }
            let end = end.ok_or_else(refused)?;
            let suffix = raw[end + 1..].trim_start();
            if !suffix.is_empty() && !suffix.starts_with('#') {
                return Err(refused());
            }
            let literal = raw[1..end].to_owned();
            if sensitive_name(name.trim()) {
                add_value(values, literal.clone())?;
            }
            if quote == '"' {
                let mut value = String::new();
                let mut chars = literal.chars();
                while let Some(ch) = chars.next() {
                    if ch == '\\' {
                        match chars.next() {
                            Some('n') => value.push('\n'),
                            Some('r') => value.push('\r'),
                            Some('t') => value.push('\t'),
                            Some('"') => value.push('"'),
                            Some('\\') => value.push('\\'),
                            Some(other) => {
                                value.push('\\');
                                value.push(other);
                            }
                            None => value.push('\\'),
                        }
                    } else {
                        value.push(ch);
                    }
                }
                value
            } else {
                literal
            }
        } else {
            let comment = raw.char_indices().find_map(|(index, ch)| {
                (ch == '#'
                    && (index == 0
                        || raw[..index]
                            .chars()
                            .next_back()
                            .is_some_and(char::is_whitespace)))
                .then_some(index)
            });
            comment
                .map_or(raw.as_str(), |end| &raw[..end])
                .trim_end()
                .to_owned()
        };
        if sensitive_name(name.trim()) {
            add_value(values, value)?;
        }
    }
    Ok(())
}

pub struct RedactingProvider {
    inner: Arc<dyn Provider>,
    filter: Arc<SecretFilter>,
}
impl RedactingProvider {
    pub fn wrap(inner: Arc<dyn Provider>, filter: Arc<SecretFilter>) -> Arc<dyn Provider> {
        Arc::new(Self { inner, filter })
    }
}
#[async_trait]
impl Provider for RedactingProvider {
    fn model(&self) -> ModelInfo {
        self.inner.model()
    }
    fn supports_images(&self) -> bool {
        self.inner.supports_images()
    }
    fn without_reasoning(&self) -> Option<Arc<dyn Provider>> {
        self.inner
            .without_reasoning()
            .map(|inner| Self::wrap(inner, self.filter.clone()))
    }
    async fn stream(
        &self,
        mut request: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        let snapshot = self
            .filter
            .refreshed()
            .await
            .map_err(|_| ModelError::Invalid(refused().to_string()))?;
        snapshot.request(&mut request);
        self.inner.stream(request, events, cancel).await
    }
}

#[cfg(test)]
mod tests {
    use super::may_skip;
    use std::io::{Error, ErrorKind};

    #[test]
    fn only_vanished_or_already_unreadable_entries_are_skipped() {
        let denied = Error::from(ErrorKind::PermissionDenied);
        assert!(may_skip(&Error::from(ErrorKind::NotFound), None, 1000));
        assert!(may_skip(&denied, Some((100_000, 0o40700)), 1000));
        assert!(may_skip(&denied, Some((1000, 0o40000)), 1000));
        assert!(!may_skip(&denied, Some((1000, 0o40100)), 1000));
        assert!(!may_skip(&denied, None, 1000));
        assert!(!may_skip(
            &Error::from(ErrorKind::Other),
            Some((0, 0)),
            1000
        ));
    }

    fn counts(filter: &super::SecretFilter) -> (u64, u64) {
        let walk = filter.walk.lock().unwrap();
        (walk.walks, walk.reads)
    }

    #[test]
    fn callers_waiting_together_share_one_walk() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(".env"), "API_KEY=shared-private-value\n").unwrap();
        let state = root.path().join("state");
        let filter = super::SecretFilter::new(root.path().into(), state.clone());
        let other = super::SecretFilter::new(root.path().into(), state);
        assert!(std::sync::Arc::ptr_eq(&filter, &other));
        // Hold the walk until all four callers have asked.
        let held = filter.walk.lock().unwrap();
        std::thread::scope(|scope| {
            let callers: Vec<_> = (0..4).map(|_| scope.spawn(|| filter.refresh())).collect();
            while filter.requests.load(super::SeqCst) < 4 {
                std::thread::yield_now();
            }
            drop(held);
            for caller in callers {
                let snapshot = caller.join().unwrap().unwrap();
                assert!(!snapshot.redact("shared-private-value").contains("private"));
            }
        });
        assert_eq!(counts(&filter).0, 1);
    }

    #[test]
    fn an_unchanged_file_is_not_read_again_and_changes_are_seen() {
        let root = tempfile::tempdir().unwrap();
        let dotenv = root.path().join(".env");
        std::fs::write(&dotenv, "API_KEY=first-private-value\n").unwrap();
        let filter = super::SecretFilter::new(root.path().into(), root.path().join("state"));
        filter.refresh().unwrap();
        std::thread::sleep(super::SETTLE + std::time::Duration::from_millis(100));
        filter.refresh().unwrap();
        filter.refresh().unwrap();
        assert_eq!(counts(&filter), (3, 2));

        // The same size, a new content and a restored modification time.
        let modified = std::fs::metadata(&dotenv).unwrap().modified().unwrap();
        std::fs::write(&dotenv, "API_KEY=other-private-value\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&dotenv)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let snapshot = filter.refresh().unwrap();
        assert!(!snapshot.redact("other-private-value").contains("private"));
        assert!(!snapshot.redact("first-private-value").contains("private"));

        std::fs::write(
            root.path().join(".env.local"),
            "API_KEY=added-private-value\n",
        )
        .unwrap();
        let snapshot = filter.refresh().unwrap();
        assert!(!snapshot.redact("added-private-value").contains("private"));
    }

    #[test]
    fn a_failed_walk_is_reported_and_a_bad_file_is_read_again() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(".env"), "API_KEY='unterminated\n").unwrap();
        let filter = super::SecretFilter::new(root.path().into(), root.path().join("state"));
        assert!(filter.refresh().is_err());
        std::thread::sleep(super::SETTLE + std::time::Duration::from_millis(100));
        assert!(filter.refresh().is_err());
        assert!(filter.refresh().is_err());
        assert_eq!(counts(&filter), (3, 3));
    }
}
