//! Exact command forms are lowered to fixed argv, never interpreted by a shell.
use crate::{ExecutionError, ExecutionOutput, ExecutionProfile};
use serde::{Deserialize, Serialize};
use std::{
    path::{Component, Path},
    process::Stdio,
};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

const OS_RELEASE_PATH: &str = "/etc/os-release";
/// The longest deadline an inspection command accepts.
pub const MAX_INSPECTION_TIMEOUT_MS: u64 = 120_000;
const MAX_LIST_DIR_PATH: usize = 1024;
const MAX_SYSTEMCTL_UNIT: usize = 256;
const VISIBLE_LIMIT: usize = 32_768;
pub const LIST_DIR_ROOTS: [&str; 7] = ["/etc", "/proc", "/sys", "/var/log", "/usr", "/opt", "/srv"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Inspection {
    Pwd,
    GitStatus,
    GitDiffStat,
    Uname,
    #[serde(rename = "whoami")]
    WhoAmI,
    Id,
    OsRelease,
    DiskUsage,
    Memory,
    Uptime,
    Processes,
    ListDir {
        path: String,
    },
    SystemctlStatus {
        unit: String,
    },
}
pub fn classify(command: &str) -> Option<Inspection> {
    match command {
        "pwd" => Some(Inspection::Pwd),
        "git status --short" => Some(Inspection::GitStatus),
        "git diff --stat" => Some(Inspection::GitDiffStat),
        _ => None,
    }
}

/// `list_dir` may only enumerate fixed system roots. This lexical admission
/// check is followed by a no-symlink directory walk at the execution boundary.
pub fn validate_list_dir_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("path must not be empty".into());
    }
    if path.len() > MAX_LIST_DIR_PATH {
        return Err(format!(
            "path is {} bytes; the maximum is {MAX_LIST_DIR_PATH}",
            path.len()
        ));
    }
    if path.contains('\0') {
        return Err("path must not contain NUL".into());
    }
    if !Path::new(path).is_absolute() {
        return Err("path must be absolute".into());
    }
    if Path::new(path)
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("path must not contain .. components".into());
    }
    let allowed = LIST_DIR_ROOTS
        .iter()
        .any(|root| path == *root || path.starts_with(&format!("{root}/")));
    if !allowed {
        return Err(format!(
            "path must be inside one of: {}",
            LIST_DIR_ROOTS.join(", ")
        ));
    }
    Ok(())
}

/// `systemctl_status` accepts only a unit name, never another systemctl verb or
/// argument. The argv separator is a second defense, not the only one.
pub fn validate_systemctl_unit(unit: &str) -> Result<(), String> {
    if unit.is_empty() {
        return Err("unit must not be empty".into());
    }
    if unit.len() > MAX_SYSTEMCTL_UNIT {
        return Err(format!(
            "unit is {} bytes; the maximum is {MAX_SYSTEMCTL_UNIT}",
            unit.len()
        ));
    }
    if !unit.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'@' | b'-' | b':')
    }) {
        return Err("unit may contain only ASCII letters, digits, and _ . @ - :".into());
    }
    Ok(())
}

/// Pin each ancestor while walking. Refuse symlinks, including procfs magic
/// links, rather than checking a pathname and reopening it after validation.
#[cfg(target_os = "linux")]
fn open_list_directory(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    };
    let mut directory = std::fs::File::open("/")?;
    for component in path.components() {
        let Component::Normal(name) = component else {
            continue;
        };
        let name = std::ffi::CString::new(name.as_bytes())?;
        // SAFETY: the directory and NUL-terminated name remain live during openat.
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: openat returned a new owned descriptor.
        directory = unsafe { std::fs::File::from_raw_fd(fd) };
    }
    Ok(directory)
}

fn read_capped(path: &Path, limit: usize) -> std::io::Result<(String, bool)> {
    use std::io::Read as _;
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    Ok((String::from_utf8_lossy(&bytes).into_owned(), truncated))
}

fn os_release_output(path: &Path) -> ExecutionOutput {
    match read_capped(path, VISIBLE_LIMIT) {
        Ok((stdout, truncated)) => ExecutionOutput {
            stdout,
            stderr: String::new(),
            exit_code: 0,
            truncated,
        },
        Err(error) => ExecutionOutput {
            stdout: String::new(),
            stderr: format!("cannot read {}: {error}", path.display()),
            exit_code: 1,
            truncated: false,
        },
    }
}

fn git_command() -> Command {
    let mut command = Command::new("/usr/bin/git");
    command.args([
        "--no-pager",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
    ]);
    command
}

pub(crate) async fn run(
    profile: &ExecutionProfile,
    inspection: Inspection,
    timeout: u64,
    cancel: CancellationToken,
    lifetime: CancellationToken,
) -> Result<ExecutionOutput, ExecutionError> {
    if !(1..=MAX_INSPECTION_TIMEOUT_MS).contains(&timeout) {
        return Err(ExecutionError::Denied("invalid inspection deadline".into()));
    }
    if cancel.is_cancelled() || lifetime.is_cancelled() {
        return Err(ExecutionError::Cancelled);
    }
    if let Inspection::ListDir { path } = &inspection {
        validate_list_dir_path(path).map_err(|reason| {
            ExecutionError::Denied(format!("list_dir path {path:?} is not allowed: {reason}"))
        })?;
    }
    if let Inspection::SystemctlStatus { unit } = &inspection {
        validate_systemctl_unit(unit).map_err(|reason| {
            ExecutionError::Denied(format!(
                "systemctl_status unit {unit:?} is not allowed: {reason}"
            ))
        })?;
    }
    // Keep the descriptor alive until the child has finished. Its working
    // directory pins the admitted inode even if an ancestor is replaced.
    #[cfg(target_os = "linux")]
    let list_directory = if let Inspection::ListDir { path } = &inspection {
        Some(open_list_directory(Path::new(path)).map_err(|error| {
            ExecutionError::Denied(format!("cannot safely open list_dir directory: {error}"))
        })?)
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    if matches!(&inspection, Inspection::ListDir { .. }) {
        return Err(ExecutionError::Denied(
            "safe list_dir is unavailable on this platform".into(),
        ));
    }
    let mut command = match inspection {
        Inspection::Pwd => {
            let mut command = Command::new("/usr/bin/pwd");
            command.arg("-P");
            command
        }
        Inspection::GitStatus => {
            let mut command = git_command();
            command.args([
                "status",
                "--short",
                "--untracked-files=no",
                "--ignore-submodules=all",
            ]);
            command
        }
        Inspection::GitDiffStat => {
            let mut command = git_command();
            command.args([
                "diff",
                "--stat",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=all",
            ]);
            command
        }
        Inspection::Uname => {
            let mut command = Command::new("/usr/bin/uname");
            command.arg("-a");
            command
        }
        Inspection::WhoAmI => Command::new("/usr/bin/whoami"),
        Inspection::Id => Command::new("/usr/bin/id"),
        Inspection::OsRelease => {
            return Ok(os_release_output(Path::new(OS_RELEASE_PATH)));
        }
        Inspection::DiskUsage => {
            let mut command = Command::new("/usr/bin/df");
            command.arg("-h");
            command
        }
        Inspection::Memory => {
            let mut command = Command::new("/usr/bin/free");
            command.arg("-h");
            command
        }
        Inspection::Uptime => Command::new("/usr/bin/uptime"),
        Inspection::Processes => {
            let mut command = Command::new("/usr/bin/ps");
            command.args(["-eo", "pid,ppid,user,stat,%cpu,%mem,comm", "--sort=-%cpu"]);
            command
        }
        Inspection::ListDir { .. } => {
            let mut command = Command::new("/usr/bin/ls");
            command.args(["-la", "--", "."]);
            command
        }
        Inspection::SystemctlStatus { unit } => {
            let mut command = Command::new("/usr/bin/systemctl");
            command.args(["status", "--no-pager", "--", unit.as_str()]);
            command
        }
    };
    let home =
        crate::process::private_directory_in(profile.scratch.as_deref(), "spore-inspection-")?;
    command
        .current_dir(&profile.workspace)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null());
    #[cfg(target_os = "linux")]
    if let Some(directory) = &list_directory {
        use std::os::fd::AsRawFd;
        command.current_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()));
    }
    // Deliberately ignore profile environment overrides for inspection commands.
    crate::process::supervise(
        command,
        timeout.min(10_000),
        cancel,
        lifetime,
        VISIBLE_LIMIT,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn list_dir_pins_ancestors_and_refuses_links() {
        use std::os::{fd::AsRawFd, unix::fs::symlink};
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("external-secret-name"), "x").unwrap();
        std::fs::create_dir(root.path().join("inside")).unwrap();
        std::fs::write(root.path().join("inside/ordinary-name"), "x").unwrap();
        let pinned = open_list_directory(&root.path().join("inside")).unwrap();
        std::fs::rename(root.path().join("inside"), root.path().join("old")).unwrap();
        symlink(outside.path(), root.path().join("inside")).unwrap();
        assert!(open_list_directory(&root.path().join("inside")).is_err());
        symlink(root.path().join("missing"), root.path().join("dangling")).unwrap();
        assert!(open_list_directory(&root.path().join("dangling")).is_err());
        std::fs::write(root.path().join("not-a-directory"), "x").unwrap();
        assert!(open_list_directory(&root.path().join("not-a-directory")).is_err());
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let denied = root.path().join("inaccessible");
            std::fs::create_dir(&denied).unwrap();
            std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o0)).unwrap();
            let error = open_list_directory(&denied).unwrap_err();
            std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        }
        let output = Command::new("/usr/bin/ls")
            .arg("-la")
            .arg(".")
            .current_dir(format!("/proc/self/fd/{}", pinned.as_raw_fd()))
            .env_clear()
            .output()
            .await
            .unwrap();
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("ordinary-name"));
        assert!(!text.contains("external-secret-name"));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn proc_root_aliases_are_refused_and_ordinary_directories_still_list() {
        for path in [
            "/proc/self/root",
            "/proc/self/cwd",
            "/proc/thread-self/root",
        ] {
            assert!(validate_list_dir_path(path).is_ok());
            let result = run(
                &ExecutionProfile::default(),
                Inspection::ListDir { path: path.into() },
                1000,
                CancellationToken::new(),
                CancellationToken::new(),
            )
            .await;
            assert!(
                matches!(result, Err(ExecutionError::Denied(_))),
                "{path}: {result:?}"
            );
        }
        let profile = ExecutionProfile {
            workspace: std::env::current_dir().unwrap(),
            ..Default::default()
        };
        let output = run(
            &profile,
            Inspection::ListDir {
                path: "/etc".into(),
            },
            1000,
            CancellationToken::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(output.exit_code, 0, "{}", output.stderr);
        assert!(!output.stdout.is_empty());
    }

    #[test]
    fn list_dir_accepts_only_system_roots() {
        for path in [
            "/etc",
            "/etc/nginx/nginx.conf",
            "/proc/self",
            "/sys/class",
            "/var/log",
            "/usr/bin",
            "/opt/app",
            "/srv/data",
        ] {
            assert!(validate_list_dir_path(path).is_ok(), "rejected {path:?}");
        }
        for path in [
            "",
            "/",
            "/home/user",
            "/root",
            "/tmp",
            "/workspace",
            "/etc/../home/user",
            "../etc",
            "etc",
            "/etc/passwd\0",
            "/etcfoo",
        ] {
            assert!(validate_list_dir_path(path).is_err(), "accepted {path:?}");
        }
        let long = format!("/etc/{}", "a".repeat(MAX_LIST_DIR_PATH));
        assert!(long.len() > MAX_LIST_DIR_PATH);
        assert!(validate_list_dir_path(&long).is_err());
    }

    #[test]
    fn systemctl_units_allow_only_name_characters() {
        for unit in [
            "nginx.service",
            "ssh.service",
            "getty@tty1.service",
            "a_b-c:d@e.f",
        ] {
            assert!(validate_systemctl_unit(unit).is_ok(), "rejected {unit:?}");
        }
        for unit in [
            "",
            "nginx service",
            "nginx.service;id",
            "$(id)",
            "nginx/../other.service",
            "nginx.service\n",
            "nginx.service\t",
            "/bin/sh",
        ] {
            assert!(validate_systemctl_unit(unit).is_err(), "accepted {unit:?}");
        }
        let too_long = "a".repeat(MAX_SYSTEMCTL_UNIT + 1);
        assert!(validate_systemctl_unit(&too_long).is_err());
        assert!(validate_systemctl_unit(&"a".repeat(MAX_SYSTEMCTL_UNIT)).is_ok());
    }

    #[test]
    fn os_release_is_capped_and_reports_read_failures() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("os-release");
        std::fs::write(&path, "NAME=Spore\nVERSION=1\n").unwrap();
        let output = os_release_output(&path);
        assert_eq!(output.exit_code, 0);
        assert_eq!(output.stdout, "NAME=Spore\nVERSION=1\n");
        assert!(output.stderr.is_empty());
        assert!(!output.truncated);

        std::fs::write(&path, "a".repeat(VISIBLE_LIMIT + 4096)).unwrap();
        let output = os_release_output(&path);
        assert_eq!(output.exit_code, 0);
        assert_eq!(output.stdout.len(), VISIBLE_LIMIT);
        assert!(output.truncated);

        let output = os_release_output(&directory.path().join("missing"));
        assert_eq!(output.exit_code, 1);
        assert!(output.stdout.is_empty());
        assert!(output.stderr.contains("cannot read"));
    }
}
