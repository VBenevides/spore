//! Hard path denial. A match returns a fixed denial in every approval mode.
//!
//! The guard yields to the approval mode: `off` allows everything and `lax` or
//! `strict` turn a denial into a prompt. This list does not. It is checked
//! before the approval mode, so one "allow once" never opens a denied path.

use crate::file_stamp::{FileStamp, PathState};
use globset::{GlobBuilder, GlobMatcher};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Upper bound on rows in one list. Matches the limit of `read_only_roots`.
pub const MAX_ROWS: usize = 32;
/// Upper bound on the length of one pattern, in bytes.
pub const MAX_PATTERN_BYTES: usize = 256;

/// Paths the agent may not read, write, list, or search.
pub const DEFAULT_DENY_READ: &[&str] = &[
    "~/.ssh/**",
    "~/.aws/**",
    "~/.gnupg/**",
    "~/.kube/**",
    "~/.docker/config.json",
    "~/.config/gcloud/**",
    "~/.azure/**",
    "~/.config/gh/**",
    "~/.config/op/**",
    "~/.password-store/**",
    "~/.spore/auth/**",
    "~/.spore/auth.json",
    "~/.spore/auth.lock",
    "~/.local/share/spore/auth/**",
    "~/.local/share/spore/auth.json",
    "~/.netrc",
    "~/.git-credentials",
    "~/.pypirc",
    "~/.npmrc",
    "~/.cargo/credentials",
    "~/.cargo/credentials.toml",
    "**/.env",
    "**/.env.*",
    "**/*.pem",
    "**/id_rsa*",
    "**/id_ed25519*",
];

/// Paths the agent may read and may not change.
pub const DEFAULT_DENY_WRITE: &[&str] = &[
    "~/.spore/approval-grants.json",
    "~/.spore/approval-policy.json",
    "~/.spore/approval-profile.jsonl",
    "~/.spore/path-permissions.json",
    "~/.local/share/spore/path-permissions.json",
];

/// Rows relative to the state directory that always apply to the active state
/// directory, whatever its location. They hold the account store and the lists.
pub const STATE_DENY_READ: &[&str] = &["auth/**", "auth.json", "auth.lock", "agents/**"];
pub const STATE_DENY_WRITE: &[&str] = &[
    "approval-grants.json",
    "approval-policy.json",
    "approval-profile.jsonl",
    "path-permissions.json",
];

/// Paths that stay reachable although a `deny_read` pattern matches them.
pub const DEFAULT_ALLOW_EXCEPTIONS: &[&str] = &["**/.env.example", "**/.env.sample"];

pub use crate::guard::Access;

/// The four lists. Serialized form of `path-permissions.json`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DenyPaths {
    pub deny_read: Vec<String>,
    pub deny_write: Vec<String>,
    pub allow_exceptions: Vec<String>,
    /// Extra writable project roots. They are stored with the other lists so
    /// the agent cannot edit any of them through a configuration file.
    pub writable_roots: Vec<String>,
}

impl Default for DenyPaths {
    fn default() -> Self {
        Self {
            deny_read: owned(DEFAULT_DENY_READ),
            deny_write: owned(DEFAULT_DENY_WRITE),
            allow_exceptions: owned(DEFAULT_ALLOW_EXCEPTIONS),
            writable_roots: Vec::new(),
        }
    }
}

fn owned(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

impl DenyPaths {
    /// An empty policy: no hard denial. Only an explicit user choice produces it.
    pub fn empty() -> Self {
        Self {
            deny_read: Vec::new(),
            deny_write: Vec::new(),
            allow_exceptions: Vec::new(),
            writable_roots: Vec::new(),
        }
    }

    /// Check every row before the lists are used.
    pub fn validate(&self) -> Result<(), String> {
        for (label, rows) in [
            ("deny_read", &self.deny_read),
            ("deny_write", &self.deny_write),
            ("allow_exceptions", &self.allow_exceptions),
        ] {
            validate_rows(label, rows)?;
        }
        Ok(())
    }
}

/// Reject an empty row, an oversized row, an invalid glob, and a long list.
pub fn validate_rows(label: &str, rows: &[String]) -> Result<(), String> {
    if rows.len() > MAX_ROWS {
        return Err(format!(
            "{label} has {} rows; the maximum is {MAX_ROWS}",
            rows.len()
        ));
    }
    for (index, row) in rows.iter().enumerate() {
        validate_row(label, index, row)?;
    }
    Ok(())
}

fn validate_row(label: &str, index: usize, row: &str) -> Result<(), String> {
    if row.trim().is_empty() {
        return Err(format!("{label}[{index}] is empty"));
    }
    if row.len() > MAX_PATTERN_BYTES {
        return Err(format!(
            "{label}[{index}] is {} bytes; patterns are limited to {MAX_PATTERN_BYTES}",
            row.len()
        ));
    }
    if row.contains('\0') {
        return Err(format!("{label}[{index}] contains a NUL byte"));
    }
    GlobBuilder::new(row)
        .literal_separator(true)
        .build()
        .map_err(|error| format!("{label}[{index}] is invalid: {error}"))?;
    Ok(())
}

struct Rule {
    pattern: String,
    matcher: GlobMatcher,
    /// Matches the directory itself for a `base/**` pattern.
    base: Option<Base>,
}

/// The directory of a `base/**` pattern. A base without glob characters is a
/// plain string, so it needs no compiled matcher and keeps far less memory.
enum Base {
    Literal(String),
    Glob(GlobMatcher),
}

impl Rule {
    fn is_match(&self, value: &str) -> bool {
        self.matcher.is_match(value)
            || self.base.as_ref().is_some_and(|base| match base {
                Base::Literal(text) => text == value,
                Base::Glob(matcher) => matcher.is_match(value),
            })
    }
}

/// The compiled lists. Patterns that start with `~/` expand to the home directory.
pub struct DenyMatcher {
    deny_read: Vec<Rule>,
    deny_write: Vec<Rule>,
    allow_exceptions: Vec<Rule>,
}

/// The verdict for one path and one access.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Verdict {
    Allowed,
    Denied { list: &'static str, rule: String },
}

impl DenyMatcher {
    /// Compile the lists against one home directory.
    pub fn new(paths: &DenyPaths, home: &Path) -> Result<Self, String> {
        paths.validate()?;
        Ok(Self {
            deny_read: compile("deny_read", &paths.deny_read, home)?,
            deny_write: compile("deny_write", &paths.deny_write, home)?,
            allow_exceptions: compile("allow_exceptions", &paths.allow_exceptions, home)?,
        })
    }

    /// Decide one resolved path. `path` must already be absolute and resolved.
    pub fn check(&self, path: &Path, access: Access) -> Verdict {
        let variants = variants(path);
        // `deny_write` applies to a write only. An exception never opens it.
        if access == Access::Write
            && let Some(rule) = first_match(&self.deny_write, &variants)
        {
            return Verdict::Denied {
                list: "deny_write",
                rule: rule.to_owned(),
            };
        }
        if let Some(rule) = first_match(&self.deny_read, &variants) {
            if first_match(&self.allow_exceptions, &variants).is_some() {
                return Verdict::Allowed;
            }
            return Verdict::Denied {
                list: "deny_read",
                rule: rule.to_owned(),
            };
        }
        Verdict::Allowed
    }

    /// True when a path is inside or equal to a `deny_read` match, or when a
    /// literal prefix of the path could still reach one. Used for an uncertain
    /// path, which the guard must not allow under a denied prefix.
    pub fn touches_denied_prefix(&self, path: &Path) -> bool {
        let variants = variants(path);
        first_match(&self.deny_read, &variants).is_some()
            || first_match(&self.deny_write, &variants).is_some()
    }
}

/// How many compiled matchers the process keeps. Each compiled matcher is
/// reused across the tool calls that share the same lists and home.
const COMPILED_CACHE: usize = 4;

static COMPILED: std::sync::Mutex<
    Vec<(DenyPaths, std::path::PathBuf, std::sync::Arc<DenyMatcher>)>,
> = std::sync::Mutex::new(Vec::new());

impl DenyPaths {
    /// A matcher for these lists, compiled once per process for the same lists
    /// and the same home directory. A file tool calls this on every path, so
    /// the globs must not be compiled again for each call.
    pub fn matcher(&self, home: &Path) -> Result<std::sync::Arc<DenyMatcher>, String> {
        if let Ok(cache) = COMPILED.lock()
            && let Some((_, _, matcher)) = cache
                .iter()
                .find(|(paths, cached_home, _)| paths == self && cached_home == home)
        {
            return Ok(std::sync::Arc::clone(matcher));
        }
        let matcher = std::sync::Arc::new(DenyMatcher::new(self, home)?);
        if let Ok(mut cache) = COMPILED.lock() {
            if cache.len() >= COMPILED_CACHE {
                cache.remove(0);
            }
            cache.push((
                self.clone(),
                home.to_path_buf(),
                std::sync::Arc::clone(&matcher),
            ));
        }
        Ok(matcher)
    }
}

fn compile(label: &str, rows: &[String], home: &Path) -> Result<Vec<Rule>, String> {
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let expanded = expand_home(row, home);
            let build = |text: &str| {
                GlobBuilder::new(text)
                    .literal_separator(true)
                    .build()
                    .map(|glob| glob.compile_matcher())
                    .map_err(|error| format!("{label}[{index}] is invalid: {error}"))
            };
            let base = expanded
                .strip_suffix("/**")
                .filter(|base| !base.is_empty())
                .map(|base| {
                    if base.contains(['*', '?', '[', ']', '{', '}', '\\']) {
                        build(base).map(Base::Glob)
                    } else {
                        Ok(Base::Literal(base.to_owned()))
                    }
                })
                .transpose()?;
            Ok(Rule {
                pattern: row.clone(),
                matcher: build(&expanded)?,
                base,
            })
        })
        .collect()
}

fn expand_home(row: &str, home: &Path) -> String {
    match row.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", home.to_string_lossy().trim_end_matches('/')),
        None => row.to_owned(),
    }
}

/// The path, plus every suffix. Suffixes let anchored `**/` patterns match a
/// path outside the workspace without changing their meaning.
fn variants(path: &Path) -> Vec<String> {
    let mut variants = vec![path.to_string_lossy().into_owned()];
    for ancestor in path.ancestors().skip(1) {
        if let Ok(suffix) = path.strip_prefix(ancestor)
            && !suffix.as_os_str().is_empty()
        {
            variants.push(suffix.to_string_lossy().into_owned());
        }
    }
    variants
}

fn first_match<'a>(rules: &'a [Rule], variants: &[String]) -> Option<&'a str> {
    rules
        .iter()
        .find(|rule| variants.iter().any(|variant| rule.is_match(variant)))
        .map(|rule| rule.pattern.as_str())
}

/// Name of the private file that holds the lists, below the state directory.
pub const FILE_NAME: &str = "path-permissions.json";

/// Version of the saved file. A higher version fails closed.
pub const FILE_VERSION: u32 = 1;
/// Upper bound on the saved file, in bytes.
pub const MAX_FILE_BYTES: u64 = 64 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u32,
    #[serde(flatten)]
    paths: DenyPaths,
}

/// Why a saved file could not be used. The caller falls back to the defaults.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LoadError {
    Symlink,
    NotARegularFile,
    TooLarge,
    PublicPermissions,
    Unreadable,
    Invalid(String),
    NewerVersion(u32),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Symlink => write!(formatter, "{FILE_NAME} is a symbolic link"),
            Self::NotARegularFile => write!(formatter, "{FILE_NAME} is not a regular file"),
            Self::TooLarge => write!(
                formatter,
                "{FILE_NAME} is larger than {MAX_FILE_BYTES} bytes"
            ),
            Self::PublicPermissions => {
                write!(formatter, "{FILE_NAME} must be readable by its owner only")
            }
            Self::Unreadable => write!(formatter, "{FILE_NAME} cannot be read"),
            Self::Invalid(reason) => write!(formatter, "{FILE_NAME} is invalid: {reason}"),
            Self::NewerVersion(version) => {
                write!(formatter, "{FILE_NAME} has the newer version {version}")
            }
        }
    }
}

/// Read the lists from `state_dir`. A missing file gives the defaults. A file
/// that is unsafe, oversized, invalid, or newer fails closed with a reason.
///
/// The parsed result is cached by file metadata. Every call still checks the
/// path and mode before reusing a result, so a changed, removed, invalid, or
/// replaced file is loaded again.
pub fn load(state_dir: &Path) -> Result<DenyPaths, LoadError> {
    let path = state_dir.join(FILE_NAME);
    let state = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(LoadError::Symlink);
            }
            PathState::Present(FileStamp::from_metadata(&metadata))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => PathState::Missing,
        Err(_) => return Err(LoadError::Unreadable),
    };
    {
        let cache = load_cache()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(cached) = cache.get(&path)
            && cached.state == state
        {
            return cached.result.clone();
        }
    }
    let result = load_uncached(&path, state);
    // Only cache when the file did not change during the read.
    if PathState::read(&path).ok() == Some(state) {
        let mut cache = load_cache()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if cache.len() >= 32 && !cache.contains_key(&path) {
            cache.clear();
        }
        cache.insert(
            path,
            CachedLoad {
                state,
                result: result.clone(),
            },
        );
    }
    result
}

#[derive(Clone)]
struct CachedLoad {
    state: PathState,
    result: Result<DenyPaths, LoadError>,
}

fn load_cache() -> &'static Mutex<HashMap<PathBuf, CachedLoad>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedLoad>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn load_uncached(path: &Path, state: PathState) -> Result<DenyPaths, LoadError> {
    use std::io::Read;
    if state == PathState::Missing {
        return Ok(DenyPaths::default());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DenyPaths::default());
        }
        Err(_) => return Err(LoadError::Unreadable),
    };
    let metadata = file.metadata().map_err(|_| LoadError::Unreadable)?;
    if !metadata.is_file() {
        return Err(LoadError::NotARegularFile);
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(LoadError::TooLarge);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(LoadError::PublicPermissions);
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| LoadError::Unreadable)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(LoadError::TooLarge);
    }
    let saved: Saved =
        serde_json::from_slice(&bytes).map_err(|error| LoadError::Invalid(error.to_string()))?;
    if saved.version > FILE_VERSION {
        return Err(LoadError::NewerVersion(saved.version));
    }
    saved.paths.validate().map_err(LoadError::Invalid)?;
    Ok(saved.paths)
}

/// Write the lists atomically with owner-only permissions.
pub fn save(state_dir: &Path, paths: &DenyPaths) -> std::io::Result<()> {
    use std::io::Write;
    paths
        .validate()
        .map_err(|reason| std::io::Error::new(std::io::ErrorKind::InvalidInput, reason))?;
    let saved = Saved {
        version: FILE_VERSION,
        paths: paths.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&saved).map_err(std::io::Error::other)?;
    let mut temporary = tempfile::NamedTempFile::new_in(state_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    temporary.write_all(&bytes)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(state_dir.join(FILE_NAME))
        .map_err(|error| error.error)?;
    std::fs::File::open(state_dir)?.sync_all()
}

/// The directory that holds the lists, for callers that build a path.
pub fn file_path(state_dir: &Path) -> PathBuf {
    state_dir.join(FILE_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matcher(home: &Path) -> DenyMatcher {
        DenyMatcher::new(&DenyPaths::default(), home).unwrap()
    }

    fn denied(verdict: &Verdict) -> bool {
        matches!(verdict, Verdict::Denied { .. })
    }

    #[test]
    fn a_directory_pattern_denies_the_directory_a_file_and_a_nested_file() {
        let home = Path::new("/home/u");
        let matcher = matcher(home);
        for path in [
            "/home/u/.ssh",
            "/home/u/.ssh/id_rsa",
            "/home/u/.ssh/a/b/c/key",
        ] {
            assert!(
                denied(&matcher.check(Path::new(path), Access::Read)),
                "{path}"
            );
        }
    }

    #[test]
    fn a_sibling_that_only_shares_a_prefix_stays_allowed() {
        let matcher = matcher(Path::new("/home/u"));
        for path in [
            "/home/u/.ssh-notes",
            "/home/u/.sshd",
            "/home/u/.ssh_backup/x",
        ] {
            assert_eq!(
                matcher.check(Path::new(path), Access::Read),
                Verdict::Allowed,
                "{path}"
            );
        }
    }

    #[test]
    fn a_base_with_a_glob_character_still_matches_the_directory_itself() {
        // A base without glob characters compares as a string. A base with one
        // must keep compiling as a glob, or `~/proj*/**` would stop denying the
        // directory that it names.
        let paths = DenyPaths {
            deny_read: vec!["~/proj*/**".into(), "~/lit/**".into()],
            deny_write: Vec::new(),
            allow_exceptions: Vec::new(),
            writable_roots: Vec::new(),
        };
        let matcher = DenyMatcher::new(&paths, Path::new("/home/u")).unwrap();
        for path in [
            "/home/u/proj1",
            "/home/u/proj1/a/b",
            "/home/u/lit",
            "/home/u/lit/a",
        ] {
            assert!(
                denied(&matcher.check(Path::new(path), Access::Read)),
                "{path}"
            );
        }
        for path in ["/home/u/other", "/home/u/litter", "/home/u/pro"] {
            assert_eq!(
                matcher.check(Path::new(path), Access::Read),
                Verdict::Allowed,
                "{path}"
            );
        }
    }

    #[test]
    fn spore_auth_is_denied_while_config_and_sessions_stay_reachable() {
        let matcher = matcher(Path::new("/home/u"));
        assert!(denied(
            &matcher.check(Path::new("/home/u/.spore/auth/token"), Access::Read)
        ));
        assert!(denied(
            &matcher.check(Path::new("/home/u/.spore/auth.json"), Access::Read)
        ));
        for path in [
            "/home/u/.spore/config.yml",
            "/home/u/.spore/settings.json",
            "/home/u/.spore/sessions/x.jsonl",
        ] {
            assert_eq!(
                matcher.check(Path::new(path), Access::Read),
                Verdict::Allowed,
                "{path}"
            );
            assert_eq!(
                matcher.check(Path::new(path), Access::Write),
                Verdict::Allowed,
                "{path}"
            );
        }
    }

    #[test]
    fn a_deny_write_path_allows_a_read_and_denies_a_write() {
        let matcher = matcher(Path::new("/home/u"));
        let path = Path::new("/home/u/.spore/approval-grants.json");
        assert_eq!(matcher.check(path, Access::Read), Verdict::Allowed);
        assert_eq!(
            matcher.check(path, Access::Write),
            Verdict::Denied {
                list: "deny_write",
                rule: "~/.spore/approval-grants.json".into()
            }
        );
    }

    #[test]
    fn a_file_that_does_not_exist_yet_under_a_denied_directory_is_denied_for_write() {
        let matcher = matcher(Path::new("/home/u"));
        assert!(denied(
            &matcher.check(Path::new("/home/u/.ssh/new_key"), Access::Write)
        ));
        assert!(denied(
            &matcher.check(Path::new("/home/u/.aws/credentials"), Access::Write)
        ));
    }

    #[test]
    fn an_env_pattern_denies_nested_files_and_allows_lookalikes() {
        let matcher = matcher(Path::new("/home/u"));
        for path in [
            "/w/.env",
            "/w/a/b/.env",
            "/w/.env.local",
            "/w/a/.env.production",
        ] {
            assert!(
                denied(&matcher.check(Path::new(path), Access::Read)),
                "{path}"
            );
        }
        for path in ["/w/.environment", "/w/env", "/w/dotenv", "/w/a/.envrc"] {
            assert_eq!(
                matcher.check(Path::new(path), Access::Read),
                Verdict::Allowed,
                "{path}"
            );
        }
    }

    #[test]
    fn env_example_and_env_sample_stay_readable_through_the_exception_list() {
        let matcher = matcher(Path::new("/home/u"));
        for path in ["/w/.env.example", "/w/a/.env.sample"] {
            assert_eq!(
                matcher.check(Path::new(path), Access::Read),
                Verdict::Allowed,
                "{path}"
            );
        }
        assert!(denied(
            &matcher.check(Path::new("/w/.env.local"), Access::Read)
        ));
    }

    #[test]
    fn an_exception_never_opens_a_deny_write_path() {
        let paths = DenyPaths {
            deny_read: vec!["**/.env.*".into()],
            deny_write: vec!["**/.env.example".into()],
            allow_exceptions: vec!["**/.env.example".into()],
            writable_roots: Vec::new(),
        };
        let matcher = DenyMatcher::new(&paths, Path::new("/home/u")).unwrap();
        let path = Path::new("/w/.env.example");
        assert_eq!(matcher.check(path, Access::Read), Verdict::Allowed);
        assert!(denied(&matcher.check(path, Access::Write)));
    }

    #[test]
    fn an_empty_policy_denies_nothing() {
        let matcher = DenyMatcher::new(&DenyPaths::empty(), Path::new("/home/u")).unwrap();
        assert_eq!(
            matcher.check(Path::new("/home/u/.ssh/id_rsa"), Access::Read),
            Verdict::Allowed
        );
    }

    #[test]
    fn a_long_list_an_empty_row_and_an_invalid_glob_fail_with_a_named_error() {
        let long = DenyPaths {
            deny_read: (0..=MAX_ROWS).map(|index| format!("/x/{index}")).collect(),
            ..DenyPaths::empty()
        };
        assert!(
            long.validate()
                .unwrap_err()
                .contains("deny_read has 33 rows")
        );
        let empty = DenyPaths {
            deny_read: vec!["  ".into()],
            ..DenyPaths::empty()
        };
        assert!(
            empty
                .validate()
                .unwrap_err()
                .contains("deny_read[0] is empty")
        );
        let invalid = DenyPaths {
            deny_write: vec!["[".into()],
            ..DenyPaths::empty()
        };
        assert!(
            invalid
                .validate()
                .unwrap_err()
                .contains("deny_write[0] is invalid")
        );
        let oversized = DenyPaths {
            allow_exceptions: vec!["a".repeat(MAX_PATTERN_BYTES + 1)],
            ..DenyPaths::empty()
        };
        assert!(
            oversized
                .validate()
                .unwrap_err()
                .contains("allow_exceptions[0]")
        );
    }

    #[test]
    fn the_default_lists_are_valid_and_within_the_row_limit() {
        let defaults = DenyPaths::default();
        defaults.validate().unwrap();
        assert!(defaults.deny_read.len() <= MAX_ROWS);
        assert!(defaults.deny_write.len() <= MAX_ROWS);
    }

    #[test]
    fn a_missing_file_gives_the_defaults_and_a_saved_file_round_trips() {
        let state = tempfile::tempdir().unwrap();
        assert_eq!(load(state.path()).unwrap(), DenyPaths::default());
        let mut paths = DenyPaths::default();
        paths.deny_read.push("~/.secret/**".into());
        save(state.path(), &paths).unwrap();
        assert_eq!(load(state.path()).unwrap(), paths);
    }

    #[cfg(unix)]
    fn write_file(state: &Path, bytes: &[u8], mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        let path = state.join(FILE_NAME);
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_unsafe_or_invalid_file_fails_closed() {
        let state = tempfile::tempdir().unwrap();
        write_file(state.path(), b"{}", 0o644);
        assert_eq!(load(state.path()), Err(LoadError::PublicPermissions));
        write_file(state.path(), b"not json", 0o600);
        assert!(matches!(load(state.path()), Err(LoadError::Invalid(_))));
        write_file(state.path(), b"", 0o600);
        assert!(matches!(load(state.path()), Err(LoadError::Invalid(_))));
        write_file(
            state.path(),
            &vec![b' '; (MAX_FILE_BYTES + 1) as usize],
            0o600,
        );
        assert_eq!(load(state.path()), Err(LoadError::TooLarge));
        write_file(
            state.path(),
            br#"{"version":1,"deny_read":["["],"deny_write":[],"allow_exceptions":[]}"#,
            0o600,
        );
        assert!(matches!(load(state.path()), Err(LoadError::Invalid(_))));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_file_fails_closed() {
        let state = tempfile::tempdir().unwrap();
        let target = state.path().join("target.json");
        std::fs::write(&target, b"{}").unwrap();
        std::os::unix::fs::symlink(&target, state.path().join(FILE_NAME)).unwrap();
        assert_eq!(load(state.path()), Err(LoadError::Symlink));
    }

    #[cfg(unix)]
    #[test]
    fn an_older_version_loads_and_a_newer_version_fails_closed() {
        let state = tempfile::tempdir().unwrap();
        write_file(
            state.path(),
            br#"{"version":0,"deny_read":["~/.x/**"],"deny_write":[],"allow_exceptions":[]}"#,
            0o600,
        );
        assert_eq!(
            load(state.path()).unwrap().deny_read,
            vec!["~/.x/**".to_string()]
        );
        write_file(
            state.path(),
            br#"{"version":2,"deny_read":[],"deny_write":[],"allow_exceptions":[]}"#,
            0o600,
        );
        assert_eq!(load(state.path()), Err(LoadError::NewerVersion(2)));
    }
}
