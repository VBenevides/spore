//! Default state location and non-destructive legacy fallback.
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Preferred Linux harness directory below the user's home directory.
pub const DEFAULT_DIRECTORY: &str = ".spore";
/// Explicit environment override. CLI and configuration-file values remain more specific.
pub const ENVIRONMENT_OVERRIDE: &str = "SPORE_STATE_DIR";
/// Canonical new-session journal directory below the state directory.
pub const SESSIONS_DIRECTORY: &str = "sessions";
/// State-owned default HOME/TMPDIR for `none` backend shell commands.
pub const SHELL_DIRECTORY: &str = "shell";
/// Reserved application-owned directories created for later stages.
pub const AGENT_DIRECTORY: &str = "agent";
pub const SKILLS_DIRECTORY: &str = "skills";
/// Private directory holding the logged-in account store.
pub const AUTH_DIRECTORY: &str = "auth";
/// Credential store file below the auth directory.
pub const AUTH_FILE: &str = "auth.json";
/// Generated detached request documents below the state directory.
pub const REQUESTS_DIRECTORY: &str = "requests";
/// Seeded default configuration file below the state directory.
pub const CONFIG_FILE: &str = "config.yml";

/// Inputs for deterministic state-directory resolution.
#[derive(Clone, Debug, Default)]
pub struct Search {
    pub home: Option<PathBuf>,
    pub explicit: Option<PathBuf>,
    pub xdg_data_home: Option<PathBuf>,
}

impl Search {
    pub fn from_environment() -> Self {
        Self {
            home: nonempty("HOME").map(PathBuf::from),
            explicit: nonempty(ENVIRONMENT_OVERRIDE).map(PathBuf::from),
            xdg_data_home: nonempty("XDG_DATA_HOME").map(PathBuf::from),
        }
    }

    /// Resolve without creating or moving anything.
    ///
    /// Precedence: explicit environment value, an existing `~/.spore`, an existing legacy
    /// `XDG_DATA_HOME/spore` or `~/.local/share/spore`, then the new `~/.spore` default.
    /// Existing legacy data is used in place and never copied or deleted automatically.
    pub fn resolve(&self) -> PathBuf {
        if let Some(explicit) = &self.explicit {
            return explicit.clone();
        }
        if let Some(preferred) = self.home.as_ref().map(|home| home.join(DEFAULT_DIRECTORY))
            && preferred.exists()
        {
            return preferred;
        }
        for legacy in self.legacy_directories() {
            if legacy.exists() {
                return legacy;
            }
        }
        self.home
            .as_ref()
            .map(|home| home.join(DEFAULT_DIRECTORY))
            .unwrap_or_else(|| PathBuf::from(DEFAULT_DIRECTORY))
    }

    fn legacy_directories(&self) -> Vec<PathBuf> {
        let mut directories = Vec::new();
        if let Some(xdg) = &self.xdg_data_home {
            directories.push(xdg.join("spore"));
        }
        if let Some(home) = &self.home {
            let fallback = home.join(".local/share/spore");
            if !directories.contains(&fallback) {
                directories.push(fallback);
            }
        }
        directories
    }
}

fn nonempty(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}

pub fn default_dir() -> PathBuf {
    Search::from_environment().resolve()
}

/// Canonical directory for journals created by this version.
pub fn sessions_dir(state_dir: &Path) -> PathBuf {
    state_dir.join(SESSIONS_DIRECTORY)
}

/// State-owned default shell home for the `none` backend.
pub fn shell_dir(state_dir: &Path) -> PathBuf {
    state_dir.join(SHELL_DIRECTORY)
}

/// Default configuration location for the resolved state directory.
pub fn config_path(state_dir: &Path) -> PathBuf {
    state_dir.join(CONFIG_FILE)
}

/// Canonical directory holding the logged-in account store.
pub fn auth_dir(state_dir: &Path) -> PathBuf {
    state_dir.join(AUTH_DIRECTORY)
}

/// Canonical directory holding generated request documents.
pub fn requests_dir(state_dir: &Path) -> PathBuf {
    state_dir.join(REQUESTS_DIRECTORY)
}

/// Canonical credential store location for the resolved state directory.
pub fn auth_path(state_dir: &Path) -> PathBuf {
    auth_dir(state_dir).join(AUTH_FILE)
}

/// Credential store at the canonical location with a read-only fallback to the
/// legacy file directly below the state directory.
pub fn credential_store(state_dir: &Path) -> spore_models::auth::CredentialStore {
    spore_models::auth::CredentialStore::with_legacy(
        auth_path(state_dir),
        state_dir.join(AUTH_FILE),
    )
}

/// Directories searched for journals. The canonical `sessions/` directory is
/// first so it shadows same-identity legacy journals at the state root.
pub fn session_directories(state_dir: &Path) -> [PathBuf; 2] {
    [sessions_dir(state_dir), state_dir.to_path_buf()]
}

/// Resolve one journal identity. New journals live in `sessions/`; a missing
/// canonical file falls back to a legacy journal directly below the state root.
/// A missing identity resolves to the canonical path for fail-closed errors.
pub fn session_path(state_dir: &Path, session: &str) -> PathBuf {
    let canonical = sessions_dir(state_dir).join(format!("{session}.jsonl"));
    if canonical.is_file() {
        return canonical;
    }
    let legacy = state_dir.join(format!("{session}.jsonl"));
    if legacy.is_file() {
        return legacy;
    }
    canonical
}

/// Create the persistent state layout, validating every existing directory
/// instead of changing public permissions. Existing legacy contents are kept.
pub fn ensure_layout(state_dir: &Path) -> std::io::Result<()> {
    ensure_private_dir(state_dir)?;
    for name in [
        SESSIONS_DIRECTORY,
        AGENT_DIRECTORY,
        SKILLS_DIRECTORY,
        AUTH_DIRECTORY,
        REQUESTS_DIRECTORY,
    ] {
        ensure_private_dir(&state_dir.join(name))?;
    }
    Ok(())
}

/// Create the directory with owner-only permissions, or validate an existing one.
/// Existing public permissions are rejected rather than changed silently.
pub fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)?;
        }
        #[cfg(not(unix))]
        fs::create_dir_all(path)?;
    }
    if !path.is_dir() {
        return Err(std::io::Error::other("state path is not a directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
            return Err(std::io::Error::other(
                "existing state directory must be owner-only; permissions were not changed",
            ));
        }
    }
    Ok(())
}
