//! Ownership marker for a session scratch directory.
//!
//! A scratch directory holds the working data of one running session. The
//! cleanup must never remove it while a process uses it, and must remove it
//! after the process dies. A marker file names the owner with its process id and
//! its start time. The start time guards against a reused process id: a new
//! program with the same id has a different start time, so it does not keep a
//! dead session alive.
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

/// Name of the marker file inside a scratch directory.
pub const MARKER: &str = ".spore-owner";

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Owner {
    pid: u32,
    /// Field 22 of `/proc/<pid>/stat`, in clock ticks since boot.
    start: u64,
}

/// Start time of a process in clock ticks since boot, or `None` when the
/// process does not exist or `/proc` cannot be read.
fn start_time(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name can hold spaces, so read the fields after its last `)`.
    let rest = stat.rsplit_once(')')?.1;
    rest.split_whitespace().nth(19)?.parse().ok()
}

/// Write the marker for this process. The file is private to the owner.
pub fn claim(directory: &Path) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let pid = std::process::id();
    let owner = Owner {
        pid,
        start: start_time(pid).unwrap_or(0),
    };
    let text = serde_json::to_vec(&owner).map_err(io::Error::other)?;
    let target = directory.join(MARKER);
    let temporary = directory.join(format!("{MARKER}.tmp"));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)?;
    file.write_all(&text)?;
    file.sync_all()?;
    fs::rename(&temporary, target)
}

/// What the cleanup may conclude about a directory.
#[derive(Debug, PartialEq, Eq)]
pub enum State {
    /// A live process owns it. Never remove it.
    Live,
    /// The marker names a process that is gone, or one that reused its id.
    Dead,
    /// No marker, or one that cannot be read. The caller falls back to age.
    Unknown,
}

pub fn state(directory: &Path) -> State {
    let path = directory.join(MARKER);
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return State::Unknown;
    };
    if !metadata.is_file() || metadata.len() > 256 {
        return State::Unknown;
    }
    let Ok(bytes) = fs::read(&path) else {
        return State::Unknown;
    };
    let Ok(owner) = serde_json::from_slice::<Owner>(&bytes) else {
        return State::Unknown;
    };
    match start_time(owner.pid) {
        Some(start) if start == owner.start => State::Live,
        // The id is free, or a different program holds it now.
        _ => State::Dead,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claim_by_this_process_reads_as_live() {
        let root = tempfile::tempdir().unwrap();
        claim(root.path()).unwrap();
        assert_eq!(state(root.path()), State::Live);
    }

    #[test]
    fn no_marker_and_a_bad_marker_read_as_unknown() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(state(root.path()), State::Unknown);
        fs::write(root.path().join(MARKER), b"not json").unwrap();
        assert_eq!(state(root.path()), State::Unknown);
        fs::write(root.path().join(MARKER), vec![b'x'; 4096]).unwrap();
        assert_eq!(state(root.path()), State::Unknown, "an oversized marker");
    }

    #[test]
    fn a_marker_for_a_missing_process_reads_as_dead() {
        let root = tempfile::tempdir().unwrap();
        // Process ids stop below 2^22, so this one cannot exist.
        let owner = Owner {
            pid: u32::MAX - 1,
            start: 1,
        };
        fs::write(
            root.path().join(MARKER),
            serde_json::to_vec(&owner).unwrap(),
        )
        .unwrap();
        assert_eq!(state(root.path()), State::Dead);
    }

    #[test]
    fn a_reused_process_id_with_another_start_time_reads_as_dead() {
        let root = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let real = start_time(pid).expect("this process has a start time");
        let owner = Owner {
            pid,
            start: real.wrapping_add(1),
        };
        fs::write(
            root.path().join(MARKER),
            serde_json::to_vec(&owner).unwrap(),
        )
        .unwrap();
        assert_eq!(state(root.path()), State::Dead);
    }

    #[test]
    fn a_symlinked_marker_is_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let other = root.path().join("other");
        claim(root.path()).unwrap();
        fs::rename(root.path().join(MARKER), &other).unwrap();
        std::os::unix::fs::symlink(&other, root.path().join(MARKER)).unwrap();
        assert_eq!(state(root.path()), State::Unknown);
    }
}
