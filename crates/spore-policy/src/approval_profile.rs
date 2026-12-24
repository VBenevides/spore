//! Durable shell-command history with the verdict each policy would give.
//!
//! One file per state directory, so the history spans sessions. The `off`
//! policy allows every command at run time; the profile still stores what `lax`
//! and `strict` would decide, so the history stays useful while approvals are
//! off. Recording is best effort: a failure never changes a tool call.

use crate::file_stamp::PathState;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

/// Newest entries kept on disk and returned by [`Profile::entries`].
pub const MAX_ENTRIES: usize = 1_000;
/// Largest command text stored for one entry, in characters.
const MAX_COMMAND_CHARS: usize = 2_000;
/// File size that triggers compaction. About 1,000 entries fit below it.
const MAX_BYTES: u64 = 512 * 1024;

/// What an approval policy does with one command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Ask,
    Block,
}

impl Verdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Ask => "ask",
            Self::Block => "block",
        }
    }
}

impl From<&crate::guard::GuardDecision> for Verdict {
    fn from(decision: &crate::guard::GuardDecision) -> Self {
        match decision {
            crate::guard::GuardDecision::Allow => Self::Pass,
            crate::guard::GuardDecision::Ask(_) => Self::Ask,
            crate::guard::GuardDecision::Deny(_) => Self::Block,
        }
    }
}

/// One recorded command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Unix milliseconds.
    pub at: i64,
    /// The policy that was active when the command ran.
    pub mode: String,
    /// What the `lax` policy would decide.
    pub lax: Verdict,
    /// What the `strict` policy would decide.
    pub strict: Verdict,
    pub command: String,
}

impl Entry {
    pub fn new(mode: &str, lax: Verdict, strict: Verdict, command: &str, at: i64) -> Self {
        Self {
            at,
            mode: mode.to_owned(),
            lax,
            strict,
            command: bounded(command),
        }
    }
}

fn bounded(command: &str) -> String {
    if command.chars().count() <= MAX_COMMAND_CHARS {
        return command.to_owned();
    }
    let mut text = command
        .chars()
        .take(MAX_COMMAND_CHARS.saturating_sub(1))
        .collect::<String>();
    text.push('…');
    text
}

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

/// A bounded history file shared by every session in one state directory.
pub struct Profile {
    path: PathBuf,
    /// Serializes recording inside one process so entries never interleave.
    lock: Mutex<()>,
    /// Parsed entries kept while the file metadata is unchanged.
    cache: Mutex<Option<CachedProfile>>,
}

struct CachedProfile {
    state: PathState,
    entries: Vec<Entry>,
}

impl Profile {
    pub fn open(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join("approval-profile.jsonl"),
            lock: Mutex::new(()),
            cache: Mutex::new(None),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one entry. Failures are ignored on purpose.
    pub fn record(&self, entry: Entry) {
        let _guard = self.lock.lock().unwrap_or_else(|error| error.into_inner());
        let Ok(line) = serde_json::to_string(&entry) else {
            return;
        };
        let before = PathState::read(&self.path).ok();
        let cached = before.and_then(|state| self.cached_entries(state));
        if self.append(&line).is_err() {
            self.invalidate_cache();
            return;
        }
        let after = match PathState::read(&self.path) {
            Ok(state) => state,
            Err(_) => {
                self.invalidate_cache();
                return;
            }
        };
        let line_bytes = line.len() as u64 + 1;
        let before_stamp = before.and_then(PathState::stamp);
        let after_stamp = after.stamp();
        let exact_append = after_stamp.is_some_and(|stamp| {
            let expected = before_stamp.map_or(0, |prior| prior.len()) + line_bytes;
            stamp.len() == expected && before_stamp.is_none_or(|prior| stamp.same_file(&prior))
        });
        let entries = match (before, cached) {
            (Some(_), Some(mut entries)) if exact_append => {
                entries.push(entry);
                entries
            }
            _ => self.read_all(),
        };
        let oversized = after_stamp.is_some_and(|stamp| stamp.len() > MAX_BYTES);
        if oversized || entries.len() > MAX_ENTRIES {
            let kept = entries[entries.len().saturating_sub(MAX_ENTRIES)..].to_vec();
            let text = kept
                .iter()
                .filter_map(|entry| serde_json::to_string(entry).ok())
                .fold(String::new(), |mut text, line| {
                    text.push_str(&line);
                    text.push('\n');
                    text
                });
            if write_atomic(&self.path, &text).is_ok() {
                let final_state = PathState::read(&self.path).unwrap_or(PathState::Missing);
                if final_state
                    .stamp()
                    .is_some_and(|stamp| stamp.len() == text.len() as u64)
                {
                    self.set_cache(final_state, kept);
                } else {
                    self.invalidate_cache();
                }
                return;
            }
            self.set_cache_if_current(after, entries);
            return;
        }
        self.set_cache_if_current(after, entries);
    }

    fn cached_entries(&self, state: PathState) -> Option<Vec<Entry>> {
        let cache = self.cache.lock().unwrap_or_else(|error| error.into_inner());
        match &*cache {
            Some(cached) if cached.state == state => Some(cached.entries.clone()),
            _ => None,
        }
    }

    fn set_cache(&self, state: PathState, entries: Vec<Entry>) {
        let mut cache = self.cache.lock().unwrap_or_else(|error| error.into_inner());
        *cache = Some(CachedProfile { state, entries });
    }

    fn set_cache_if_current(&self, state: PathState, entries: Vec<Entry>) {
        if PathState::read(&self.path).ok() == Some(state) {
            self.set_cache(state, entries);
        } else {
            self.invalidate_cache();
        }
    }

    fn invalidate_cache(&self) {
        let mut cache = self.cache.lock().unwrap_or_else(|error| error.into_inner());
        *cache = None;
    }

    fn append(&self, line: &str) -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options.open(&self.path)?;
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")
    }

    /// Oldest to newest, trimmed to the newest [`MAX_ENTRIES`]. Malformed lines
    /// are skipped.
    pub fn entries(&self) -> Vec<Entry> {
        let state = match PathState::read(&self.path) {
            Ok(state) => state,
            Err(_) => return Vec::new(),
        };
        if let Some(entries) = self.cached_entries(state) {
            return trimmed(entries);
        }
        let entries = self.read_all();
        if PathState::read(&self.path).ok() == Some(state) {
            self.set_cache(state, entries.clone());
        }
        trimmed(entries)
    }

    /// Every stored entry, oldest first. Pruning needs the untrimmed count.
    fn read_all(&self) -> Vec<Entry> {
        let Ok(file) = open_private(&self.path) else {
            return Vec::new();
        };
        let mut bytes = Vec::new();
        if file.take(MAX_BYTES * 2).read_to_end(&mut bytes).is_err() {
            return Vec::new();
        }
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
            .collect()
    }
}

fn trimmed(mut entries: Vec<Entry>) -> Vec<Entry> {
    if entries.len() > MAX_ENTRIES {
        entries.drain(..entries.len() - MAX_ENTRIES);
    }
    entries
}

fn open_private(path: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    let temporary = path.with_extension(format!("jsonl.{}.tmp", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(&temporary)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(command: &str) -> Entry {
        Entry::new("off", Verdict::Pass, Verdict::Ask, command, 1)
    }

    #[test]
    fn entries_round_trip_oldest_first() {
        let directory = tempfile::tempdir().unwrap();
        let profile = Profile::open(directory.path());
        profile.record(entry("ls -la"));
        profile.record(Entry::new("lax", Verdict::Ask, Verdict::Ask, "npm test", 2));
        let entries = profile.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].command, "ls -la");
        assert_eq!(entries[0].mode, "off");
        assert_eq!(entries[0].lax, Verdict::Pass);
        assert_eq!(entries[0].strict, Verdict::Ask);
        assert_eq!(entries[1].command, "npm test");
    }

    #[test]
    fn history_keeps_only_the_newest_max_entries() {
        let directory = tempfile::tempdir().unwrap();
        let profile = Profile::open(directory.path());
        for index in 0..MAX_ENTRIES + 20 {
            profile.record(entry(&format!("command {index}")));
        }
        let entries = profile.entries();
        assert_eq!(entries.len(), MAX_ENTRIES);
        assert_eq!(entries[0].command, "command 20");
        assert_eq!(
            entries[MAX_ENTRIES - 1].command,
            format!("command {}", MAX_ENTRIES + 19)
        );
        // The file itself stays at the bound instead of growing without limit.
        let text = fs::read_to_string(profile.path()).unwrap();
        assert_eq!(
            text.lines().filter(|line| !line.is_empty()).count(),
            MAX_ENTRIES
        );
        profile.record(entry("newest"));
        let entries = profile.entries();
        assert_eq!(entries.len(), MAX_ENTRIES);
        assert_eq!(entries[0].command, "command 21");
        assert_eq!(entries[MAX_ENTRIES - 1].command, "newest");
    }

    #[test]
    fn malformed_lines_are_skipped() {
        let directory = tempfile::tempdir().unwrap();
        let profile = Profile::open(directory.path());
        fs::write(profile.path(), "not json\n").unwrap();
        profile.record(entry("pwd"));
        assert_eq!(profile.entries().len(), 1);
    }

    #[test]
    fn long_commands_are_bounded() {
        let directory = tempfile::tempdir().unwrap();
        let profile = Profile::open(directory.path());
        profile.record(entry(&"x".repeat(MAX_COMMAND_CHARS + 50)));
        let entries = profile.entries();
        assert_eq!(entries[0].command.chars().count(), MAX_COMMAND_CHARS);
        assert!(entries[0].command.ends_with('…'));
    }

    #[cfg(unix)]
    #[test]
    fn the_history_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let profile = Profile::open(directory.path());
        profile.record(entry("ls"));
        let mode = fs::metadata(profile.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    fn entry(command: &str) -> Entry {
        Entry::new("off", Verdict::Pass, Verdict::Ask, command, 1)
    }

    #[test]
    fn two_profile_writers_keep_both_decisions() {
        let directory = tempfile::tempdir().unwrap();
        let first = Profile::open(directory.path());
        let second = Profile::open(directory.path());
        assert!(first.entries().is_empty());

        first.record(entry("first"));
        second.record(entry("second"));
        first.record(entry("third"));

        let commands = |profile: &Profile| {
            profile
                .entries()
                .into_iter()
                .map(|entry| entry.command)
                .collect::<Vec<_>>()
        };
        assert_eq!(commands(&first), ["first", "second", "third"]);
        assert_eq!(commands(&second), ["first", "second", "third"]);
    }

    #[test]
    fn a_cached_profile_reloads_after_an_external_write() {
        let directory = tempfile::tempdir().unwrap();
        let profile = Profile::open(directory.path());
        profile.record(entry("one"));
        assert_eq!(profile.entries().len(), 1);

        let line = serde_json::to_string(&entry("outside")).unwrap();
        fs::write(profile.path(), format!("{line}\n")).unwrap();
        let entries = profile.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].command, "outside");
    }
}

#[cfg(test)]
mod process_tests {
    use super::*;

    const CHILD_DIR: &str = "SPORE_PROFILE_TEST_CHILD_DIR";

    fn entry(command: &str) -> Entry {
        Entry::new("off", Verdict::Pass, Verdict::Ask, command, 1)
    }

    /// The parent holds a warm cache while a second process records.
    #[test]
    fn a_second_process_and_this_one_keep_both_decisions() {
        if let Some(directory) = std::env::var_os(CHILD_DIR) {
            Profile::open(Path::new(&directory)).record(entry("child"));
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let profile = Profile::open(directory.path());
        profile.record(entry("parent before"));
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "approval_profile::process_tests::a_second_process_and_this_one_keep_both_decisions",
            ])
            .env(CHILD_DIR, directory.path())
            .status()
            .unwrap();
        assert!(status.success());
        profile.record(entry("parent after"));
        let commands: Vec<_> = profile
            .entries()
            .into_iter()
            .map(|entry| entry.command)
            .collect();
        assert_eq!(commands, ["parent before", "child", "parent after"]);
    }
}
