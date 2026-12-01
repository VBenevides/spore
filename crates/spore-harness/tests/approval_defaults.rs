use spore_harness::{application::Application, config::Config};
use spore_policy::approval_policy::Mode;

#[tokio::test]
async fn sessions_default_to_lax_and_preserve_explicit_policies() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    let executable = std::env::current_exe().unwrap();
    let mut app = Application::open(config.clone(), executable.clone(), None)
        .await
        .unwrap();
    assert_eq!(app.snapshot()["approval_policy"], "lax");
    app.switch_session(None).await.unwrap();
    assert_eq!(app.snapshot()["approval_policy"], "lax");
    for mode in [Mode::Off, Mode::Strict] {
        app.set_approval_policy(mode).unwrap();
        drop(app);
        app = Application::open(config.clone(), executable.clone(), None)
            .await
            .unwrap();
        assert_eq!(app.snapshot()["approval_policy"], mode.as_str());
    }
}
