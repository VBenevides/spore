use spore_harness::{application::Application, config::Config};
#[tokio::test]
async fn new_sessions_use_sessions_and_legacy_root_journals_remain_resumable() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let config = Config {
        workspace: workspace.clone(),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Config::default()
    };
    let mut app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let id = app.snapshot()["session"].as_str().unwrap().to_owned();
    assert_eq!(id.len(), 8);
    assert!(id.bytes().all(|b| b.is_ascii_alphanumeric()));
    assert!(config.sessions_dir().join(format!("{id}.jsonl")).is_file());
    assert!(!config.state_dir.join(format!("{id}.jsonl")).exists());
    app.switch_session(None).await.unwrap();
    let fresh = app.snapshot()["session"].as_str().unwrap().to_owned();
    assert_ne!(fresh, id);
    assert!(
        config
            .sessions_dir()
            .join(format!("{fresh}.jsonl"))
            .is_file()
    );
    assert!(!config.state_dir.join(format!("{fresh}.jsonl")).exists());
    app.switch_session(Some(&id)).await.unwrap();
    assert_eq!(app.snapshot()["session"], id);
    app.shutdown().await.unwrap();
    drop(app);
    let legacy = "18abc-1234";
    use spore_agent::SessionStore;
    let legacy_path = config.state_dir.join(format!("{legacy}.jsonl"));
    let mut session = spore_harness::sessions::Session::open(&legacy_path).unwrap();
    session
        .append(serde_json::json!({"type":"session","workspace":workspace}))
        .unwrap();
    session
        .append(serde_json::json!({"type":"message","message":{"role":"user","text":"hi"}}))
        .unwrap();
    drop(session);
    let legacy_app = Application::open(
        config.clone(),
        std::env::current_exe().unwrap(),
        Some(legacy),
    )
    .await
    .unwrap();
    assert_eq!(legacy_app.snapshot()["session"], legacy);
    let sessions = legacy_app.list_sessions().unwrap();
    let legacy_entry = sessions
        .iter()
        .find(|session| session["id"] == legacy)
        .unwrap();
    assert_eq!(legacy_entry["path"], legacy_path.display().to_string());
    // The empty canonical session is not offered for resume.
    assert!(sessions.iter().all(|session| session["id"] != id));
    drop(legacy_app);
}
