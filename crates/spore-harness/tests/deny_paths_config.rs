//! PERM-01: the configuration loads the hard denial lists and fails closed.
use serde_json::json;
use spore_harness::config::Config;
use spore_policy::approval_policy::Mode;
use spore_policy::deny_paths::{DenyPaths, FILE_NAME, save};
use spore_policy::guard::Guard;

/// The lists plus the rows that `Config::deny_paths` anchors to the state directory.
fn with_state_rows(base: &DenyPaths, state: &std::path::Path) -> DenyPaths {
    let state = state.to_string_lossy();
    let state = state.trim_end_matches('/');
    let mut paths = base.clone();
    for row in spore_policy::deny_paths::STATE_DENY_READ {
        paths.deny_read.push(format!("{state}/{row}"));
    }
    for row in spore_policy::deny_paths::STATE_DENY_WRITE {
        paths.deny_write.push(format!("{state}/{row}"));
    }
    paths
}

fn config(state: &std::path::Path, workspace: &std::path::Path) -> Config {
    Config {
        state_dir: state.to_path_buf(),
        workspace: workspace.to_path_buf(),
        ..Config::default()
    }
}

#[cfg(unix)]
fn write_private(path: &std::path::Path, bytes: &[u8], mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_missing_file_gives_the_built_in_defaults_and_no_notice() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (paths, notice) = config(state.path(), workspace.path()).deny_paths();
    assert_eq!(paths, with_state_rows(&DenyPaths::default(), state.path()));
    assert!(notice.is_none());
}

#[cfg(unix)]
#[test]
fn e16_a_public_invalid_oversized_or_symlinked_file_gives_the_defaults_with_a_notice() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let cfg = config(state.path(), workspace.path());
    let file = state.path().join(FILE_NAME);
    let cases: [(&str, Vec<u8>, u32); 4] = [
        ("public", b"{}".to_vec(), 0o644),
        ("invalid", b"not json".to_vec(), 0o600),
        ("empty", Vec::new(), 0o600),
        ("oversized", vec![b' '; 70_000], 0o600),
    ];
    for (label, bytes, mode) in cases {
        write_private(&file, &bytes, mode);
        let (paths, notice) = cfg.deny_paths();
        assert_eq!(
            paths,
            with_state_rows(&DenyPaths::default(), state.path()),
            "{label}: never an empty list"
        );
        assert!(
            notice
                .as_deref()
                .is_some_and(|text| text.contains("built-in defaults")),
            "{label}: {notice:?}"
        );
    }
    std::fs::remove_file(&file).unwrap();
    let target = state.path().join("elsewhere.json");
    std::fs::write(&target, b"{}").unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();
    let (paths, notice) = cfg.deny_paths();
    assert_eq!(
        paths,
        with_state_rows(&DenyPaths::default(), state.path()),
        "symlink"
    );
    assert!(notice.is_some());
}

#[cfg(unix)]
#[test]
fn e17_an_older_version_loads_and_a_newer_version_fails_closed() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let cfg = config(state.path(), workspace.path());
    let file = state.path().join(FILE_NAME);
    write_private(
        &file,
        json!({"version":0,"deny_read":["~/.only/**"],"deny_write":[],"allow_exceptions":[]})
            .to_string()
            .as_bytes(),
        0o600,
    );
    let (paths, notice) = cfg.deny_paths();
    assert_eq!(
        paths.deny_read.first().map(String::as_str),
        Some("~/.only/**"),
        "the saved row of the older file is kept"
    );
    assert!(
        !paths.deny_read.contains(&"~/.ssh/**".to_string()),
        "no default is added back"
    );
    assert!(notice.is_none());
    write_private(
        &file,
        json!({"version":9,"deny_read":[],"deny_write":[],"allow_exceptions":[]})
            .to_string()
            .as_bytes(),
        0o600,
    );
    let (paths, notice) = cfg.deny_paths();
    assert_eq!(paths, with_state_rows(&DenyPaths::default(), state.path()));
    assert!(notice.is_some());
}

#[test]
fn a_saved_user_list_is_the_list_the_guard_uses() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut paths = DenyPaths::default();
    paths.deny_read.push("**/secret-notes.txt".into());
    save(state.path(), &paths).unwrap();
    std::fs::write(workspace.path().join("secret-notes.txt"), "x").unwrap();
    let cfg = config(state.path(), workspace.path());
    let guard = Guard::new(cfg.guard_policy()).unwrap();
    for mode in [Mode::Off, Mode::Lax, Mode::Strict] {
        guard.set_approval_policy(mode);
        let decision = guard.check_file_tool("read", &json!({"path": "secret-notes.txt"}));
        assert!(
            matches!(&decision, spore_policy::guard::GuardDecision::Deny(_)),
            "{mode:?}: {decision:?}"
        );
    }
}

#[test]
fn the_guard_built_from_the_config_denies_a_workspace_env_file_even_when_approvals_are_off() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join(".env"), "SECRET=1").unwrap();
    std::fs::write(workspace.path().join(".env.example"), "SECRET=").unwrap();
    let cfg = config(state.path(), workspace.path());
    let guard = Guard::new(cfg.guard_policy()).unwrap();
    guard.set_approval_policy(Mode::Off);
    let denied = guard.check_file_tool("read", &json!({"path": ".env"}));
    assert!(
        matches!(denied, spore_policy::guard::GuardDecision::Deny(_)),
        "{denied:?}"
    );
    let allowed = guard.check_file_tool("read", &json!({"path": ".env.example"}));
    assert!(
        matches!(allowed, spore_policy::guard::GuardDecision::Allow),
        "{allowed:?}"
    );
}

#[test]
fn the_none_backend_keeps_the_hard_denial_although_it_allows_protected_reads() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join(".env"), "SECRET=1").unwrap();
    let mut cfg = config(state.path(), workspace.path());
    cfg.backend = "none".into();
    let policy = cfg.guard_policy();
    assert_eq!(
        policy.protected_read,
        spore_policy::guard::GuardAction::Allow,
        "the none backend still lowers the soft protected read"
    );
    let guard = Guard::new(policy).unwrap();
    for mode in [Mode::Off, Mode::Lax, Mode::Strict] {
        guard.set_approval_policy(mode);
        let decision = guard.check_file_tool("read", &json!({"path": ".env"}));
        assert!(
            matches!(decision, spore_policy::guard::GuardDecision::Deny(_)),
            "{mode:?}: {decision:?}"
        );
    }
    guard.set_approval_policy(Mode::Off);
    let outside = guard.check_file_tool("read", &json!({"path": "/etc/hostname"}));
    assert!(
        matches!(outside, spore_policy::guard::GuardDecision::Allow),
        "the none backend keeps an outside read allowed: {outside:?}"
    );
}

#[test]
fn a_state_directory_outside_the_home_still_hides_the_account_store_and_the_lists() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(state.path().join("auth")).unwrap();
    std::fs::write(state.path().join("auth/token"), "secret").unwrap();
    std::fs::write(state.path().join("config.yml"), "x: 1").unwrap();
    std::fs::write(state.path().join("path-permissions.json"), "{}").unwrap();
    let guard = Guard::new(config(state.path(), workspace.path()).guard_policy()).unwrap();
    for mode in [Mode::Off, Mode::Lax, Mode::Strict] {
        guard.set_approval_policy(mode);
        let token = state.path().join("auth/token");
        let decision = guard.check_file_tool("read", &json!({"path": token}));
        assert!(
            matches!(decision, spore_policy::guard::GuardDecision::Deny(_)),
            "{mode:?} auth: {decision:?}"
        );
        let lists = state.path().join("path-permissions.json");
        let write = guard.check_file_tool("write", &json!({"path": lists}));
        assert!(
            matches!(write, spore_policy::guard::GuardDecision::Deny(_)),
            "{mode:?} lists write: {write:?}"
        );
        let config = state.path().join("config.yml");
        let read = guard.check_file_tool("read", &json!({"path": config}));
        assert!(
            !matches!(read, spore_policy::guard::GuardDecision::Deny(_)),
            "{mode:?} config stays reachable: {read:?}"
        );
    }
}

#[test]
fn yolo_drops_every_path_denial() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut config = config(state.path(), workspace.path());
    let (before, notice) = config.deny_paths();
    assert!(before.deny_read.iter().any(|row| row == "~/.ssh/**"));
    assert!(notice.is_none());
    config.yolo = true;
    let (after, notice) = config.deny_paths();
    assert!(
        after.deny_read.is_empty() && after.deny_write.is_empty(),
        "E6: a YOLO session denies no path"
    );
    assert!(notice.is_none(), "E6: the flag is explicit, not a fallback");
}

#[test]
fn a_changed_deny_file_uses_the_new_rule_on_the_next_guard() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("notes.txt"), "text").unwrap();
    let cfg = config(state.path(), workspace.path());
    let mut paths = DenyPaths {
        deny_read: vec!["**/other.txt".into()],
        deny_write: Vec::new(),
        allow_exceptions: Vec::new(),
        writable_roots: Vec::new(),
    };
    save(state.path(), &paths).unwrap();
    let guard = Guard::new(cfg.guard_policy()).unwrap();
    guard.set_approval_policy(Mode::Off);
    assert!(matches!(
        guard.check_file_tool("read", &json!({"path": "notes.txt"})),
        spore_policy::guard::GuardDecision::Allow
    ));
    paths.deny_read = vec!["**/notes.txt".into()];
    save(state.path(), &paths).unwrap();
    let guard = Guard::new(cfg.guard_policy()).unwrap();
    guard.set_approval_policy(Mode::Off);
    assert!(matches!(
        guard.check_file_tool("read", &json!({"path": "notes.txt"})),
        spore_policy::guard::GuardDecision::Deny(_)
    ));
}

#[cfg(unix)]
#[test]
fn an_invalid_deny_file_keeps_the_default_denials() {
    use std::os::unix::fs::PermissionsExt;
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join(".env"), "SECRET=1").unwrap();
    let file = state.path().join(FILE_NAME);
    std::fs::write(&file, b"not json").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let cfg = config(state.path(), workspace.path());
    let guard = Guard::new(cfg.guard_policy()).unwrap();
    guard.set_approval_policy(Mode::Off);
    assert!(matches!(
        guard.check_file_tool("read", &json!({"path": ".env"})),
        spore_policy::guard::GuardDecision::Deny(_)
    ));
    assert!(matches!(
        guard.check_command("cat .env"),
        spore_policy::guard::GuardDecision::Deny(_)
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn guard_setup_opens_the_unchanged_deny_file_once() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut paths = DenyPaths::default();
    paths.deny_read.push("**/notes.txt".into());
    save(state.path(), &paths).unwrap();
    let cfg = config(state.path(), workspace.path());
    let file = state.path().join(FILE_NAME);
    let path = std::ffi::CString::new(file.to_str().unwrap()).unwrap();
    // SAFETY: the descriptor and path are valid for the watched file.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    assert!(fd >= 0);
    // SAFETY: fd is valid and path is a NUL-terminated path.
    let watch = unsafe { libc::inotify_add_watch(fd, path.as_ptr(), libc::IN_OPEN) };
    assert!(watch >= 0);
    let _ = cfg.deny_paths();
    for _ in 0..4 {
        let _ = cfg.guard_policy();
        let _ = cfg.deny_paths();
    }
    let mut count = 0usize;
    let mut buffer = [0u8; 4096];
    loop {
        // SAFETY: buffer is writable and fd was opened non-blocking.
        let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read <= 0 {
            break;
        }
        let mut offset = 0usize;
        while offset < read as usize {
            // SAFETY: the buffer contains complete inotify records.
            let event = unsafe {
                std::ptr::read_unaligned(buffer.as_ptr().add(offset).cast::<libc::inotify_event>())
            };
            if event.mask & libc::IN_OPEN != 0 {
                count += 1;
            }
            offset += std::mem::size_of::<libc::inotify_event>() + event.len as usize;
        }
    }
    // SAFETY: fd was created by inotify_init1 and is no longer needed.
    unsafe { libc::close(fd) };
    assert_eq!(count, 1);
}
