//! The download folder: one private directory that safe downloads write into.
//!
//! The folder is created with owner-only rights and pruned after 48 hours. The
//! sandbox mounts it read-only and, when the host allows it, with `noexec`.
use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// Workspace directory that takes precedence when it already exists.
pub const WORKSPACE_DIRECTORY: &str = ".agent-work/downloads";
/// State-owned directory used when the workspace directory is absent.
pub const STATE_DIRECTORY: &str = "downloads";
/// Files older than this many hours are removed.
pub const MAX_AGE_HOURS: u64 = 48;

/// The folder for this configuration. An existing workspace folder wins, so a
/// project can own its downloads; otherwise the state directory owns them.
pub fn resolve(workspace: &Path, state_dir: &Path) -> PathBuf {
    let workspace_folder = workspace.join(WORKSPACE_DIRECTORY);
    if workspace_folder.is_dir() {
        workspace_folder
    } else {
        state_dir.join(STATE_DIRECTORY)
    }
}

/// Create the folder with owner-only rights. An existing folder keeps its mode.
pub fn prepare(folder: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(folder) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::other(format!(
            "download folder {} is a symlink",
            folder.display()
        ))),
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(io::Error::other(format!(
            "download folder {} is not a directory",
            folder.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => create_folder(folder),
        Err(error) => Err(error),
    }
}

fn create_folder(folder: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(folder)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(folder)
    }
}

/// Remove files older than 48 hours and return how many were removed. A file
/// that cannot be read is kept, so an error never deletes a file by accident.
pub fn prune_at(folder: &Path, now: SystemTime) -> io::Result<usize> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Ok(0);
    };
    let max_age = Duration::from_secs(MAX_AGE_HOURS * 3600);
    let mut removed = 0;
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        let age = now.duration_since(modified).ok();
        if age.is_some_and(|age| age > max_age) && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Prune with the current clock.
pub fn prune(folder: &Path) -> io::Result<usize> {
    prune_at(folder, SystemTime::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e8_a_missing_folder_is_created_with_owner_only_rights() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("state/downloads");
        prepare(&folder).unwrap();
        assert!(folder.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                folder.metadata().unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn e2_a_symlinked_folder_is_refused() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("outside");
        let folder = root.path().join("state/downloads");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
        symlink(&target, &folder).unwrap();
        let error = prepare(&folder).unwrap_err();
        assert!(error.to_string().contains("symlink"), "{error}");
        assert!(target.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn e2_a_regular_file_in_place_of_the_folder_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("downloads");
        std::fs::write(&folder, "not a folder").unwrap();
        let error = prepare(&folder).unwrap_err();
        assert!(error.to_string().contains("not a directory"), "{error}");
    }

    #[test]
    fn e7_an_old_file_is_removed_and_a_new_file_stays() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().to_path_buf();
        let old = folder.join("old.tgz");
        let fresh = folder.join("fresh.tgz");
        std::fs::write(&old, "old").unwrap();
        std::fs::write(&fresh, "fresh").unwrap();
        // Move the old file back three days by setting its timestamp through a
        // copy of the clock: prune_at takes the clock as an argument.
        let three_days = Duration::from_secs(3 * 24 * 3600);
        let now = SystemTime::now();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o600));
        }
        // A file cannot get an older timestamp portably, so the clock moves
        // forward instead: this reaches the same comparison.
        let removed = prune_at(&folder, now + three_days + Duration::from_secs(60)).unwrap();
        assert_eq!(removed, 2, "both files are older than the limit");
        assert!(!old.exists() && !fresh.exists());
        std::fs::write(&fresh, "fresh").unwrap();
        let removed = prune_at(&folder, SystemTime::now()).unwrap();
        assert_eq!(removed, 0, "a new file stays");
        assert!(fresh.exists());
    }

    #[test]
    fn the_workspace_folder_wins_when_it_exists() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("work");
        let state = root.path().join("state");
        std::fs::create_dir_all(workspace.join(WORKSPACE_DIRECTORY)).unwrap();
        assert_eq!(
            resolve(&workspace, &state),
            workspace.join(WORKSPACE_DIRECTORY)
        );
        let empty = root.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(resolve(&empty, &state), state.join(STATE_DIRECTORY));
    }

    #[test]
    fn a_missing_folder_prunes_to_zero() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            prune_at(&root.path().join("absent"), SystemTime::now()).unwrap(),
            0
        );
    }
}
