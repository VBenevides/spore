use spore_harness::config::Config;
use spore_policy::guard::GuardAction;

#[test]
fn unsandboxed_home_workspace_keeps_write_mode_and_allows_host_reads() {
    let home = tempfile::tempdir().unwrap();
    let mut config = Config {
        workspace: home.path().into(),
        state_dir: home.path().join(".spore"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    config.prepare_state().unwrap();
    assert!(!config.read_only_host());
    let policy = config.guard_policy();
    assert_eq!(policy.outside_read, GuardAction::Allow);
    assert_eq!(policy.protected_read, GuardAction::Allow);
    config.force_read_only_host("explicit read-only request");
    let policy = config.guard_policy();
    assert_eq!(policy.outside_write, GuardAction::Deny);
    assert_eq!(policy.protected_read, GuardAction::Deny);
}

#[test]
fn sandboxed_home_workspace_still_refuses_to_mount_credentials() {
    let home = tempfile::tempdir().unwrap();
    let mut config = Config {
        workspace: home.path().into(),
        state_dir: home.path().join(".spore"),
        backend: "bubblewrap".into(),
        ..Default::default()
    };
    assert_eq!(
        config.prepare_state().unwrap_err().to_string(),
        "state and credentials cannot be inside mounted project roots"
    );
}
