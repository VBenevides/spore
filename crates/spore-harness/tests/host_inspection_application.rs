use serde_json::json;
use spore_harness::{application::Application, config::Config};
use spore_policy::Mode;
use spore_policy::guard::{Guard, GuardDecision};
use std::path::{Path, PathBuf};

fn workspace(root: &Path) -> PathBuf {
    let path = root.join("work");
    std::fs::create_dir_all(&path).unwrap();
    path
}

async fn open(config: Config) -> Application {
    Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap()
}

#[tokio::test]
async fn forced_host_inspection_opens_without_a_provider_and_locks_act() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path());
    let mut config = Config {
        workspace: work.clone(),
        state_dir: work.join(".spore"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    config.force_read_only_host("fixture reason");

    let mut app = open(config).await;

    assert!(app.read_only_host());
    assert_eq!(app.read_only_reason(), Some("fixture reason"));
    let tools = app.registered_tools();
    assert!(tools.iter().any(|name| name == "read"));
    assert!(tools.iter().any(|name| name == "inspect"));

    let snapshot = app.snapshot();
    assert_eq!(snapshot["read_only_host"], json!(true));
    assert_eq!(snapshot["mode_locked"], json!(true));
    assert_eq!(snapshot["read_only_reason"], json!("fixture reason"));
    assert_eq!(snapshot["inspection_tools"], json!(["read", "inspect"]));

    assert!(app.set_mode_checked(Mode::Act).is_err());
    assert!(app.set_mode_checked(Mode::Ask).is_ok());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn forced_host_inspection_keeps_tools_read_only_when_user_changes_approval() {
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path());
    let mut config = Config {
        workspace: work.clone(),
        state_dir: work.join(".spore"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    config.force_read_only_host("fixture reason");
    config.prepare_state().unwrap();
    spore_harness::approval_policy::save(
        &config.state_dir,
        spore_policy::approval_policy::Mode::Off,
    )
    .unwrap();
    std::fs::create_dir_all(work.join(".ssh")).unwrap();
    std::fs::write(work.join(".ssh/id_rsa"), "secret\n").unwrap();
    std::fs::write(work.join(".env"), "TOKEN=secret\n").unwrap();
    std::fs::write(config.state_dir.join("auth/auth.json"), "{}\n").unwrap();

    let mut app = open(config).await;
    assert!(app.read_only_host());
    assert_eq!(app.snapshot()["approval_policy"], json!("off"));

    let guard = Guard::new(app.config.guard_policy()).unwrap();
    guard.set_approval_policy(spore_policy::approval_policy::Mode::Strict);
    for blocked in [
        app.config.state_dir.join("auth/auth.json"),
        work.join(".ssh/id_rsa"),
        work.join(".env"),
    ] {
        let decision = guard.check_file_tool(
            "read",
            &json!({ "path": blocked.to_string_lossy().into_owned() }),
        );
        assert!(
            matches!(decision, GuardDecision::Ask(_) | GuardDecision::Deny(_)),
            "expected ask or deny for {}: {decision:?}",
            blocked.display()
        );
    }
    app.set_approval_policy(spore_policy::approval_policy::Mode::Lax)
        .unwrap();
    assert_eq!(app.snapshot()["approval_policy"], "lax");
    assert_eq!(
        spore_harness::approval_policy::load(&app.config.state_dir),
        spore_policy::approval_policy::Mode::Lax
    );
    assert!(app.set_mode_checked(Mode::Act).is_err());
    assert_eq!(app.snapshot()["tools"], json!(["read", "inspect"]));
    app.set_approval_policy(spore_policy::approval_policy::Mode::Strict)
        .unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn normal_workspace_keeps_act_available() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        workspace: workspace(root.path()),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };

    let mut app = open(config).await;

    assert!(!app.read_only_host());
    assert_eq!(app.read_only_reason(), None);
    let snapshot = app.snapshot();
    assert_eq!(snapshot["read_only_host"], json!(false));
    assert_eq!(snapshot["mode_locked"], json!(false));
    assert_eq!(snapshot["inspection_tools"], json!([]));
    assert!(app.set_mode_checked(Mode::Act).is_ok());
    app.shutdown().await.unwrap();
}
