//! A stored per-session backend is used when the session reopens, which is what
//! the server does after `/sandbox` and when it resumes a session.
use spore_harness::application::Application;
use spore_harness::config::Config;
use spore_harness::session_scope;

fn config(root: &std::path::Path) -> Config {
    Config {
        workspace: root.join("work"),
        state_dir: root.join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        mode: spore_policy::Mode::Act,
        ..Default::default()
    }
}

/// Open, keep the identifier, and close so the journal lock is released.
async fn first_open(root: &std::path::Path) -> String {
    std::fs::create_dir_all(root.join("work")).unwrap();
    let worker = std::env::current_exe().unwrap();
    let mut app = Application::open(config(root), worker, None).await.unwrap();
    let id = app.session_id().to_owned();
    assert_eq!(app.environment_backend(), "none");
    app.shutdown().await.unwrap();
    drop(app);
    id
}

#[tokio::test]
async fn a_session_reopens_with_the_configured_backend() {
    let root = tempfile::tempdir().unwrap();
    let id = first_open(root.path()).await;
    let worker = std::env::current_exe().unwrap();
    let mut app = Application::open(config(root.path()), worker, Some(&id))
        .await
        .unwrap();
    assert_eq!(app.session_id(), id, "the same session is resumed");
    assert_eq!(app.environment_backend(), "none");
    assert_eq!(app.effective_backend(), "none");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_stored_backend_is_read_before_the_environment_starts() {
    let root = tempfile::tempdir().unwrap();
    let id = first_open(root.path()).await;
    session_scope::write(&root.path().join("state"), &id, Some("bubblewrap")).unwrap();
    // The choice is visible before any backend starts, so the server can tell
    // that this session needs a new environment.
    assert_eq!(
        session_scope::backend(&root.path().join("state"), &id).as_deref(),
        Some("bubblewrap")
    );
}

#[tokio::test]
async fn an_unknown_stored_backend_keeps_the_configured_one() {
    let root = tempfile::tempdir().unwrap();
    let id = first_open(root.path()).await;
    let dir = root.path().join("state").join("sessions").join(&id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("scope.json"), br#"{"backend":"yolo"}"#).unwrap();
    let worker = std::env::current_exe().unwrap();
    let mut app = Application::open(config(root.path()), worker, Some(&id))
        .await
        .unwrap();
    assert_eq!(
        app.environment_backend(),
        "none",
        "a damaged file never changes the backend"
    );
    app.shutdown().await.unwrap();
}
