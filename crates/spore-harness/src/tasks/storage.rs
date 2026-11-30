use super::{Board, Saved};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub(super) struct Storage {
    path: PathBuf,
    _lock: File,
}
#[cfg(unix)]
fn private_directory(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    if !path.exists() {
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir()
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        return Err(io::Error::other(
            "task storage must be an owner-only directory",
        ));
    }
    File::open(path)?.sync_all()?;
    if let Some(parent) = path.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}
impl Storage {
    #[cfg(not(unix))]
    pub(super) fn open(_: &Path, _: &str) -> io::Result<(Self, Saved)> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "task storage requires verified owner-only filesystem permissions",
        ))
    }
    #[cfg(unix)]
    pub(super) fn open(root: &Path, session: &str) -> io::Result<(Self, Saved)> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
        let board = Board {
            session_id: session.into(),
            revision: 0,
            phases: vec![],
        };
        board.validate().map_err(io::Error::other)?;
        if !session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        {
            return Err(io::Error::other("invalid task session identity"));
        }
        let parent = root.join("tasks");
        private_directory(&parent)?;
        let directory = parent.join(session);
        private_directory(&directory)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(directory.join("lock"))?;
        if !lock.metadata()?.is_file()
            || lock.metadata()?.permissions().mode() & 0o077 != 0
            || lock.metadata()?.uid() != unsafe { libc::geteuid() }
        {
            return Err(io::Error::other("task lock must be a private regular file"));
        }
        lock.try_lock().map_err(io::Error::other)?;
        let storage = Self {
            path: directory.join("board.json"),
            _lock: lock,
        };
        let saved = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&storage.path)
        {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Saved {
                board,
                previous: None,
            },
            Err(error) => return Err(error),
            Ok(file) => {
                if !file.metadata()?.is_file()
                    || file.metadata()?.len() > 524_288
                    || file.metadata()?.permissions().mode() & 0o077 != 0
                    || file.metadata()?.uid() != unsafe { libc::geteuid() }
                {
                    return Err(io::Error::other(
                        "task board must be a private bounded file",
                    ));
                }
                let mut bytes = Vec::new();
                file.take(524_289).read_to_end(&mut bytes)?;
                if bytes.len() > 524_288 {
                    return Err(io::Error::other("task board exceeds size limit"));
                }
                let saved: Saved = serde_json::from_slice(&bytes).map_err(|_| {
                    io::Error::other("invalid task board; contents were not logged")
                })?;
                saved.board.validate().map_err(io::Error::other)?;
                if saved.board.session_id != session
                    || saved
                        .previous
                        .as_ref()
                        .is_some_and(|(revision, signature)| {
                            revision.checked_add(1) != Some(saved.board.revision)
                                || signature.len() != 64
                                || !signature.bytes().all(|byte| byte.is_ascii_hexdigit())
                        })
                {
                    return Err(io::Error::other(
                        "task board identity or receipt is invalid",
                    ));
                }
                saved
            }
        };
        Ok((storage, saved))
    }
    pub(super) fn save(&self, saved: &Saved) -> io::Result<()> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| io::Error::other("task board has no directory"))?;
        let bytes = serde_json::to_vec(saved).map_err(io::Error::other)?;
        if bytes.len() > 524_288 {
            return Err(io::Error::other("task board exceeds size limit"));
        }
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist(&self.path).map_err(|error| error.error)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    }
}
