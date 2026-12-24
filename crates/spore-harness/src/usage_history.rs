//! Bounded local interaction history for the account dashboard.
//!
//! This is a client-side record of completed prompt turns, not provider
//! billing. One entry is written per turn with non-zero regular token usage and
//! the route/account active at that time. Entries older than 90 days are
//! discarded, the file is bounded to 1 MiB, and writes are best-effort so a
//! read-only state directory never fails a model turn.
use serde::{Deserialize, Serialize};
use spore_protocol::{LocalUsage, UsageStats};
use std::time::{Duration, Instant};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

/// The longest wait for another writer.
const LOCK_WAIT: Duration = Duration::from_secs(2);
const VERSION: u32 = 1;
const FILE_NAME: &str = "usage-history.json";
const LOCK_NAME: &str = "usage-history.lock";
const MAX_BYTES: u64 = 1024 * 1024;
const MAX_ENTRIES: usize = 4096;
const RETENTION_SECONDS: u64 = 90 * 24 * 60 * 60;
const WEEK_SECONDS: u64 = 7 * 24 * 60 * 60;
const MONTH_SECONDS: u64 = 30 * 24 * 60 * 60;
const MAX_PROVIDER: usize = 64;
const MAX_ACCOUNT: usize = 128;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    entries: Vec<Entry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    at: u64,
    provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
}

/// One state-directory history file. Cheap to construct; reads are bounded.
#[derive(Clone, Debug)]
pub struct UsageHistory {
    path: PathBuf,
    lock: PathBuf,
}

impl UsageHistory {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join(FILE_NAME),
            lock: state_dir.join(LOCK_NAME),
        }
    }

    /// Append one completed interaction. Invalid identities, empty/zero usage,
    /// an unavailable lock, or an I/O failure are ignored. This can wait for
    /// another writer, so call it from a blocking thread.
    pub fn record(
        &self,
        at: u64,
        provider: &str,
        account: Option<&str>,
        input_tokens: u64,
        output_tokens: u64,
    ) -> io::Result<()> {
        if input_tokens == 0 && output_tokens == 0 {
            return Ok(());
        }
        let provider = normalize(provider, MAX_PROVIDER)?;
        let account = account
            .map(|account| normalize(account, MAX_ACCOUNT))
            .transpose()?;
        let _lock = match self.try_lock() {
            Ok(Some(lock)) => lock,
            // History is advisory, so a lock that stays held loses the entry
            // rather than delaying the turn further.
            Ok(None) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let mut store = self.load();
        store.entries.push(Entry {
            at,
            provider,
            account,
            input_tokens,
            output_tokens,
        });
        // Prune relative to the newest recorded interaction, not the entry
        // being appended, so an old/backfilled entry cannot extend retention.
        let reference = store
            .entries
            .iter()
            .map(|entry| entry.at)
            .max()
            .unwrap_or(at);
        store
            .entries
            .retain(|entry| entry.at > 0 && entry.at.saturating_add(RETENTION_SECONDS) > reference);
        if store.entries.len() > MAX_ENTRIES {
            let excess = store.entries.len() - MAX_ENTRIES;
            store.entries.drain(..excess);
        }
        store.version = VERSION;
        let bytes = serde_json::to_vec(&store).map_err(io::Error::other)?;
        if bytes.len() as u64 > MAX_BYTES {
            // Keep the newest entries that fit rather than writing a partial
            // or oversized file.
            while !store.entries.is_empty() {
                store.entries.remove(0);
                let bytes = serde_json::to_vec(&store).map_err(io::Error::other)?;
                if bytes.len() as u64 <= MAX_BYTES {
                    return self.write_atomic(&bytes);
                }
            }
            return Ok(());
        }
        self.write_atomic(&bytes)
    }

    /// Aggregate one route/account pair. Unknown identities return zeros.
    pub fn summary(&self, provider: &str, account: Option<&str>, now: u64) -> LocalUsage {
        let mut local = LocalUsage::default();
        for entry in self.load().entries {
            if entry.provider != provider || entry.account.as_deref() != account {
                continue;
            }
            let age = now.saturating_sub(entry.at);
            if entry.at == 0 || age > MONTH_SECONDS {
                continue;
            }
            // The 30-day bucket includes the last 7 days.
            add(&mut local.thirty_days, &entry);
            if age <= WEEK_SECONDS {
                add(&mut local.seven_days, &entry);
            }
        }
        local
    }

    /// Aggregate all routes/accounts. Missing accounts are represented as
    /// `None` so API-key environment usage stays separate from stored accounts.
    pub fn summaries(&self, now: u64) -> BTreeMap<(String, Option<String>), LocalUsage> {
        let mut grouped: BTreeMap<(String, Option<String>), LocalUsage> = BTreeMap::new();
        for entry in self.load().entries {
            let age = now.saturating_sub(entry.at);
            if entry.at == 0 || age > MONTH_SECONDS {
                continue;
            }
            let key = (entry.provider.clone(), entry.account.clone());
            let local = grouped.entry(key).or_default();
            if age <= WEEK_SECONDS {
                add(&mut local.seven_days, &entry);
            }
            add(&mut local.thirty_days, &entry);
        }
        grouped
    }

    fn load(&self) -> Store {
        let Ok(metadata) = fs::metadata(&self.path) else {
            return Store::default();
        };
        if !metadata.is_file() || metadata.len() > MAX_BYTES {
            return Store::default();
        }
        let Ok(bytes) = fs::read(&self.path) else {
            return Store::default();
        };
        let Ok(store) = serde_json::from_slice::<Store>(&bytes) else {
            return Store::default();
        };
        if store.version != VERSION {
            return Store::default();
        }
        Store {
            version: VERSION,
            entries: store
                .entries
                .into_iter()
                .filter(|entry| {
                    entry.at > 0
                        && !entry.provider.is_empty()
                        && entry.provider.len() <= MAX_PROVIDER
                        && entry
                            .account
                            .as_ref()
                            .is_none_or(|account| account.len() <= MAX_ACCOUNT)
                })
                .take(MAX_ENTRIES)
                .collect(),
        }
    }

    fn try_lock(&self) -> io::Result<Option<File>> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let file = options.open(&self.lock)?;
        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Some(file)),
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return Ok(None),
            }
        }
    }

    fn write_atomic(&self, bytes: &[u8]) -> io::Result<()> {
        let directory = self.path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(directory)?;
        let temporary = self.path.with_extension("tmp");
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, &self.path)
    }
}

fn add(stats: &mut UsageStats, entry: &Entry) {
    stats.interactions = stats.interactions.saturating_add(1);
    stats.input_tokens = stats.input_tokens.saturating_add(entry.input_tokens);
    stats.output_tokens = stats.output_tokens.saturating_add(entry.output_tokens);
}

fn normalize(value: &str, limit: usize) -> io::Result<String> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > limit
        || value.chars().any(|character| character.is_control())
    {
        return Err(io::Error::other("invalid usage identity"));
    }
    Ok(value.to_owned())
}

#[cfg(test)]
mod tests {
    #[test]
    fn writers_that_run_together_lose_no_entry() {
        let dir = tempfile::tempdir().unwrap();
        // Each instance opens its own lock file, as two processes do.
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let history = super::UsageHistory::new(dir.path());
                    for _ in 0..25 {
                        history.record(1_000, "codex", None, 1, 1).unwrap();
                    }
                });
            }
        });
        let summary = super::UsageHistory::new(dir.path()).summary("codex", None, 1_000);
        assert_eq!(summary.thirty_days.interactions, 100);
    }

    use super::*;

    #[test]
    fn records_aggregate_by_route_account_and_window() {
        let dir = tempfile::tempdir().unwrap();
        let history = UsageHistory::new(dir.path());
        let now = 2_000_000_000;
        // Write the fixture directly: this test owns aggregation, while the
        // lock/atomic record path has its own tests.
        let entry = |at, provider: &str, account: Option<&str>, input, output| Entry {
            at,
            provider: provider.into(),
            account: account.map(Into::into),
            input_tokens: input,
            output_tokens: output,
        };
        let store = Store {
            version: VERSION,
            entries: vec![
                entry(now - 60, "codex", Some("a"), 10, 2),
                entry(now - WEEK_SECONDS - 60, "codex", Some("a"), 100, 20),
                entry(now - MONTH_SECONDS - 60, "codex", Some("a"), 999, 999),
                entry(now - 60, "codex", Some("b"), 7, 1),
                entry(now - 60, "claude", None, 3, 1),
            ],
        };
        fs::write(&history.path, serde_json::to_vec(&store).unwrap()).unwrap();
        let a = history.summary("codex", Some("a"), now);
        assert_eq!(
            a.seven_days,
            UsageStats {
                interactions: 1,
                input_tokens: 10,
                output_tokens: 2
            }
        );
        assert_eq!(
            a.thirty_days,
            UsageStats {
                interactions: 2,
                input_tokens: 110,
                output_tokens: 22
            }
        );
        let b = history.summary("codex", Some("b"), now);
        assert_eq!(b.seven_days.interactions, 1);
        assert_eq!(
            history.summary("codex", Some("missing"), now),
            LocalUsage::default()
        );
        let all = history.summaries(now);
        assert_eq!(all.len(), 3);
        assert_eq!(
            all.get(&("claude".into(), None))
                .unwrap()
                .thirty_days
                .interactions,
            1
        );
    }

    #[test]
    fn zero_usage_is_ignored_and_malformed_files_degrade_to_empty() {
        let dir = tempfile::tempdir().unwrap();
        let history = UsageHistory::new(dir.path());
        history.record(100, "codex", None, 0, 0).unwrap();
        assert_eq!(history.summaries(1_000).len(), 0);
        fs::write(dir.path().join(FILE_NAME), b"not json").unwrap();
        assert_eq!(history.summaries(1_000).len(), 0);
        history.record(1_000, "codex", None, 1, 1).unwrap();
        assert_eq!(history.summaries(1_000).len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.path().join(FILE_NAME))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn entries_are_pruned_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let history = UsageHistory::new(dir.path());
        let now = 2_000_000_000;
        // Craft an oversized file so the bound is tested without thousands of
        // synchronous rewrites.
        let store = Store {
            version: VERSION,
            entries: (0..(MAX_ENTRIES + 50))
                .map(|index| Entry {
                    at: now - index as u64,
                    provider: "codex".into(),
                    account: None,
                    input_tokens: 1,
                    output_tokens: 1,
                })
                .collect(),
        };
        fs::write(&history.path, serde_json::to_vec(&store).unwrap()).unwrap();
        history.record(now, "codex", None, 1, 1).unwrap();
        let store = history.load();
        assert_eq!(store.entries.len(), MAX_ENTRIES);
        assert!(
            store
                .entries
                .iter()
                .all(|entry| { entry.at.saturating_add(RETENTION_SECONDS) > now })
        );
        assert_eq!(
            history.summary("codex", None, now).thirty_days.interactions,
            MAX_ENTRIES as u64
        );
        // A very old entry is removed on the next write.
        history
            .record(now - RETENTION_SECONDS - 1, "codex", None, 1, 1)
            .unwrap();
        assert!(
            history
                .load()
                .entries
                .iter()
                .all(|entry| entry.at > now - RETENTION_SECONDS)
        );
    }

    #[test]
    fn invalid_identities_are_rejected_without_touching_history() {
        let dir = tempfile::tempdir().unwrap();
        let history = UsageHistory::new(dir.path());
        assert!(history.record(1, "bad\nprovider", None, 1, 1).is_err());
        assert!(
            history
                .record(1, "codex", Some("bad\naccount"), 1, 1)
                .is_err()
        );
        assert!(history.record(1, "", None, 1, 1).is_err());
        assert_eq!(history.summaries(2).len(), 0);
    }
}
