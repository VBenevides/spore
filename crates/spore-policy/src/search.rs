//! Bounded, in-process search. No shell or project command is executed.
use crate::{ExecutionError, ExecutionOutput, ExecutionProfile, SearchKind, resolve_path};
use globset::{GlobBuilder, GlobMatcher};
use ignore::WalkBuilder;
use memchr::memmem;
use regex::RegexBuilder;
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
const OUTPUT_LIMIT: usize = 50 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_PATTERNS: usize = 16;
const MAX_GLOB_PATTERNS: usize = 64;
const MAX_CONTEXT_LINES: usize = 20;
const REGEX_SIZE_LIMIT: usize = 1024 * 1024;
const REGEX_DFA_SIZE_LIMIT: usize = 1024 * 1024;
const MATCH_PREVIEW_LIMIT: usize = 500;
const CACHE_FILE_LIMIT: usize = 512 * 1024;
const CACHE_BYTE_LIMIT: usize = 64 * 1024 * 1024;
const CACHE_ENTRY_LIMIT: usize = 4_096;
const CACHE_TTL: Duration = Duration::from_secs(600);

pub(crate) struct Request {
    pub path: String,
    pub queries: Vec<String>,
    pub kind: SearchKind,
    pub limit: usize,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub regex: bool,
    pub case_insensitive: bool,
    pub context: usize,
    pub files_only: bool,
}

#[derive(Serialize)]
struct ContextLine {
    line: usize,
    text: String,
}

#[derive(Serialize)]
struct Match {
    path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    context: Vec<ContextLine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    range: Option<[usize; 2]>,
}

#[derive(Serialize)]
struct Results {
    backend: &'static str,
    matching: &'static str,
    outcome: &'static str,
    matches: Vec<Match>,
    truncated: bool,
    stop_reason: Option<&'static str>,
    skipped_files: usize,
    skipped_denied: usize,
    skipped_unreadable: usize,
    skipped_binary: usize,
    skipped_symlinks: usize,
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
    file.take((CACHE_FILE_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > CACHE_FILE_LIMIT || bytes.contains(&0) {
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
            crate::counters::cache_hit();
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

fn excluded_hard(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(component, Component::Normal(name)
            if [".git", ".agent-work", "target", "node_modules"].iter().any(|ignored| name == *ignored))
    })
}

#[derive(Clone)]
struct PathPattern {
    value: String,
    prefix: PathBuf,
    matcher: Option<GlobMatcher>,
    glob: bool,
}

impl PathPattern {
    fn compile(value: &str, kind: &str) -> Result<Self, ExecutionError> {
        let path = Path::new(value);
        if value.is_empty()
            || value.len() > 1024
            || value.contains(['\n', '\r', '\0'])
            || !path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(ExecutionError::Denied(format!(
                "{kind} must be relative path patterns"
            )));
        }
        let glob = value.contains(['*', '?', '[', ']', '{', '}']);
        let matcher = if glob {
            Some(
                GlobBuilder::new(value)
                    .literal_separator(true)
                    .build()
                    .map_err(|_| ExecutionError::Denied("invalid search glob".into()))?
                    .compile_matcher(),
            )
        } else {
            None
        };
        Ok(Self {
            value: value.to_owned(),
            prefix: path.to_path_buf(),
            matcher,
            glob,
        })
    }

    fn matches(&self, relative: &Path) -> bool {
        if !self.glob {
            return relative.starts_with(&self.prefix);
        }
        let Some(matcher) = self.matcher.as_ref() else {
            return false;
        };
        let text = relative.to_string_lossy().replace('\\', "/");
        if matcher.is_match(&text) {
            return true;
        }
        if !self.value.contains('/')
            && let Some(name) = relative.file_name()
        {
            return matcher.is_match(name.to_string_lossy().as_ref());
        }
        false
    }
}

#[derive(Clone, Default)]
struct Filters {
    include: Vec<PathPattern>,
    exclude: Vec<PathPattern>,
}

impl Filters {
    fn compile(request: &Request) -> Result<Self, ExecutionError> {
        if request.include.len() > MAX_GLOB_PATTERNS || request.exclude.len() > MAX_GLOB_PATTERNS {
            return Err(ExecutionError::Denied(
                "search accepts at most 64 include and exclude patterns".into(),
            ));
        }
        Ok(Self {
            include: request
                .include
                .iter()
                .map(|value| PathPattern::compile(value, "search includes"))
                .collect::<Result<_, _>>()?,
            exclude: request
                .exclude
                .iter()
                .map(|value| PathPattern::compile(value, "search exclusions"))
                .collect::<Result<_, _>>()?,
        })
    }

    fn is_excluded(&self, path: &Path) -> bool {
        excluded_hard(path) || self.exclude.iter().any(|pattern| pattern.matches(path))
    }

    fn is_included(&self, path: &Path) -> bool {
        self.include.is_empty() || self.include.iter().any(|pattern| pattern.matches(path))
    }
}

#[cfg(test)]
fn find_match(
    haystack: &str,
    regex: Option<&regex::Regex>,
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

fn bounded_preview(line: &str, _start: usize, _end: usize) -> String {
    match line.char_indices().nth(MATCH_PREVIEW_LIMIT) {
        Some((end, _)) => format!("{}... [truncated]", &line[..end]),
        None => line.into(),
    }
}

fn walker(root: &Path, base: &Path, filters: &Filters) -> WalkBuilder {
    let base = base.to_path_buf();
    let filters = filters.clone();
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
                .is_ok_and(|relative| !filters.is_excluded(relative))
        });
    builder
}

pub(crate) fn run(
    profile: &ExecutionProfile,
    request: Request,
    cancel: &CancellationToken,
    lifetime: &CancellationToken,
) -> Result<ExecutionOutput, ExecutionError> {
    run_until(profile, request, cancel, lifetime, None)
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
}

fn validate_request(request: &Request) -> Result<Filters, ExecutionError> {
    if request.limit == 0 || request.queries.is_empty() || request.queries.len() > MAX_PATTERNS {
        return Err(ExecutionError::Denied(
            "invalid search query, limit, or exclusions".into(),
        ));
    }
    if request.context > MAX_CONTEXT_LINES {
        return Err(ExecutionError::Denied(format!(
            "search context must be between 0 and {MAX_CONTEXT_LINES}"
        )));
    }
    let legacy_listing = matches!(request.kind, SearchKind::Files)
        && request.queries.len() == 1
        && request.queries[0].is_empty();
    for query in &request.queries {
        if query.is_empty() && !legacy_listing {
            return Err(ExecutionError::Denied(
                "search patterns must not be empty".into(),
            ));
        }
        if query.len() > 1024 || query.contains(['\n', '\r', '\0']) {
            return Err(ExecutionError::Denied(
                "invalid search query, limit, or exclusions".into(),
            ));
        }
    }
    Filters::compile(request)
}

fn compile_regexes(request: &Request) -> Result<Option<Vec<regex::Regex>>, ExecutionError> {
    if !request.regex {
        return Ok(None);
    }
    let mut regexes = Vec::with_capacity(request.queries.len());
    for query in &request.queries {
        let mut builder = RegexBuilder::new(query);
        builder
            .size_limit(REGEX_SIZE_LIMIT)
            .dfa_size_limit(REGEX_DFA_SIZE_LIMIT)
            .case_insensitive(request.case_insensitive);
        regexes.push(
            builder
                .build()
                .map_err(|_| ExecutionError::Denied("invalid search regex".into()))?,
        );
    }
    Ok(Some(regexes))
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

/// Check an entry reached by a no-follow walk from a canonical root without
/// canonicalizing the path again. This keeps the same hard-deny and root
/// boundary checks while saving one path resolution per entry.
fn check_entry_path(profile: &ExecutionProfile, path: &Path) -> Result<(), ExecutionError> {
    crate::direct::deny_resolved(profile, path, false)?;
    crate::direct::check_private_capture(profile, path, false)?;
    if profile.host_paths {
        return Ok(());
    }
    let permitted = path.starts_with(&profile.workspace)
        || profile
            .read_only_roots
            .iter()
            .any(|root| path.starts_with(root));
    if permitted {
        Ok(())
    } else {
        Err(ExecutionError::Denied(
            "path is outside the permitted tool roots".into(),
        ))
    }
}

fn pattern_prefix(pattern: &str) -> Vec<usize> {
    let bytes = pattern.as_bytes();
    let mut prefix = vec![0; bytes.len()];
    let mut matched = 0;
    for index in 1..bytes.len() {
        while matched > 0 && bytes[index] != bytes[matched] {
            matched = prefix[matched - 1];
        }
        if bytes[index] == bytes[matched] {
            matched += 1;
        }
        prefix[index] = matched;
    }
    prefix
}

fn push_folded_byte(byte: u8, needle: &[u8], prefix: &[usize], matched: &mut usize) -> bool {
    while *matched > 0 && needle[*matched] != byte {
        *matched = prefix[*matched - 1];
    }
    if needle[*matched] == byte {
        *matched += 1;
        if *matched == needle.len() {
            return true;
        }
    }
    false
}

fn folded_contains(text: &str, folded: &str, prefix: &[usize]) -> bool {
    let needle = folded.as_bytes();
    let bytes = text.as_bytes();
    let mut matched = 0usize;
    if text.is_ascii() {
        for &byte in bytes {
            if push_folded_byte(byte.to_ascii_lowercase(), needle, prefix, &mut matched) {
                return true;
            }
        }
        return false;
    }
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] < 0x80 {
            if push_folded_byte(
                bytes[index].to_ascii_lowercase(),
                needle,
                prefix,
                &mut matched,
            ) {
                return true;
            }
            index += 1;
            continue;
        }
        let character = text[index..].chars().next().unwrap();
        for lower in character.to_lowercase() {
            let mut buffer = [0u8; 4];
            for &byte in lower.encode_utf8(&mut buffer).as_bytes() {
                if push_folded_byte(byte, needle, prefix, &mut matched) {
                    return true;
                }
            }
        }
        index += character.len_utf8();
    }
    false
}

/// State of one search walk.
struct Search<'a> {
    profile: &'a ExecutionProfile,
    request: &'a Request,
    cancel: &'a CancellationToken,
    lifetime: &'a CancellationToken,
    deadline: Option<Instant>,
    base: PathBuf,
    filters: Filters,
    regexes: Option<Vec<regex::Regex>>,
    folded: Vec<(String, Vec<usize>)>,
    simd_literal: bool,
    results: Results,
    entries: usize,
    output_size: usize,
}

impl Search<'_> {
    fn stop(&mut self, reason: &'static str) -> Flow {
        self.results.stop_reason = Some(reason);
        Flow::Stop
    }

    fn timed_out(&mut self) -> Option<Flow> {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
            .then(|| self.stop("time_limit"))
    }

    fn find(&mut self, text: &str) -> Option<(usize, usize)> {
        if let Some(regexes) = self.regexes.as_ref() {
            for regex in regexes {
                if let Some(found) = regex.find(text) {
                    return Some((found.start(), found.end()));
                }
            }
            return None;
        }
        if !self.request.regex && self.request.case_insensitive {
            for (folded, prefix) in &self.folded {
                if folded.is_empty() {
                    return Some((0, 0));
                }
                if folded_contains(text, folded, prefix) {
                    return Some((0, 0));
                }
            }
            return None;
        }
        if self.simd_literal {
            for query in &self.request.queries {
                if let Some(found) = memmem_find(text, query) {
                    return Some(found);
                }
            }
            return None;
        }
        for query in &self.request.queries {
            if let Some(start) = text.find(query.as_str()) {
                return Some((start, start + query.len()));
            }
        }
        None
    }

    fn push_result(&mut self, result: Match) -> Result<Option<Flow>, ExecutionError> {
        let size = serde_json::to_vec(&result)
            .map_err(|error| ExecutionError::Failed(error.to_string()))?
            .len();
        if self.output_size + size > OUTPUT_LIMIT {
            return Ok(Some(self.stop("output_limit")));
        }
        self.output_size += size;
        self.results.matches.push(result);
        if self.results.matches.len() == self.request.limit {
            return Ok(Some(self.stop("result_limit")));
        }
        Ok(None)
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
        if self.filters.is_excluded(relative) {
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
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(_) => {
                self.results.skipped_files += 1;
                self.results.skipped_unreadable += 1;
                return Ok(Flow::Next);
            }
        };
        if metadata.file_type().is_symlink() {
            self.results.skipped_files += 1;
            self.results.skipped_symlinks += 1;
            return Ok(Flow::Next);
        }
        // Reapply the backend path boundary to each entry, not just the requested root.
        // The walk never follows links and starts at a canonical root, so the
        // entry path is already lexical. A hard-denied entry is skipped, so one
        // secret file does not end the walk and its text never reaches the results.
        if path.to_str().is_none() {
            return Err(ExecutionError::Denied("search path is not UTF-8".into()));
        }
        match check_entry_path(self.profile, path) {
            Ok(()) => {}
            Err(ExecutionError::Denied(reason))
                if reason.starts_with("path is permanently denied") =>
            {
                self.results.skipped_files += 1;
                self.results.skipped_denied += 1;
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
        if !self.filters.is_included(relative) {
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
        let children = match fs::read_dir(path) {
            Ok(children) => children,
            Err(_) => {
                self.results.skipped_files += 1;
                self.results.skipped_unreadable += 1;
                return Ok(Flow::Next);
            }
        };
        for child in children {
            check_cancel(self.cancel, self.lifetime)?;
            if let Some(flow) = self.timed_out() {
                return Ok(flow);
            }
            match child {
                Ok(_) => {}
                Err(_) => {
                    self.results.skipped_files += 1;
                    self.results.skipped_unreadable += 1;
                    continue;
                }
            }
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
            context: Vec::new(),
            range: None,
        };
        Ok(self.push_result(result)?.unwrap_or(Flow::Next))
    }

    /// Read a regular UTF-8 file, using the bounded cache when possible.
    /// File size does not limit search. Cancellation remains active during reads.
    fn load(&mut self, path: &Path, size: u64) -> Result<Loaded, ExecutionError> {
        if let Some(text) = cached_text(path) {
            return Ok(Loaded::Text(text));
        }
        let mut file = match open_search_file(path) {
            Ok(file) => file,
            Err(_) => {
                self.results.skipped_files += 1;
                self.results.skipped_unreadable += 1;
                return Ok(Loaded::Skip);
            }
        };
        let metadata = match file.metadata() {
            Ok(metadata) => metadata,
            Err(_) => {
                self.results.skipped_files += 1;
                self.results.skipped_unreadable += 1;
                return Ok(Loaded::Skip);
            }
        };
        if !metadata.is_file() {
            self.results.skipped_files += 1;
            return Ok(Loaded::Skip);
        }
        let mut bytes = Vec::with_capacity(size.min(64 * 1024) as usize);
        let mut buffer = [0u8; 64 * 1024];
        loop {
            check_cancel(self.cancel, self.lifetime)?;
            let count = match file.read(&mut buffer) {
                Ok(count) => count,
                Err(_) => {
                    self.results.skipped_files += 1;
                    self.results.skipped_unreadable += 1;
                    return Ok(Loaded::Skip);
                }
            };
            if count == 0 {
                break;
            }
            if buffer[..count].contains(&0) {
                self.results.skipped_files += 1;
                self.results.skipped_binary += 1;
                return Ok(Loaded::Skip);
            }
            bytes.extend_from_slice(&buffer[..count]);
        }
        if bytes.contains(&0) {
            self.results.skipped_files += 1;
            self.results.skipped_binary += 1;
            return Ok(Loaded::Skip);
        }
        match String::from_utf8(bytes) {
            Ok(text) => Ok(Loaded::Text(Arc::from(text))),
            Err(_) => {
                self.results.skipped_files += 1;
                self.results.skipped_binary += 1;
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
        match self.load(path, metadata.len())? {
            Loaded::Text(text) => self.search_lines(&text, relative),
            Loaded::Skip => Ok(Flow::Next),
        }
    }

    fn search_lines(&mut self, text: &str, relative: &Path) -> Result<Flow, ExecutionError> {
        if self.request.files_only {
            for line in text.lines() {
                check_cancel(self.cancel, self.lifetime)?;
                if let Some(flow) = self.timed_out() {
                    return Ok(flow);
                }
                if self.find(line).is_none() {
                    continue;
                }
                if matches!(self.request.kind, SearchKind::Declarations) && !declaration(line) {
                    continue;
                }
                let result = Match {
                    path: relative.into(),
                    line: None,
                    text: None,
                    context: Vec::new(),
                    range: None,
                };
                return Ok(self.push_result(result)?.unwrap_or(Flow::Next));
            }
            return Ok(Flow::Next);
        }
        if self.request.context > 0 {
            let lines = text.lines().collect::<Vec<_>>();
            for (index, line) in lines.iter().copied().enumerate() {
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
                let first = index.saturating_sub(self.request.context);
                let last = (index + self.request.context + 1).min(lines.len());
                let mut context = Vec::new();
                for (context_index, context_line) in
                    lines.iter().copied().enumerate().take(last).skip(first)
                {
                    if context_index == index {
                        continue;
                    }
                    context.push(ContextLine {
                        line: context_index + 1,
                        text: bounded_preview(context_line, 0, 0),
                    });
                }
                let result = Match {
                    path: relative.into(),
                    line: Some(index + 1),
                    text: Some(bounded_preview(line, start, end)),
                    context,
                    range: Some([first + 1, last]),
                };
                if let Some(flow) = self.push_result(result)? {
                    return Ok(flow);
                }
            }
            return Ok(Flow::Next);
        }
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
                text: Some(bounded_preview(line, start, end)),
                context: Vec::new(),
                range: None,
            };
            if let Some(flow) = self.push_result(result)? {
                return Ok(flow);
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
    deadline: impl Into<Option<Instant>>,
) -> Result<ExecutionOutput, ExecutionError> {
    check_cancel(cancel, lifetime)?;
    let filters = validate_request(&request)?;
    let regexes = compile_regexes(&request)?;
    let folded = if !request.regex && request.case_insensitive {
        request
            .queries
            .iter()
            .map(|query| {
                let folded = query.to_lowercase();
                let prefix = pattern_prefix(&folded);
                (folded, prefix)
            })
            .collect()
    } else {
        Vec::new()
    };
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
        matching: matching_label(&request.kind, regexes.is_some()),
        outcome: "no_match",
        matches: Vec::new(),
        truncated: false,
        stop_reason: None,
        skipped_files: 0,
        skipped_denied: 0,
        skipped_unreadable: 0,
        skipped_binary: 0,
        skipped_symlinks: 0,
    };
    let walk = walker(&root, &base, &filters).build();
    let mut search = Search {
        profile,
        request: &request,
        cancel,
        lifetime,
        deadline: deadline.into(),
        base,
        filters,
        regexes,
        folded,
        simd_literal,
        results,
        entries: 0,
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
    let mut stdout = serde_json::to_string(&results)
        .map_err(|error| ExecutionError::Failed(error.to_string()))?;
    while stdout.len() > OUTPUT_LIMIT && !results.matches.is_empty() {
        results.matches.pop();
        results.truncated = true;
        results.stop_reason = Some("output_limit");
        stdout = serde_json::to_string(&results)
            .map_err(|error| ExecutionError::Failed(error.to_string()))?;
    }
    results.outcome = if results.matches.is_empty() {
        if results.stop_reason.is_some() {
            "limited"
        } else {
            "no_match"
        }
    } else {
        "matches"
    };
    stdout = serde_json::to_string(&results)
        .map_err(|error| ExecutionError::Failed(error.to_string()))?;
    Ok(ExecutionOutput {
        stdout,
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
            queries: vec![query.into()],
            kind: SearchKind::Text,
            limit: 100,
            include: Vec::new(),
            exclude: Vec::new(),
            regex: false,
            case_insensitive: false,
            context: 0,
            files_only: false,
        }
    }

    #[test]
    fn match_preview_keeps_the_first_500_characters_like_pi() {
        let line = format!("{}needle", "β".repeat(5_000));
        let preview = bounded_preview(&line, 10_000, 10_006);
        assert_eq!(preview, format!("{}... [truncated]", "β".repeat(500)));
        assert!(!preview.contains("needle"));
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
        assert_eq!(preview, format!("{}... [truncated]", "é".repeat(500)));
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
                queries: vec![query.into()],
                kind: SearchKind::Text,
                limit: 50,
                include: Vec::new(),
                exclude: Vec::new(),
                regex: false,
                case_insensitive: false,
                context: 0,
                files_only: false,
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
                queries: vec!["x".into()],
                kind: SearchKind::Text,
                limit: 5,
                include: Vec::new(),
                exclude: Vec::new(),
                regex: false,
                case_insensitive: false,
                context: 0,
                files_only: false,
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
                queries: vec![String::new()],
                kind: SearchKind::Files,
                limit: 50,
                include: Vec::new(),
                exclude: Vec::new(),
                regex: false,
                case_insensitive: false,
                context: 0,
                files_only: false,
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
