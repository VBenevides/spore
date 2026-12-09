//! Per-session sandbox backend.
//!
//! The choice lives beside the session journal, so a resumed session keeps the
//! backend it started with while another session can use a different one. A
//! missing or unreadable file means no override: the configured backend runs.
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// Every backend name the configuration accepts.
pub const BACKENDS: [&str; 4] = ["none", "bubblewrap", "docker", "podman"];

const FILE: &str = "scope.json";

/// The stored override for one session.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    /// `None` means the configured backend runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
}

/// Accept only a known backend name.
pub fn parse_backend(value: &str) -> Option<&'static str> {
    BACKENDS.iter().find(|name| **name == value).copied()
}

/// A session identity is a flat directory name. Anything else is refused, so a
/// stored file never leaves the sessions directory.
fn session_dir(state_dir: &Path, session: &str) -> Option<PathBuf> {
    let valid = !session.is_empty()
        && session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    valid.then(|| crate::state::sessions_dir(state_dir).join(session))
}

/// Path of the stored override for one session, when the identity is valid.
pub fn path(state_dir: &Path, session: &str) -> Option<PathBuf> {
    session_dir(state_dir, session).map(|dir| dir.join(FILE))
}

/// Read the stored override. An absent, unreadable, or invalid file is no
/// override, so a damaged file never changes the backend by accident.
pub fn read(state_dir: &Path, session: &str) -> Scope {
    let Some(path) = path(state_dir, session) else {
        return Scope::default();
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return Scope::default();
    };
    let Ok(scope) = serde_json::from_slice::<Scope>(&bytes) else {
        return Scope::default();
    };
    match scope.backend.as_deref() {
        Some(name) => match parse_backend(name) {
            Some(name) => Scope {
                backend: Some(name.to_owned()),
            },
            None => Scope::default(),
        },
        None => Scope::default(),
    }
}

/// Effective backend for one session, when one is stored.
pub fn backend(state_dir: &Path, session: &str) -> Option<String> {
    read(state_dir, session).backend
}

/// Store the override. `None` removes the file, so the configured backend
/// applies again. The write is atomic and the file is owner-only.
pub fn write(state_dir: &Path, session: &str, backend: Option<&str>) -> io::Result<()> {
    let path = path(state_dir, session)
        .ok_or_else(|| io::Error::other("session identity is not a valid directory name"))?;
    if backend.is_none() {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        };
    }
    let scope = Scope {
        backend: backend.map(str::to_owned),
    };
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("session directory is missing"))?;
    crate::state::ensure_private_dir(dir)?;
    let bytes = serde_json::to_vec_pretty(&scope)
        .map_err(|error| io::Error::other(format!("session scope is not serializable: {error}")))?;
    let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    std::io::Write::write_all(&mut temporary, &bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(&path).map_err(|error| error.error)?;
    std::fs::File::open(dir)?.sync_all()
}
