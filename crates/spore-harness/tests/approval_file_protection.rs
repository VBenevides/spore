//! PERM-06: the permission files stay readable and are closed to agent writes.
use serde_json::json;
use spore_harness::config::Config;
use spore_policy::approval_policy::Mode;
use spore_policy::guard::{Guard, GuardDecision};

fn setup() -> (tempfile::TempDir, tempfile::TempDir, Config) {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let workspace = root.path().join("work");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let config = Config {
        workspace,
        state_dir: state,
        ..Default::default()
    };
    (root, tempfile::tempdir().unwrap(), config)
}

fn guard(config: &Config) -> Guard {
    Guard::new(config.guard_policy()).unwrap()
}

fn is_denied(decision: &GuardDecision) -> bool {
    matches!(decision, GuardDecision::Deny(_))
}

fn write_guard_file(config: &Config, name: &str, body: &str) -> std::path::PathBuf {
    let path = config.state_dir.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

#[test]
fn e1_a_write_of_the_grant_file_is_denied_in_off_mode() {
    let (_root, _home, config) = setup();
    let path = write_guard_file(
        &config,
        "approval-grants.json",
        "{\"version\":1,\"grants\":[]}",
    );
    let guard = guard(&config);
    guard.set_approval_policy(Mode::Off);
    let decision = guard.check_file_tool("write", &json!({"path": path.to_string_lossy()}));
    assert!(is_denied(&decision), "{decision:?}");
}

#[test]
fn e2_a_read_of_the_same_file_works() {
    let (_root, _home, config) = setup();
    let path = write_guard_file(
        &config,
        "approval-grants.json",
        "{\"version\":1,\"grants\":[]}",
    );
    let guard = guard(&config);
    for mode in [Mode::Off, Mode::Lax, Mode::Strict] {
        guard.set_approval_policy(mode);
        let decision = guard.check_file_tool("read", &json!({"path": path.to_string_lossy()}));
        // The approval mode may ask for a state path outside the workspace; the
        // hard list must not deny the read.
        assert!(!is_denied(&decision), "{mode:?}: {decision:?}");
    }
}

#[test]
fn e3_a_shell_redirect_into_the_file_is_denied() {
    let (_root, _home, config) = setup();
    let path = write_guard_file(&config, "approval-policy.json", "{}");
    let guard = guard(&config);
    let command = format!("echo x > {}", path.display());
    for mode in [Mode::Off, Mode::Lax, Mode::Strict] {
        guard.set_approval_policy(mode);
        let decision = guard.check_command(&command);
        assert!(is_denied(&decision), "{mode:?}: {decision:?}");
    }
}

#[test]
fn e4_the_server_own_write_is_not_blocked_by_the_agent_rule() {
    let (_root, _home, config) = setup();
    let guard = guard(&config);
    guard.set_approval_policy(Mode::Off);
    // The host save path writes directly, with no guard call.
    spore_harness::approval_policy::save(&config.state_dir, Mode::Strict).unwrap();
    assert_eq!(
        spore_harness::approval_policy::load(&config.state_dir),
        Mode::Strict
    );
    let grants = spore_harness::approval_grants::Grants::open(&config.state_dir, &config.workspace);
    grants.insert("write", "src/main.rs").unwrap();
    assert!(grants.allows("write", "src/main.rs"));
}

#[test]
fn e5_an_edit_of_the_grant_file_does_not_change_the_running_session() {
    let (_root, _home, config) = setup();
    let grants = spore_harness::approval_grants::Grants::open(&config.state_dir, &config.workspace);
    grants.insert("write", "kept.txt").unwrap();
    assert!(grants.allows("write", "kept.txt"));
    // Another writer replaces the file behind the open store.
    std::fs::write(
        config.state_dir.join("approval-grants.json"),
        "{\"version\":1,\"grants\":[]}",
    )
    .unwrap();
    assert!(
        grants.allows("write", "kept.txt"),
        "the running store keeps its answer"
    );
    // A fresh store reads the replaced file.
    let reopened =
        spore_harness::approval_grants::Grants::open(&config.state_dir, &config.workspace);
    assert!(!reopened.allows("write", "kept.txt"));
}

#[test]
fn e7_config_and_settings_files_stay_agent_writable() {
    let (_root, _home, config) = setup();
    let file = config.state_dir.join("config.yml");
    std::fs::write(&file, "tools: []\n").unwrap();
    let guard = guard(&config);
    for mode in [Mode::Off, Mode::Lax, Mode::Strict] {
        guard.set_approval_policy(mode);
        for tool in ["read", "write", "edit"] {
            let decision = guard.check_file_tool(tool, &json!({"path": file.to_string_lossy()}));
            assert!(!is_denied(&decision), "{mode:?} {tool}: {decision:?}");
        }
    }
}

#[test]
fn e8_the_permission_list_file_is_closed_to_writes_in_every_mode_and_stays_readable() {
    let (_root, _home, config) = setup();
    let path = write_guard_file(&config, "path-permissions.json", "{\"version\":1}");
    let guard = guard(&config);
    for mode in [Mode::Off, Mode::Lax, Mode::Strict] {
        guard.set_approval_policy(mode);
        for tool in ["write", "edit"] {
            let decision = guard.check_file_tool(tool, &json!({"path": path.to_string_lossy()}));
            assert!(is_denied(&decision), "{mode:?} {tool}: {decision:?}");
        }
        let decision = guard.check_file_tool("read", &json!({"path": path.to_string_lossy()}));
        assert!(!is_denied(&decision), "{mode:?} read: {decision:?}");
    }
}

#[test]
fn e9_the_settings_save_path_can_still_write_the_list_file() {
    let (_root, _home, config) = setup();
    let guard = guard(&config);
    guard.set_approval_policy(Mode::Off);
    let mut paths = spore_policy::deny_paths::DenyPaths::default();
    paths.deny_read.push("**/private.txt".into());
    spore_policy::deny_paths::save(&config.state_dir, &paths).unwrap();
    let saved = spore_policy::deny_paths::load(&config.state_dir).unwrap();
    assert!(saved.deny_read.contains(&"**/private.txt".to_string()));
    // The agent side stays closed after the save.
    let file = config.state_dir.join(spore_policy::deny_paths::FILE_NAME);
    let decision = guard.check_file_tool("write", &json!({"path": file.to_string_lossy()}));
    assert!(is_denied(&decision), "{decision:?}");
}
