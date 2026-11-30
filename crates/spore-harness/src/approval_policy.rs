//! Durable approval-policy mode. Invalid state fails closed to Strict.
use serde::{Deserialize, Serialize};
use spore_policy::approval_policy::Mode;
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
};

const MAX_BYTES: u64 = 4_096;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    mode: Mode,
}

pub fn path(state_dir: &Path) -> PathBuf {
    state_dir.join("approval-policy.json")
}

/// Load the persisted mode. Missing state defaults to Lax; any invalid state
/// fails closed to Strict instead of blocking startup.
pub fn load(state_dir: &Path) -> Mode {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = match options.open(path(state_dir)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Mode::Lax,
        Err(_) => return Mode::Strict,
    };
    let Ok(metadata) = file.metadata() else {
        return Mode::Strict;
    };
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Mode::Strict;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Mode::Strict;
        }
    }
    let mut bytes = Vec::new();
    if file.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > MAX_BYTES {
        return Mode::Strict;
    }
    serde_json::from_slice::<Saved>(&bytes)
        .map(|saved| saved.mode)
        .unwrap_or(Mode::Strict)
}

/// Atomically replace the owner-only mode file.
pub fn save(state_dir: &Path, mode: Mode) -> io::Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(state_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    let saved = Saved { mode };
    std::io::Write::write_all(
        &mut temporary,
        &serde_json::to_vec(&saved).map_err(io::Error::other)?,
    )?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(path(state_dir))
        .map_err(|error| error.error)?;
    File::open(state_dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_state_defaults_to_lax_and_saved_modes_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(load(directory.path()), Mode::Lax);
        for mode in [Mode::Off, Mode::Lax, Mode::Strict] {
            save(directory.path(), mode).unwrap();
            assert_eq!(load(directory.path()), mode);
        }
    }

    #[cfg(unix)]
    fn owner_only(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[cfg(not(unix))]
    fn owner_only(_path: &Path) {}

    #[test]
    fn invalid_state_fails_closed() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(path(directory.path()), b"not json").unwrap();
        owner_only(&path(directory.path()));
        assert_eq!(load(directory.path()), Mode::Strict);
        std::fs::write(path(directory.path()), br#"{"mode":"unknown"}"#).unwrap();
        owner_only(&path(directory.path()));
        assert_eq!(load(directory.path()), Mode::Strict);
    }

    #[cfg(unix)]
    #[test]
    fn public_state_fails_closed() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(path(directory.path()), br#"{"mode":"lax"}"#).unwrap();
        std::fs::set_permissions(
            path(directory.path()),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert_eq!(load(directory.path()), Mode::Strict);
    }
}
