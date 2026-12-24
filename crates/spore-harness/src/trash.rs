//! Seven-day soft deletion. Journals and their payloads stay in place until
//! expiry; an owner-only tombstone excludes the identity from resume/cleanup.
use crate::{config::Config, sessions::IdleJournal, state};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Serialize, Deserialize)]
struct Tombstone {
    deleted_at: u64,
}

fn path(state_dir: &Path, id: &str) -> PathBuf {
    state_dir.join("trash").join(format!("{id}.json"))
}

fn validate_id(id: &str) -> io::Result<()> {
    if !spore_protocol::valid_display_session(id) {
        return Err(io::Error::other("invalid session identifier"));
    }
    Ok(())
}

/// Treat even malformed tombstones as deleted: corruption must not resurrect a session.
pub(crate) fn contains(state_dir: &Path, id: &str) -> bool {
    fs::symlink_metadata(path(state_dir, id)).is_ok()
}

pub(crate) fn deleted_at(state_dir: &Path, id: &str) -> io::Result<SystemTime> {
    validate_id(id)?;
    let directory = state_dir.join("trash");
    if fs::symlink_metadata(&directory)?.file_type().is_symlink() {
        return Err(io::Error::other("trash directory must not be a symlink"));
    }
    state::ensure_private_dir(&directory)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path(state_dir, id))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("trash entry is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other(
                "trash entry permissions must be owner-only",
            ));
        }
    }
    let mut bytes = Vec::new();
    file.take(1024).read_to_end(&mut bytes)?;
    let saved: Tombstone = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    UNIX_EPOCH
        .checked_add(Duration::from_secs(saved.deleted_at))
        .ok_or_else(|| io::Error::other("invalid deletion time"))
}

pub(crate) fn restorable(state_dir: &Path, id: &str, now: SystemTime) -> bool {
    deleted_at(state_dir, id)
        .is_ok_and(|deleted| now.duration_since(deleted).unwrap_or_default() < RETENTION)
}

/// Caller owns the current session's writer lock until switching away.
pub(crate) fn mark(state_dir: &Path, id: &str) -> io::Result<()> {
    validate_id(id)?;
    let directory = state_dir.join("trash");
    if fs::symlink_metadata(&directory).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(io::Error::other("trash directory must not be a symlink"));
    }
    state::ensure_private_dir(&directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(&directory)?;
    let saved = Tombstone {
        deleted_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    };
    temporary.write_all(&serde_json::to_vec(&saved).map_err(io::Error::other)?)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(path(state_dir, id))
        .map_err(|e| e.error)?;
    File::open(&directory)?.sync_all()
}

pub(crate) fn unmark(state_dir: &Path, id: &str) -> io::Result<()> {
    validate_id(id)?;
    fs::remove_file(path(state_dir, id))?;
    File::open(state_dir.join("trash"))?.sync_all()
}

/// Trash an idle session without switching the active session. Hold its writer
/// lock through the tombstone write to reject concurrent use and deletion.
pub fn delete_idle(config: &Config, id: &str) -> io::Result<()> {
    validate_id(id)?;
    if config.read_only_host() {
        return Err(io::Error::other(
            "read-only host inspection does not allow session deletion",
        ));
    }
    let journal = IdleJournal::open(&state::session_path(&config.state_dir, id))?
        .ok_or_else(|| io::Error::other("session is in use"))?;
    if journal.header()?.map(|header| header["workspace"].clone())
        != Some(serde_json::json!(config.workspace))
    {
        return Err(io::Error::other("session belongs to another workspace"));
    }
    mark(&config.state_dir, id)
}

/// Restore without switching. The lock prevents racing writers or expiry cleanup.
pub fn restore(config: &Config, id: &str) -> io::Result<()> {
    validate_id(id)?;
    if config.read_only_host() {
        return Err(io::Error::other(
            "read-only host inspection does not allow session restoration",
        ));
    }
    let journal = IdleJournal::open(&state::session_path(&config.state_dir, id))?
        .ok_or_else(|| io::Error::other("session is in use"))?;
    if journal.header()?.map(|header| header["workspace"].clone())
        != Some(serde_json::json!(config.workspace))
    {
        return Err(io::Error::other("session belongs to another workspace"));
    }
    if !restorable(&config.state_dir, id, SystemTime::now()) {
        return Err(io::Error::other(
            "session is not in trash or its seven-day restore window has expired",
        ));
    }
    // Do not let normal idle retention delete a just-restored, old journal.
    journal.touch()?;
    unmark(&config.state_dir, id)
}

/// Reclaim expired trash independently of the ordinary idle-retention setting.
pub(crate) fn purge(
    state_dir: &Path,
    keep: Option<&str>,
    now: SystemTime,
    report: &mut crate::storage::Report,
) {
    let Ok(entries) = fs::read_dir(state_dir.join("trash")) else {
        return;
    };
    for entry in entries.take(10_000).filter_map(Result::ok) {
        let file = entry.path();
        let Some(id) = file.file_stem().and_then(|v| v.to_str()) else {
            continue;
        };
        if file.extension().and_then(|v| v.to_str()) != Some("json")
            || validate_id(id).is_err()
            || Some(id) == keep
        {
            continue;
        }
        let Ok(deleted) = deleted_at(state_dir, id) else {
            report.errors += 1;
            continue;
        };
        if now.duration_since(deleted).unwrap_or_default() < RETENTION {
            continue;
        }
        // Lock both canonical and legacy copies before deleting either; removing
        // the tombstone must never reveal a shadowed legacy journal.
        let mut journals = Vec::new();
        let mut legacy_journal = false;
        let mut failed = false;
        for directory in state::session_directories(state_dir) {
            let journal_path = directory.join(format!("{id}.jsonl"));
            match IdleJournal::open(&journal_path) {
                Ok(Some(journal)) => {
                    let size = fs::metadata(&journal_path).map_or(0, |m| m.len());
                    if directory == state_dir {
                        legacy_journal = true;
                    }
                    journals.push((journal, size));
                }
                Ok(None) => {
                    report.live_skipped += 1;
                    failed = true;
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => {
                    report.errors += 1;
                    failed = true;
                    break;
                }
            }
        }
        // A restore may have won the lock after we read the tombstone.
        if failed || deleted_at(state_dir, id).ok() != Some(deleted) {
            continue;
        }
        for (journal, size) in journals {
            if journal.delete().is_err() {
                report.errors += 1;
                failed = true;
            } else {
                report.bytes_freed = report.bytes_freed.saturating_add(size);
            }
        }
        if failed {
            continue;
        }
        let mut owned = vec![
            state::sessions_dir(state_dir).join(id),
            state_dir.join("jobs").join(id),
            state_dir.join("goals").join(format!("{id}.json")),
            state::shell_dir(state_dir).join(id),
        ];
        let legacy_images = state_dir.join(id);
        match fs::symlink_metadata(&legacy_images) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                report.errors += 1;
                failed = true;
            }
            Ok(_) if legacy_journal => owned.push(legacy_images),
            Ok(_) => {
                report.errors += 1;
                failed = true;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => {
                report.errors += 1;
                failed = true;
            }
        }
        if !failed {
            for owned in owned {
                match crate::storage::remove_owned(&owned) {
                    Ok(bytes) => report.bytes_freed = report.bytes_freed.saturating_add(bytes),
                    Err(_) => {
                        report.errors += 1;
                        failed = true;
                    }
                }
            }
        }
        if !failed {
            match unmark(state_dir, id) {
                Ok(()) => report.sessions_deleted += 1,
                Err(_) => report.errors += 1,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::Session;
    use serde_json::json;
    use spore_agent::SessionStore;

    #[test]
    fn expiry_is_exactly_seven_days_from_deletion_and_never_deletes_a_live_journal() {
        let root = tempfile::tempdir().unwrap();
        state::ensure_private_dir(&state::sessions_dir(root.path())).unwrap();
        let path = state::sessions_dir(root.path()).join("session1.jsonl");
        let mut journal = Session::create_new(&path).unwrap();
        journal
            .append(json!({"type":"session","workspace":"/work"}))
            .unwrap();
        mark(root.path(), "session1").unwrap();
        let deleted = deleted_at(root.path(), "session1").unwrap();
        let expiry = deleted + RETENTION;
        assert!(restorable(
            root.path(),
            "session1",
            expiry - Duration::from_secs(1)
        ));
        assert!(!restorable(root.path(), "session1", expiry));
        let mut report = crate::storage::Report::default();
        purge(root.path(), None, expiry, &mut report);
        assert_eq!(report.live_skipped, 1);
        assert!(path.exists());
        drop(journal);
        purge(root.path(), None, expiry, &mut report);
        assert_eq!(report.sessions_deleted, 1);
        assert!(report.bytes_freed > 0);
        assert!(!path.exists());
    }

    #[test]
    fn purge_removes_shadowed_legacy_journals_too() {
        let root = tempfile::tempdir().unwrap();
        state::ensure_private_dir(&state::sessions_dir(root.path())).unwrap();
        for directory in state::session_directories(root.path()) {
            let mut journal = Session::create_new(&directory.join("session1.jsonl")).unwrap();
            journal
                .append(json!({"type":"session","workspace":"/work"}))
                .unwrap();
        }
        let canonical_images = state::sessions_dir(root.path()).join("session1/images");
        let legacy_images = root.path().join("session1/images");
        fs::create_dir_all(&canonical_images).unwrap();
        fs::create_dir_all(&legacy_images).unwrap();
        fs::write(canonical_images.join("a.png"), b"canonical").unwrap();
        fs::write(legacy_images.join("b.png"), b"legacy").unwrap();
        mark(root.path(), "session1").unwrap();
        let expiry = deleted_at(root.path(), "session1").unwrap() + RETENTION;
        let mut report = crate::storage::Report::default();
        purge(root.path(), None, expiry, &mut report);
        assert_eq!(report.sessions_deleted, 1);
        assert_eq!(report.errors, 0);
        for directory in state::session_directories(root.path()) {
            assert!(!directory.join("session1.jsonl").exists());
        }
        assert!(!canonical_images.exists());
        assert!(!legacy_images.exists());
        assert!(!root.path().join("session1").exists());
    }

    #[cfg(unix)]
    #[test]
    fn purge_refuses_symlinked_or_unrelated_legacy_image_directories() {
        let root = tempfile::tempdir().unwrap();
        let external = root.path().join("external");
        fs::create_dir_all(&external).unwrap();
        fs::write(external.join("keep.bin"), b"keep").unwrap();
        let marker = root.path().join("session1");
        std::os::unix::fs::symlink(&external, &marker).unwrap();
        let mut journal = Session::create_new(&root.path().join("session1.jsonl")).unwrap();
        journal
            .append(json!({"type":"session","workspace":"/work"}))
            .unwrap();
        drop(journal);
        mark(root.path(), "session1").unwrap();
        let expiry = deleted_at(root.path(), "session1").unwrap() + RETENTION;
        let mut report = crate::storage::Report::default();
        purge(root.path(), None, expiry, &mut report);
        assert_eq!(report.sessions_deleted, 0);
        assert!(report.errors > 0);
        assert!(external.join("keep.bin").is_file());
        assert!(fs::symlink_metadata(&marker).is_ok());

        let root = tempfile::tempdir().unwrap();
        state::ensure_private_dir(&state::sessions_dir(root.path())).unwrap();
        let canonical = state::sessions_dir(root.path()).join("session1.jsonl");
        let mut journal = Session::create_new(&canonical).unwrap();
        journal
            .append(json!({"type":"session","workspace":"/work"}))
            .unwrap();
        drop(journal);
        fs::create_dir(root.path().join("session1")).unwrap();
        fs::write(root.path().join("session1/keep.txt"), b"unrelated").unwrap();
        mark(root.path(), "session1").unwrap();
        let expiry = deleted_at(root.path(), "session1").unwrap() + RETENTION;
        let mut report = crate::storage::Report::default();
        purge(root.path(), None, expiry, &mut report);
        assert_eq!(report.sessions_deleted, 0);
        assert!(report.errors > 0);
        assert_eq!(
            fs::read(root.path().join("session1/keep.txt")).unwrap(),
            b"unrelated"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_and_malformed_tombstones_never_resurrect_or_purge_sessions() {
        let root = tempfile::tempdir().unwrap();
        mark(root.path(), "session1").unwrap();
        let marker = path(root.path(), "session1");
        fs::write(&marker, b"invalid").unwrap();
        assert!(contains(root.path(), "session1"));
        assert!(!restorable(root.path(), "session1", SystemTime::now()));
        fs::remove_file(&marker).unwrap();
        let external = root.path().join("external");
        fs::write(&external, br#"{"deleted_at":0}"#).unwrap();
        std::os::unix::fs::symlink(&external, &marker).unwrap();
        let mut report = crate::storage::Report::default();
        purge(root.path(), None, SystemTime::now(), &mut report);
        assert_eq!(report.sessions_deleted, 0);
        assert!(external.exists());
        assert!(contains(root.path(), "session1"));
    }
}
