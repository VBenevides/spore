use spore_harness::{application::Application, config::Config};
use std::path::Path;

async fn open(root: &Path) -> Application {
    let workspace = root.join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    Application::open(
        Config {
            workspace,
            state_dir: root.join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            provider: Some(spore_models::http::Kind::Codex),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap()
}

fn workspace_catalog(root: &Path) -> std::path::PathBuf {
    root.join("work/.spore/models.json")
}

fn legacy_catalog(root: &Path) -> std::path::PathBuf {
    root.join("state/models.json")
}

fn write_private(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[tokio::test]
async fn added_pairs_are_private_durable_idempotent_and_do_not_change_billing_route() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let initial = app.snapshot();
    let models = app.add_model("claude", "custom-test-model").unwrap();
    assert!(
        models
            .iter()
            .any(|m| m["provider"] == "claude" && m["id"] == "custom-test-model")
    );
    assert_eq!(app.snapshot()["provider"], initial["provider"]);
    assert_eq!(app.snapshot()["model"], serde_json::Value::Null);

    let path = workspace_catalog(root.path());
    assert!(
        path.is_file(),
        "new models live in the workspace .spore dir"
    );
    assert!(!legacy_catalog(root.path()).exists());
    let bytes = std::fs::read(&path).unwrap();
    app.add_model("claude", "custom-test-model").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(app.add_model("unknown", "custom").is_err());
    assert!(app.add_model("codex", "bad model").is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    app.shutdown().await.unwrap();
    drop(app);

    let mut resumed = open(root.path()).await;
    let listed = resumed.list_models().unwrap();
    let entry = listed
        .iter()
        .find(|m| m["id"] == "custom-test-model")
        .expect("project model survives a restart");
    let label = entry["label"].as_str().unwrap();
    assert!(label.contains("project"), "{label}");
    assert!(label.contains("reasoning: unknown"), "{label}");
    assert!(label.contains("ctx ? / out ?"), "{label}");
    assert!(entry["context_tokens"].is_null());
    assert!(entry["output_tokens"].is_null());
    assert_eq!(entry["reasoning_efforts"], serde_json::json!([]));
    resumed.select_model("claude", "custom-test-model").unwrap();
    assert_eq!(resumed.snapshot()["model"], "custom-test-model");
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn catalog_failures_do_not_overwrite_existing_data_or_hide_read_errors() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    app.add_model("codex", "custom-test").unwrap();
    let path = workspace_catalog(root.path());
    let bytes = std::fs::read(&path).unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.path().join("work/.spore/.models.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(app.list_models().is_err());
    assert!(app.add_model("claude", "not-saved").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    drop(lock);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(app.list_models().is_err());
        assert!(app.add_model("claude", "not-saved").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    std::fs::write(&path, b"invalid-json").unwrap();
    assert!(app.list_models().is_err());
    assert!(app.add_model("codex", "not-saved").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"invalid-json");
    app.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn catalog_symlinks_cannot_overwrite_another_file() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let target = root.path().join("do-not-overwrite");
    std::fs::write(&target, "sentinel").unwrap();
    let spore = root.path().join("work/.spore");
    std::fs::create_dir(&spore).unwrap();
    std::os::unix::fs::symlink(&target, spore.join("models.json")).unwrap();
    assert!(app.list_models().is_err());
    assert!(app.add_model("codex", "custom").is_err());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "sentinel");
    app.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_spore_directory_cannot_redirect_catalog_writes() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let target = root.path().join("elsewhere");
    std::fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, root.path().join("work/.spore")).unwrap();
    assert!(app.add_model("codex", "custom").is_err());
    assert!(!target.join("models.json").exists());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn catalog_capacity_is_bounded_without_losing_saved_entries() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    for index in 0..128 {
        app.add_model("codex", &format!("custom-{index}")).unwrap();
    }
    let path = workspace_catalog(root.path());
    let bytes = std::fs::read(&path).unwrap();
    assert!(app.add_model("claude", "too-many").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(
        app.list_models()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == "custom-127")
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn legacy_state_catalog_is_read_and_merged_once() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    write_private(
        &legacy_catalog(root.path()),
        br#"{"version":1,"models":[{"provider":"codex","model":"legacy-model"}]}"#,
    );
    assert!(
        app.list_models()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == "legacy-model")
    );
    app.add_model("codex", "legacy-model").unwrap();
    let listed = app.list_models().unwrap();
    assert_eq!(
        listed
            .iter()
            .filter(|entry| entry["id"] == "legacy-model")
            .count(),
        1
    );
    assert!(workspace_catalog(root.path()).is_file());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn corrupt_legacy_catalog_is_rejected_before_a_workspace_write() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    write_private(&legacy_catalog(root.path()), b"not-json");
    assert!(app.add_model("codex", "new-model").is_err());
    assert!(
        !workspace_catalog(root.path()).exists(),
        "a late legacy read error must not leave a workspace write behind"
    );
    app.shutdown().await.unwrap();
}
