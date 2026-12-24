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
    assert!(
        app.remove_model("codex", "custom").is_err(),
        "E6: a symlinked catalog refuses a remove"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "sentinel");
    app.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_world_readable_catalog_is_refused_by_a_remove() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    app.add_model("codex", "kept-pair").unwrap();
    let path = workspace_catalog(root.path());
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert!(
        app.remove_model("codex", "kept-pair").is_err(),
        "E6: a 0644 catalog refuses a remove"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        bytes,
        "E6: the file is unchanged"
    );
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

#[tokio::test]
async fn a_removed_pair_leaves_the_other_pairs_in_the_catalog() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    app.add_model("claude", "remove-me").unwrap();
    app.add_model("codex", "keep-me").unwrap();
    let models = app.remove_model("claude", "remove-me").unwrap();
    assert!(
        models.iter().all(|entry| entry["id"] != "remove-me"),
        "E1: the selected pair is gone from the listing"
    );
    assert!(
        models
            .iter()
            .any(|entry| entry["provider"] == "codex" && entry["id"] == "keep-me"),
        "E1: the other pair stays"
    );
    let text = std::fs::read_to_string(workspace_catalog(root.path())).unwrap();
    assert!(!text.contains("remove-me"), "E1: the file drops the pair");
    assert!(
        text.contains("keep-me"),
        "E1: the file keeps the other pair"
    );
    assert_eq!(app.snapshot()["model"], serde_json::Value::Null);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn removing_the_last_pair_leaves_a_valid_empty_catalog() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    app.add_model("claude", "only-pair").unwrap();
    app.remove_model("claude", "only-pair").unwrap();
    let text = std::fs::read_to_string(workspace_catalog(root.path())).unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value, serde_json::json!({"version":1,"models":[]}), "E3");
    assert!(
        app.list_models()
            .unwrap()
            .iter()
            .all(|entry| entry["id"] != "only-pair"),
        "E3: the picker drops the pair"
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_unsaved_pair_is_refused_and_keeps_the_file() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    app.add_model("claude", "saved-pair").unwrap();
    let path = workspace_catalog(root.path());
    let bytes = std::fs::read(&path).unwrap();
    let error = app.remove_model("claude", "never-saved").unwrap_err();
    assert!(
        error.to_string().contains("claude / never-saved"),
        "E2: the refusal names the pair: {error}"
    );
    assert!(
        app.remove_model("unknown", "saved-pair").is_err(),
        "E4: an unknown provider is refused"
    );
    assert!(
        app.remove_model("codex", "saved-pair").is_err(),
        "E4: a pair under another provider is refused"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        bytes,
        "E4: the file is unchanged"
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_catalog_entry_without_an_origin_field_is_removable() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    std::fs::create_dir_all(root.path().join("work/.spore")).unwrap();
    write_private(
        &workspace_catalog(root.path()),
        br#"{"version":1,"models":[{"provider":"claude","model":"old-entry"}]}"#,
    );
    app.remove_model("claude", "old-entry").unwrap();
    let text = std::fs::read_to_string(workspace_catalog(root.path())).unwrap();
    assert!(
        !text.contains("old-entry"),
        "E8: an entry without an origin is removable"
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_capacity_and_byte_limits_hold_after_a_remove_and_an_add() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    for index in 0..128 {
        app.add_model("codex", &format!("custom-{index}")).unwrap();
    }
    app.remove_model("codex", "custom-0").unwrap();
    app.add_model("codex", "custom-refill").unwrap();
    assert!(
        app.add_model("claude", "too-many").is_err(),
        "E7: the 128-entry limit holds after a remove and an add"
    );
    let text = std::fs::read_to_string(workspace_catalog(root.path())).unwrap();
    assert!(text.len() as u64 <= 65_536, "E7: the 64 KiB limit holds");
    app.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_add_and_remove_keep_one_valid_catalog() {
    let root = tempfile::tempdir().unwrap();
    let mut seed = open(root.path()).await;
    for index in 0..8 {
        seed.add_model("codex", &format!("seed-{index}")).unwrap();
    }
    seed.shutdown().await.unwrap();
    drop(seed);
    let base = root.path().to_path_buf();
    let handles: Vec<_> = (0..2)
        .map(|side| {
            let base = base.clone();
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(async move {
                    let mut app = open_named(&base, &format!("state-{side}")).await;
                    for index in 0..4 {
                        if side == 0 {
                            app.add_model("codex", &format!("race-{index}")).unwrap();
                        } else {
                            let _ = app.remove_model("codex", &format!("seed-{index}"));
                        }
                    }
                    app.shutdown().await.unwrap();
                });
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    let text = std::fs::read_to_string(workspace_catalog(&base)).unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    let models = value["models"].as_array().unwrap();
    let mut pairs: Vec<(String, String)> = models
        .iter()
        .map(|entry| {
            (
                entry["provider"].as_str().unwrap().to_owned(),
                entry["model"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let before = pairs.len();
    pairs.sort();
    pairs.dedup();
    assert_eq!(before, pairs.len(), "E5: no duplicate pair");
    assert!(
        pairs.iter().any(|(_, id)| id == "race-0"),
        "E5: the concurrent add is stored"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(workspace_catalog(&base))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "E5: the rewritten file stays private"
        );
    }
}

async fn open_named(root: &Path, state: &str) -> Application {
    let workspace = root.join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    Application::open(
        Config {
            workspace,
            state_dir: root.join(state),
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
