use spore_harness::{
    application::Application,
    config::{Config, Profile},
};
use spore_policy::Mode;

async fn open(root: &std::path::Path) -> Application {
    let workspace = root.join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    Application::open(
        Config {
            workspace,
            state_dir: root.join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn yolo_drops_the_guard_and_the_denials_then_restores_them() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let before_mode = app.config.mode;
    let before_approvals = app.config.tool_approvals;
    let before_profile = app.config.profile;
    let before_backend = app.config.backend.clone();
    let before_network = app.config.web_network;
    let before_guard = app.policy_handle().read().unwrap().permission_mode();

    app.set_yolo(true).await.unwrap();
    assert!(app.yolo());
    assert_eq!(app.config.mode, Mode::Act);
    assert!(!app.config.tool_approvals, "YOLO runs with approvals off");
    assert!(
        app.config.deny_paths().0.deny_read.is_empty(),
        "E6: a YOLO session denies no path"
    );
    assert!(
        app.policy_handle()
            .read()
            .unwrap()
            .permission_mode()
            .is_none(),
        "E1: the guard no longer asks"
    );
    assert_eq!(app.config.backend, before_backend, "E7: the backend stays");
    assert_eq!(
        app.config.web_network, before_network,
        "E7: the network stays"
    );
    assert_eq!(
        app.config.profile, before_profile,
        "E4: the launch profile is unchanged"
    );

    app.set_yolo(false).await.unwrap();
    assert!(!app.yolo());
    assert_eq!(app.config.mode, before_mode, "E2: the mode returns");
    assert_eq!(
        app.config.tool_approvals, before_approvals,
        "E2: the approvals return"
    );
    assert!(
        !app.config.deny_paths().0.deny_read.is_empty(),
        "E2: the denials return"
    );
    assert_eq!(
        app.policy_handle().read().unwrap().permission_mode(),
        before_guard,
        "E2: the guard returns"
    );
    assert_eq!(app.config.profile, before_profile, "E4");
}

#[tokio::test]
async fn a_read_only_host_refuses_yolo_and_keeps_the_profile() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut config = Config {
        workspace: workspace.clone(),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    config.force_read_only_host("fixture reason");
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let before_mode = app.config.mode;
    let error = app.set_yolo(true).await.unwrap_err();
    assert!(
        error.contains("read-only host"),
        "E5: the refusal names the reason: {error}"
    );
    assert!(!app.yolo(), "E5: the latch stays off");
    assert_eq!(app.config.mode, before_mode, "E5: the profile stays");
    assert_eq!(app.config.profile, None);
}

#[test]
fn the_yolo_profile_is_the_unattended_profile() {
    // The settings toggle selects the same preset as `--profile yolo`.
    assert_eq!(Profile::parse("yolo").unwrap(), Profile::Yolo);
    assert_eq!(Profile::Yolo.mode(), Some(Mode::Act));
    assert_eq!(Profile::Yolo.tool_approvals(), Some(false));
    assert_eq!(Profile::Yolo.tools(), None, "every tool stays available");
}
