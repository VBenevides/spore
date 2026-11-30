use spore_harness::config::Config;

#[test]
fn state_cannot_be_exposed_through_a_workspace_or_reference_mount() {
    let root = tempfile::tempdir().unwrap();
    let mut config = Config {
        workspace: root.path().into(),
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    assert!(config.prepare_state().is_err());
    let work = tempfile::tempdir().unwrap();
    config.workspace = work.path().into();
    config.read_only_roots = vec![root.path().into()];
    assert!(config.prepare_state().is_err());
    config.read_only_roots.clear();
    config.prepare_state().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&config.state_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
    }
}
