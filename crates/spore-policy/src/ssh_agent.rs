//! Explicit SSH-agent forwarding. Only a validated socket is shared, never its directory.
use crate::{ExecutionError, ExecutionProfile};
use std::path::PathBuf;

pub(crate) const SANDBOX_SOCKET: &str = "/run/spore-ssh-agent.sock";

/// Snapshot only public host-key entries, never comments, SSH configuration, or keys.
pub(crate) fn known_hosts(profile: &ExecutionProfile) -> Result<Option<Vec<u8>>, ExecutionError> {
    if profile.ssh_agent.is_none() {
        return Ok(None);
    }
    let denied = || ExecutionError::Denied("SSH known_hosts: invalid public host-key file".into());
    let home = profile
        .deny_home
        .clone()
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .ok_or_else(denied)?;
    if !home.is_absolute() {
        return Err(denied());
    }
    let home = home.canonicalize().map_err(|_| denied())?;
    if !home.is_absolute() {
        return Err(denied());
    }
    let source = home.join(".ssh/known_hosts");
    let metadata = match std::fs::symlink_metadata(&source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(denied()),
    };
    if !metadata.file_type().is_file() || metadata.len() > 1024 * 1024 {
        return Err(denied());
    }
    #[cfg(not(unix))]
    return Err(denied());
    #[cfg(unix)]
    {
        use std::io::Read;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0 {
            return Err(denied());
        }
        let source = source.canonicalize().map_err(|_| denied())?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&source)
            .map_err(|_| denied())?;
        let opened = file.metadata().map_err(|_| denied())?;
        if !opened.is_file()
            || opened.dev() != metadata.dev()
            || opened.ino() != metadata.ino()
            || opened.uid() != unsafe { libc::geteuid() }
            || opened.mode() & 0o022 != 0
        {
            return Err(denied());
        }
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| denied())?;
        if bytes.len() > 1024 * 1024 || bytes.contains(&0) {
            return Err(denied());
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| denied())?;
        let mut public = String::new();
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut fields = line.split_whitespace();
            let first = fields.next().ok_or_else(denied)?;
            let host = if matches!(first, "@cert-authority" | "@revoked") {
                fields.next().ok_or_else(denied)?
            } else {
                first
            };
            if host.starts_with('@') {
                return Err(denied());
            }
            let original_kind = fields.next().ok_or_else(denied)?;
            let kind = original_kind
                .strip_suffix("-cert-v01@openssh.com")
                .unwrap_or(original_kind);
            if !matches!(
                kind,
                "ssh-ed25519"
                    | "ssh-rsa"
                    | "ecdsa-sha2-nistp256"
                    | "ecdsa-sha2-nistp384"
                    | "ecdsa-sha2-nistp521"
                    | "sk-ssh-ed25519@openssh.com"
                    | "sk-ecdsa-sha2-nistp256@openssh.com"
                    | "sk-ssh-ed25519"
                    | "sk-ecdsa-sha2-nistp256"
            ) {
                return Err(denied());
            }
            let key = fields.next().ok_or_else(denied)?;
            if !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
            {
                return Err(denied());
            }
            if first.starts_with('@') {
                public.push_str(first);
                public.push(' ');
            }
            public.push_str(host);
            public.push(' ');
            public.push_str(original_kind);
            public.push(' ');
            public.push_str(key);
            public.push('\n');
        }
        Ok(Some(public.into_bytes()))
    }
}

/// Resolve an explicitly enabled agent socket and reject sources in shared roots.
/// No environment variable is consulted here: `None` always means disabled.
pub fn validate(profile: &ExecutionProfile) -> Result<Option<PathBuf>, ExecutionError> {
    let Some(source) = &profile.ssh_agent else {
        return Ok(None);
    };
    let denied = |reason: &str| ExecutionError::Denied(format!("SSH agent forwarding: {reason}"));
    if !source.is_absolute() {
        return Err(denied("socket path must be absolute and non-empty"));
    }
    #[cfg(not(unix))]
    {
        Err(denied("requires a Unix socket"))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let source = source
            .canonicalize()
            .map_err(|_| denied("socket is missing or cannot be resolved"))?;
        let metadata = source
            .metadata()
            .map_err(|_| denied("socket metadata is unavailable"))?;
        if !metadata.file_type().is_socket() {
            return Err(denied("source must be a Unix socket"));
        }
        if metadata.uid() != unsafe { libc::geteuid() } {
            return Err(denied("socket must be owned by the effective user"));
        }
        for root in std::iter::once(&profile.workspace)
            .chain(&profile.read_only_roots)
            .chain(&profile.writable_roots)
        {
            let root = root
                .canonicalize()
                .map_err(|_| denied("shared root cannot be resolved"))?;
            if source.starts_with(root) {
                return Err(denied(
                    "socket must be outside workspace, reference, and writable roots",
                ));
            }
        }
        Ok(Some(source))
    }
}

#[cfg(all(test, unix))]
#[path = "ssh_agent_tests.rs"]
mod tests;
