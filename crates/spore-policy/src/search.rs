//! Bounded, in-process search. No shell or project command is executed.
use crate::{ExecutionError, ExecutionOutput, ExecutionProfile, SearchKind, resolve_path};
use ignore::WalkBuilder;
use memchr::memmem;
use regex::{Regex, RegexBuilder};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};
use tokio_util::sync::CancellationToken;

const ENTRY_LIMIT: usize = 20_000;
const BYTE_LIMIT: usize = 16 * 1024 * 1024;
const FILE_LIMIT: usize = 1024 * 1024;
const OUTPUT_LIMIT: usize = 40_000;
const MAX_DEPTH: usize = 64;
const SEARCH_DEADLINE: Duration = Duration::from_secs(2);
const REGEX_SIZE_LIMIT: usize = 1024 * 1024;
const REGEX_DFA_SIZE_LIMIT: usize = 1024 * 1024;
const MATCH_PREVIEW_LIMIT: usize = 512;
const MATCH_PREVIEW_CONTEXT: usize = 96;
const CACHE_FILE_LIMIT: usize = 512 * 1024;
const CACHE_BYTE_LIMIT: usize = 64 * 1024 * 1024;
const CACHE_ENTRY_LIMIT: usize = 4_096;
const CACHE_TTL: Duration = Duration::from_secs(600);

pub(crate) struct Request {
    pub path: String,
    pub query: String,
    pub kind: SearchKind,
    pub limit: usize,
    pub exclude: Vec<String>,
    pub regex: bool,
    pub case_insensitive: bool,
}

#[derive(Serialize)]
struct Match {
    path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

#[derive(Serialize)]
struct Results {
    backend: &'static str,
    matching: &'static str,
    matches: Vec<Match>,
    truncated: bool,
    stop_reason: Option<&'static str>,
    skipped_files: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: SystemTime,
    // On Unix this is the inode change time (ctime), which cannot be set by
    // userspace and therefore catches same-length rewrites even when the
    // modification time is restored. Other platforms only have mtime and
    // length, so they cannot detect that case.
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    length: u64,
}

impl FileStamp {
    fn from_metadata(metadata: &fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            // Filesystems without a usable modification time are searched
            // directly rather than cached, so stale content is never served.
            modified: metadata.modified().ok()?,
            #[cfg(unix)]
            ctime: metadata.ctime(),
            #[cfg(unix)]
            ctime_nsec: metadata.ctime_nsec(),
            length: metadata.len(),
        })
    }
}

struct CacheEntry {
    stamp: FileStamp,
    text: Arc<str>,
    inserted: Instant,
    last_use: u64,
}

struct ContentCache {
    entries: HashMap<PathBuf, CacheEntry>,
    order: BTreeMap<u64, PathBuf>,
    bytes: usize,
    tick: u64,
    byte_limit: usize,
    entry_limit: usize,
}

impl ContentCache {
    fn new(byte_limit: usize, entry_limit: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: BTreeMap::new(),
            bytes: 0,
            tick: 0,
            byte_limit,
            entry_limit,
        }
    }

    fn get(&mut self, path: &Path, stamp: FileStamp) -> Option<Arc<str>> {
        self.get_at(path, stamp, Instant::now())
    }

    fn get_at(&mut self, path: &Path, stamp: FileStamp, now: Instant) -> Option<Arc<str>> {
        let (matches, expired) = {
            let entry = self.entries.get(path)?;
            (
                entry.stamp == stamp,
                now.saturating_duration_since(entry.inserted) > CACHE_TTL,
            )
        };
        if !matches || expired {
            self.remove(path);
            return None;
        }
        let tick = self.next_tick();
        let entry = self.entries.get_mut(path)?;
        let previous = entry.last_use;
        entry.last_use = tick;
        let text = Arc::clone(&entry.text);
        self.order.remove(&previous);
        self.order.insert(tick, path.to_path_buf());
        Some(text)
    }

    fn insert(&mut self, path: PathBuf, stamp: FileStamp, text: Arc<str>) {
        self.remove(&path);
        let tick = self.next_tick();
        self.bytes += text.len();
        self.order.insert(tick, path.clone());
        self.entries.insert(
            path,
            CacheEntry {
                stamp,
                text,
                inserted: Instant::now(),
                last_use: tick,
            },
        );
        while self.bytes > self.byte_limit || self.entries.len() > self.entry_limit {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.bytes -= removed.text.len();
            }
        }
    }

    fn remove(&mut self, path: &Path) {
        if let Some(removed) = self.entries.remove(path) {
            self.bytes -= removed.text.len();
            self.order.remove(&removed.last_use);
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    #[cfg(test)]
    fn stats(&self) -> (usize, usize) {
        (self.entries.len(), self.bytes)
    }
}

fn content_cache() -> &'static Mutex<ContentCache> {
    static CACHE: OnceLock<Mutex<ContentCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ContentCache::new(CACHE_BYTE_LIMIT, CACHE_ENTRY_LIMIT)))
}

fn cache_key(path: &Path) -> Option<PathBuf> {
    // `absolute` never resolves symlinks or touches the filesystem; search
    // paths are already canonical except for the final component.
    std::path::absolute(path).ok()
}

fn read_cacheable_text(path: &Path, length: u64) -> Option<Arc<str>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::with_capacity(length.min(CACHE_FILE_LIMIT as u64) as usize);
    file.take((FILE_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > FILE_LIMIT || bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok().map(Arc::from)
}

fn cached_text(path: &Path) -> Option<Arc<str>> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return None;
    }
    if metadata.len() > CACHE_FILE_LIMIT as u64 {
        return None;
    }
    let stamp = FileStamp::from_metadata(&metadata)?;
    let key = cache_key(path)?;
    let cache = content_cache();
    {
        let mut cache = cache.lock().ok()?;
        if let Some(text) = cache.get(&key, stamp) {
            return Some(text);
        }
    }
    let text = read_cacheable_text(path, metadata.len())?;
    // Revalidate after reading so bytes from a concurrently changing file are
    // not stored under the pre-read stamp.
    let after = fs::symlink_metadata(path).ok()?;
    if !after.is_file() || FileStamp::from_metadata(&after) != Some(stamp) {
        return Some(text);
    }
    if text.len() <= CACHE_FILE_LIMIT
        && let Ok(mut cache) = cache.lock()
    {
        cache.insert(key, stamp, Arc::clone(&text));
    }
    Some(text)
}

fn memmem_find(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return Some((0, 0));
    }
    let start = memmem::find(haystack.as_bytes(), needle.as_bytes())?;
    let end = start + needle.len();
    if haystack.is_char_boundary(start) && haystack.is_char_boundary(end) {
        return Some((start, end));
    }
    // A byte match outside a character boundary cannot be reported as a
    // string range; retain the historical `str::find` behavior.
    haystack
        .find(needle)
        .map(|start| (start, start + needle.len()))
}

fn check_cancel(
    cancel: &CancellationToken,
    lifetime: &CancellationToken,
) -> Result<(), ExecutionError> {
    if cancel.is_cancelled() || lifetime.is_cancelled() {
        return Err(ExecutionError::Cancelled);
    }
    Ok(())
}

fn declaration(line: &str) -> bool {
    let mut line = line.trim_start();
    for prefix in [
        "export ",
        "default ",
        "pub ",
        "pub(crate) ",
        "pub(super) ",
        "async ",
        "unsafe ",
    ] {
        if let Some(rest) = line.strip_prefix(prefix) {
            line = rest;
        }
    }
    [
        "fn ",
        "struct ",
        "enum ",
        "trait ",
        "type ",
        "mod ",
        "const ",
        "static ",
        "def ",
        "class ",
        "func ",
        "function ",
        "interface ",
        "let ",
        "var ",
    ]
    .iter()
    .any(|prefix| line.starts_with(prefix))
}

fn excluded(path: &Path, exclusions: &[PathBuf]) -> bool {
    path.components().any(|component| {
        matches!(component, Component::Normal(name)
            if [".git", ".agent-work", "target", "node_modules"].iter().any(|ignored| name == *ignored))
    }) || exclusions.iter().any(|excluded| path.starts_with(excluded))
}

fn find_match(
    haystack: &str,
    regex: Option<&Regex>,
    needle: &str,
    folded_needle: Option<&str>,
    simd_literal: bool,
) -> Option<(usize, usize)> {
    if let Some(regex) = regex {
        return regex
            .find(haystack)
            .map(|found| (found.start(), found.end()));
    }
    if let Some(folded) = folded_needle {
        let folded_haystack = haystack.to_lowercase();
        return folded_haystack
            .find(folded)
            .map(|start| (start, start + folded.len()));
    }
    if simd_literal {
        return memmem_find(haystack, needle);
    }
    haystack
        .find(needle)
        .map(|start| (start, start + needle.len()))
}

fn bounded_preview(line: &str, start: usize, end: usize) -> String {
    if line.len() <= MATCH_PREVIEW_LIMIT {
        return line.into();
    }
    let mut from = start.saturating_sub(MATCH_PREVIEW_CONTEXT).min(line.len());
    while from > 0 && !line.is_char_boundary(from) {
        from -= 1;
    }
    let mut to = end
        .saturating_add(MATCH_PREVIEW_CONTEXT)
        .min(from.saturating_add(MATCH_PREVIEW_LIMIT))
        .min(line.len());
    while to < line.len() && !line.is_char_boundary(to) {
        to += 1;
    }
    if to <= from {
        return String::new();
    }
    let mut preview = String::with_capacity(to - from + 6);
    if from > 0 {
        preview.push('…');
    }
    preview.push_str(&line[from..to]);
    if to < line.len() {
        preview.push('…');
    }
    preview
}

fn walker(root: &Path, base: &Path, exclusions: &[PathBuf]) -> WalkBuilder {
    let base = base.to_path_buf();
    let exclusions = exclusions.to_vec();
    let mut builder = WalkBuilder::new(root);
    builder
        // Preserve the historical behavior of searching hidden files. The
        // hard exclusions still skip repository and build directories.
        .hidden(false)
        // Ignore files in parent directories are outside the authorized
        // search root, so do not read them.
        .parents(false)
        .ignore(true)
        .git_ignore(true)
        .git_exclude(true)
        // Never read the user's global gitignore or other host configuration.
        .git_global(false)
        // Honor workspace-local ignore files even outside a git checkout.
        .require_git(false)
        .follow_links(false)
        .sort_by_file_name(|left, right| left.cmp(right))
        .filter_entry(move |entry| {
            entry
                .path()
                .strip_prefix(&base)
                .is_ok_and(|relative| !excluded(relative, &exclusions))
        });
    builder
}

pub(crate) fn run(
    profile: &ExecutionProfile,
    request: Request,
    cancel: &CancellationToken,
    lifetime: &CancellationToken,
) -> Result<ExecutionOutput, ExecutionError> {
    run_until(
        profile,
        request,
        cancel,
        lifetime,
        Instant::now() + SEARCH_DEADLINE,
    )
}

/// Whether the walk goes on after one step.
enum Flow {
    Next,
    Stop,
}

/// A file body for line search.
enum Loaded {
    Text(Arc<str>),
    Skip,
    Stop,
}

fn validate_request(request: &Request) -> Result<Vec<PathBuf>, ExecutionError> {
    if !(1..=200).contains(&request.limit)
        || request.query.len() > 1024
        || request.query.contains(['\n', '\r', '\0'])
        || (!matches!(request.kind, SearchKind::Files) && request.query.is_empty())
        || request.exclude.len() > 64
    {
        return Err(ExecutionError::Denied(
            "invalid search query, limit, or exclusions".into(),
        ));
    }
    let mut exclusions = Vec::new();
    for value in &request.exclude {
        let path = Path::new(value);
        if value.is_empty()
            || value.len() > 1024
            || !path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(ExecutionError::Denied(
                "exclusions must be relative path prefixes".into(),
            ));
        }
        exclusions.push(path.to_path_buf());
    }
    Ok(exclusions)
}

fn compile_regex(request: &Request) -> Result<Option<regex::Regex>, ExecutionError> {
    if !request.regex {
        return Ok(None);
    }
    let mut builder = RegexBuilder::new(&request.query);
    builder
        .size_limit(REGEX_SIZE_LIMIT)
        .dfa_size_limit(REGEX_DFA_SIZE_LIMIT)
        .case_insensitive(request.case_insensitive);
    builder
        .build()
        .map(Some)
        .map_err(|_| ExecutionError::Denied("invalid search regex".into()))
}

fn matching_label(kind: &SearchKind, regex: bool) -> &'static str {
    match (kind, regex) {
        (SearchKind::Declarations, true) => "declaration_prefix_heuristic_regex",
        (SearchKind::Declarations, false) => "declaration_prefix_heuristic",
        (SearchKind::Files, true) => "regex_path",
        (_, true) => "regex_line",
        (_, false) => "literal_substring",
    }
}

/// Open a regular file for reading without following a final symlink.
fn open_search_file(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    options.open(path)
}

/// State of one search walk.
struct Search<'a> {
    profile: &'a ExecutionProfile,
    request: &'a Request,
    cancel: &'a CancellationToken,
    lifetime: &'a CancellationToken,
    deadline: Instant,
    base: PathBuf,
    exclusions: Vec<PathBuf>,
    regex: Option<regex::Regex>,
    folded_query: Option<String>,
    simd_literal: bool,
    results: Results,
    entries: usize,
    bytes_read: usize,
    output_size: usize,
}

impl Search<'_> {
    fn stop(&mut self, reason: &'static str) -> Flow {
        self.results.stop_reason = Some(reason);
        Flow::Stop
    }

    fn timed_out(&mut self) -> Option<Flow> {
        (Instant::now() >= self.deadline).then(|| self.stop("time_limit"))
    }

    fn find(&self, text: &str) -> Option<(usize, usize)> {
        find_match(
            text,
            self.regex.as_ref(),
            &self.request.query,
            self.folded_query.as_deref(),
            self.simd_literal,
        )
    }

    /// Handle one walk entry.
    fn visit(
        &mut self,
        entry: Result<ignore::DirEntry, ignore::Error>,
    ) -> Result<Flow, ExecutionError> {
        check_cancel(self.cancel, self.lifetime)?;
        if let Some(flow) = self.timed_out() {
            return Ok(flow);
        }
        let entry = entry.map_err(|_| ExecutionError::Failed("search traversal failed".into()))?;
        let path = entry.path();
        let relative = path
            .strip_prefix(&self.base)
            .map_err(|_| ExecutionError::Denied("invalid search path".into()))?;
        if excluded(relative, &self.exclusions) {
            return Ok(Flow::Next);
        }
        if !relative.as_os_str().is_empty()
            && relative
                .components()
                .filter(|part| matches!(part, Component::Normal(_)))
                .count()
                > MAX_DEPTH
        {
            return Ok(self.stop("depth_limit"));
        }
        let metadata = fs::symlink_metadata(path)?;
        if metadata.file_type().is_symlink() {
            self.results.skipped_files += 1;
            return Ok(Flow::Next);
        }
        // Reapply the backend path boundary to each entry, not just the requested root.
        // A hard-denied entry is skipped, so one secret file does not end the walk
        // and its text never reaches the results.
        match resolve_path(
            self.profile,
            path.to_str()
                .ok_or_else(|| ExecutionError::Denied("search path is not UTF-8".into()))?,
            false,
        ) {
            Ok(_) => {}
            Err(ExecutionError::Denied(reason))
                if reason.starts_with("path is permanently denied") =>
            {
                self.results.skipped_files += 1;
                return Ok(Flow::Next);
            }
            Err(error) => return Err(error),
        }
        if metadata.is_dir() {
            return self.count_children(path);
        }
        if !metadata.is_file() {
            self.results.skipped_files += 1;
            return Ok(Flow::Next);
        }
        if matches!(self.request.kind, SearchKind::Files) {
            return self.match_path(relative);
        }
        self.search_file(path, relative, &metadata)
    }

    /// Count a directory's children before searching them. This keeps the
    /// historical entry budget: a directory with 20,001 entries is rejected
    /// before any of its files produce matches.
    fn count_children(&mut self, path: &Path) -> Result<Flow, ExecutionError> {
        for child in fs::read_dir(path)? {
            check_cancel(self.cancel, self.lifetime)?;
            if let Some(flow) = self.timed_out() {
                return Ok(flow);
            }
            child?;
            self.entries += 1;
            if self.entries > ENTRY_LIMIT {
                return Ok(self.stop("entry_limit"));
            }
        }
        Ok(Flow::Next)
    }

    fn match_path(&mut self, relative: &Path) -> Result<Flow, ExecutionError> {
        if self.find(&relative.to_string_lossy()).is_none() {
            return Ok(Flow::Next);
        }
        let result = Match {
            path: relative.into(),
            line: None,
            text: None,
        };
        self.output_size += serde_json::to_vec(&result)
            .map_err(|error| ExecutionError::Failed(error.to_string()))?
            .len();
        if self.output_size > OUTPUT_LIMIT {
            return Ok(self.stop("output_limit"));
        }
        self.results.matches.push(result);
        Ok(Flow::Next)
    }

    /// Read a file body, from the cache when possible. The byte budget is the
    /// same whether content came from the cache or a direct read.
    fn load(&mut self, path: &Path, size: u64) -> Result<Loaded, ExecutionError> {
        if let Some(text) = cached_text(path) {
            self.bytes_read += text.len();
            if self.bytes_read > BYTE_LIMIT {
                self.stop("byte_limit");
                return Ok(Loaded::Stop);
            }
            return Ok(Loaded::Text(text));
        }
        let file = open_search_file(path)?;
        if !file.metadata()?.is_file() {
            self.results.skipped_files += 1;
            return Ok(Loaded::Skip);
        }
        let mut bytes = Vec::with_capacity(size.min((FILE_LIMIT + 1) as u64) as usize);
        file.take((FILE_LIMIT + 1) as u64).read_to_end(&mut bytes)?;
        self.bytes_read += bytes.len();
        if self.bytes_read > BYTE_LIMIT {
            self.stop("byte_limit");
            return Ok(Loaded::Stop);
        }
        if bytes.len() > FILE_LIMIT || bytes.contains(&0) {
            self.results.skipped_files += 1;
            return Ok(Loaded::Skip);
        }
        match String::from_utf8(bytes) {
            Ok(text) => Ok(Loaded::Text(Arc::from(text))),
            Err(_) => {
                self.results.skipped_files += 1;
                Ok(Loaded::Skip)
            }
        }
    }

    fn search_file(
        &mut self,
        path: &Path,
        relative: &Path,
        metadata: &fs::Metadata,
    ) -> Result<Flow, ExecutionError> {
        if metadata.len() > FILE_LIMIT as u64 {
            self.results.skipped_files += 1;
            return Ok(Flow::Next);
        }
        match self.load(path, metadata.len())? {
            Loaded::Text(text) => self.search_lines(&text, relative),
            Loaded::Skip => Ok(Flow::Next),
            Loaded::Stop => Ok(Flow::Stop),
        }
    }

    fn search_lines(&mut self, text: &str, relative: &Path) -> Result<Flow, ExecutionError> {
        for (index, line) in text.lines().enumerate() {
            check_cancel(self.cancel, self.lifetime)?;
            if let Some(flow) = self.timed_out() {
                return Ok(flow);
            }
            let Some((start, end)) = self.find(line) else {
                continue;
            };
            if matches!(self.request.kind, SearchKind::Declarations) && !declaration(line) {
                continue;
            }
            let result = Match {
                path: relative.into(),
                line: Some(index + 1),
                text: Some(if self.regex.is_some() {
                    bounded_preview(line, start, end)
                } else {
                    line.into()
                }),
            };
            let size = serde_json::to_vec(&result)
                .map_err(|error| ExecutionError::Failed(error.to_string()))?
                .len();
            if self.output_size + size > OUTPUT_LIMIT {
                return Ok(self.stop("output_limit"));
            }
            self.output_size += size;
            self.results.matches.push(result);
            if self.results.matches.len() == self.request.limit {
                return Ok(self.stop("result_limit"));
            }
        }
        Ok(Flow::Next)
    }
}

fn run_until(
    profile: &ExecutionProfile,
    request: Request,
    cancel: &CancellationToken,
    lifetime: &CancellationToken,
    deadline: Instant,
) -> Result<ExecutionOutput, ExecutionError> {
    check_cancel(cancel, lifetime)?;
    let exclusions = validate_request(&request)?;
    let regex = compile_regex(&request)?;
    let folded_query =
        (!request.regex && request.case_insensitive).then(|| request.query.to_lowercase());
    let simd_literal = !request.regex
        && !request.case_insensitive
        && !matches!(request.kind, SearchKind::Declarations);
    let root = resolve_path(profile, &request.path, false)?;
    let base = if root.is_dir() {
        root.clone()
    } else {
        root.parent()
            .ok_or_else(|| ExecutionError::Denied("search root has no parent".into()))?
            .to_path_buf()
    };
    let results = Results {
        backend: "builtin",
        matching: matching_label(&request.kind, regex.is_some()),
        matches: Vec::new(),
        truncated: false,
        stop_reason: None,
        skipped_files: 0,
    };
    let walk = walker(&root, &base, &exclusions).build();
    let mut search = Search {
        profile,
        request: &request,
        cancel,
        lifetime,
        deadline,
        base,
        exclusions,
        regex,
        folded_query,
        simd_literal,
        results,
        entries: 0,
        bytes_read: 0,
        output_size: 0,
    };
    for entry in walk {
        if matches!(search.visit(entry)?, Flow::Stop) {
            break;
        }
        if search.results.matches.len() == request.limit {
            search.stop("result_limit");
            break;
        }
    }
    check_cancel(cancel, lifetime)?;
    let mut results = search.results;
    results.truncated = results.stop_reason.is_some();
    Ok(ExecutionOutput {
        stdout: serde_json::to_string(&results)
            .map_err(|error| ExecutionError::Failed(error.to_string()))?,
        stderr: String::new(),
        exit_code: 0,
        truncated: results.truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(query: &str) -> Request {
        Request {
            path: ".".into(),
            query: query.into(),
            kind: SearchKind::Text,
            limit: 100,
            exclude: Vec::new(),
            regex: false,
            case_insensitive: false,
        }
    }

    #[test]
    fn regex_preview_is_bounded_and_centered_on_the_match() {
        let line = format!("{}needle{}", "x".repeat(5_000), "y".repeat(5_000));
        let preview = bounded_preview(&line, 5_000, 5_006);
        assert!(preview.contains("needle"));
        assert!(preview.starts_with('…'));
        assert!(preview.ends_with('…'));
        assert!(preview.len() <= MATCH_PREVIEW_LIMIT + 8);
    }

    #[test]
    fn an_expired_deadline_stops_before_scanning() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("file"), "needle").unwrap();
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        let output = run_until(
            &profile,
            request("needle"),
            &CancellationToken::new(),
            &CancellationToken::new(),
            Instant::now(),
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
        assert_eq!(value["stop_reason"], "time_limit");
        assert!(output.truncated);
    }

    fn run_search(root: &Path, kind: SearchKind, query: &str) -> serde_json::Value {
        let mut operation = request(query);
        operation.kind = kind;
        let profile = ExecutionProfile {
            workspace: root.into(),
            ..Default::default()
        };
        let output = run_until(
            &profile,
            operation,
            &CancellationToken::new(),
            &CancellationToken::new(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        serde_json::from_str(&output.stdout).unwrap()
    }

    fn stamp(second: u64, length: u64) -> FileStamp {
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(second);
        FileStamp {
            modified: time,
            #[cfg(unix)]
            ctime: second as i64,
            #[cfg(unix)]
            ctime_nsec: 0,
            length,
        }
    }

    #[test]
    fn cached_content_is_reused_until_the_file_changes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        fs::write(&path, "first needle\n").unwrap();

        let first = cached_text(&path).unwrap();
        let second = cached_text(&path).unwrap();
        assert!(Arc::ptr_eq(&first, &second));

        let found = run_search(root.path(), SearchKind::Text, "first");
        assert_eq!(found["matches"][0]["line"], 1);

        fs::write(&path, "second needle\n").unwrap();
        let changed = cached_text(&path).unwrap();
        assert!(!Arc::ptr_eq(&second, &changed));
        assert_eq!(&*changed, "second needle\n");

        let stale = run_search(root.path(), SearchKind::Text, "first");
        assert!(stale["matches"].as_array().unwrap().is_empty());
        let fresh = run_search(root.path(), SearchKind::Text, "second");
        assert_eq!(fresh["matches"][0]["line"], 1);
    }

    #[cfg(unix)]
    #[test]
    fn same_length_write_with_restored_mtime_is_not_stale() {
        use std::fs::FileTimes;

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        fs::write(&path, "first needle\n").unwrap();

        let first = cached_text(&path).unwrap();
        assert_eq!(&*first, "first needle\n");
        let modified = fs::metadata(&path).unwrap().modified().unwrap();

        fs::write(&path, "other needle\n").unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), 13);
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(FileTimes::new().set_modified(modified))
            .unwrap();
        drop(file);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);

        let second = cached_text(&path).unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(&*second, "other needle\n");

        let stale = run_search(root.path(), SearchKind::Text, "first");
        assert!(stale["matches"].as_array().unwrap().is_empty());
        let fresh = run_search(root.path(), SearchKind::Text, "other");
        assert_eq!(fresh["matches"][0]["line"], 1);
    }

    #[test]
    fn deleted_cached_files_are_not_returned() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        fs::write(&path, "needle\n").unwrap();
        assert!(cached_text(&path).is_some());

        fs::remove_file(&path).unwrap();
        assert!(cached_text(&path).is_none());
        let found = run_search(root.path(), SearchKind::Text, "needle");
        assert!(found["matches"].as_array().unwrap().is_empty());
    }

    #[test]
    fn cache_entries_older_than_the_ttl_are_misses() {
        let mut cache = ContentCache::new(64, 4);
        cache.insert(PathBuf::from("a"), stamp(1, 4), Arc::from("aaaa"));
        assert_eq!(cache.stats(), (1, 4));

        let expired = Instant::now() + CACHE_TTL + Duration::from_secs(1);
        assert!(cache.get_at(Path::new("a"), stamp(1, 4), expired).is_none());
        assert_eq!(cache.stats(), (0, 0));

        cache.insert(PathBuf::from("b"), stamp(2, 4), Arc::from("bbbb"));
        assert!(cache.get(Path::new("b"), stamp(2, 4)).is_some());
    }

    #[test]
    fn cache_evicts_least_recently_used_entries_and_stays_bounded() {
        let mut cache = ContentCache::new(8, 2);
        cache.insert(PathBuf::from("a"), stamp(1, 4), Arc::from("aaaa"));
        cache.insert(PathBuf::from("b"), stamp(2, 4), Arc::from("bbbb"));
        assert!(cache.get(Path::new("a"), stamp(1, 4)).is_some());

        cache.insert(PathBuf::from("c"), stamp(3, 4), Arc::from("cccc"));
        assert!(cache.get(Path::new("b"), stamp(2, 4)).is_none());
        assert!(cache.get(Path::new("a"), stamp(1, 4)).is_some());
        assert!(cache.get(Path::new("c"), stamp(3, 4)).is_some());
        assert_eq!(cache.stats(), (2, 8));

        cache.insert(PathBuf::from("d"), stamp(4, 1), Arc::from("d"));
        cache.insert(PathBuf::from("e"), stamp(5, 1), Arc::from("e"));
        let (entries, bytes) = cache.stats();
        assert!(entries <= 2);
        assert!(bytes <= 8);
    }

    #[test]
    fn case_sensitive_literal_search_matches_unicode_on_valid_boundaries() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("café.txt"),
            "préfixe café 🙂 suffixe\nno match here\ncafé encore\n",
        )
        .unwrap();

        let found = run_search(root.path(), SearchKind::Text, "café");
        assert_eq!(found["matching"], "literal_substring");
        let matches = found["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0]["line"], 1);
        assert_eq!(matches[0]["text"], "préfixe café 🙂 suffixe");
        assert_eq!(matches[1]["line"], 3);
        assert_eq!(matches[1]["text"], "café encore");

        let files = run_search(root.path(), SearchKind::Files, "café");
        assert_eq!(files["matches"][0]["path"], "café.txt");

        let line = format!("{}café{}", "é".repeat(600), "é".repeat(600));
        let (start, end) = find_match(&line, None, "café", None, true).unwrap();
        assert!(line.is_char_boundary(start) && line.is_char_boundary(end));
        assert_eq!(&line[start..end], "café");
        let preview = bounded_preview(&line, start, end);
        assert!(preview.contains("café"));
        assert!(preview.starts_with('…'));
        assert!(preview.ends_with('…'));
    }
}

#[cfg(test)]
mod deny_tests {
    //! PERM-02: a denied file is skipped, so its text never reaches a result.
    use super::*;
    use crate::deny_paths::DenyPaths;

    fn profile(root: &Path, home: &Path) -> ExecutionProfile {
        ExecutionProfile {
            workspace: root.into(),
            host_paths: true,
            deny_paths: DenyPaths::default(),
            deny_home: Some(home.into()),
            ..Default::default()
        }
    }

    fn search(profile: &ExecutionProfile, path: &str, query: &str) -> serde_json::Value {
        let output = run_until(
            profile,
            Request {
                path: path.into(),
                query: query.into(),
                kind: SearchKind::Text,
                limit: 50,
                exclude: Vec::new(),
                regex: false,
                case_insensitive: false,
            },
            &CancellationToken::new(),
            &CancellationToken::new(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        serde_json::from_str(&output.stdout).unwrap()
    }

    #[test]
    fn e2_a_denied_file_inside_the_searched_directory_is_skipped() {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("open.txt"), "needle here\n").unwrap();
        std::fs::write(root.path().join(".env"), "needle secret\n").unwrap();
        let value = search(&profile(root.path(), home.path()), ".", "needle");
        let matches = value["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 1, "{value}");
        assert_eq!(matches[0]["path"], "open.txt");
        assert!(value["skipped_files"].as_u64().unwrap() >= 1);
    }

    #[test]
    fn e3_a_walk_over_the_home_never_returns_a_line_from_ssh_or_auth() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".ssh")).unwrap();
        std::fs::create_dir_all(home.path().join(".spore/auth")).unwrap();
        std::fs::write(home.path().join(".ssh/id_rsa"), "needle private\n").unwrap();
        std::fs::write(home.path().join(".spore/auth/auth.json"), "needle token\n").unwrap();
        std::fs::write(home.path().join(".spore/config.yml"), "needle config\n").unwrap();
        let value = search(
            &profile(home.path(), home.path()),
            &home.path().to_string_lossy(),
            "needle",
        );
        let text = serde_json::to_string(&value).unwrap();
        assert!(text.contains(".spore/config.yml"), "{text}");
        assert!(!text.contains("id_rsa"), "{text}");
        assert!(!text.contains("auth.json"), "{text}");
        assert!(!text.contains("needle private"), "{text}");
        assert!(!text.contains("needle token"), "{text}");
    }

    #[test]
    fn a_denied_search_root_is_refused_before_the_walk() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".ssh")).unwrap();
        let error = run_until(
            &profile(workspace.path(), home.path()),
            Request {
                path: home.path().join(".ssh").to_string_lossy().into_owned(),
                query: "x".into(),
                kind: SearchKind::Text,
                limit: 5,
                exclude: Vec::new(),
                regex: false,
                case_insensitive: false,
            },
            &CancellationToken::new(),
            &CancellationToken::new(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(
            format!("{error:?}").contains("permanently denied"),
            "{error:?}"
        );
    }

    #[test]
    fn a_file_listing_does_not_name_a_denied_file() {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("open.txt"), "x").unwrap();
        std::fs::write(root.path().join(".env"), "x").unwrap();
        let output = run_until(
            &profile(root.path(), home.path()),
            Request {
                path: ".".into(),
                query: String::new(),
                kind: SearchKind::Files,
                limit: 50,
                exclude: Vec::new(),
                regex: false,
                case_insensitive: false,
            },
            &CancellationToken::new(),
            &CancellationToken::new(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        assert!(output.stdout.contains("open.txt"));
        assert!(!output.stdout.contains(".env"));
    }
}
