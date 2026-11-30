use spore_harness::{config::Config, settings_store::Store};
use spore_protocol::settings::Update;
use std::path::{Path, PathBuf};

fn private_dir() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    root
}

fn update(revision: u64, model: &str) -> Update {
    serde_json::from_value(serde_json::json!({
        "revision": revision,
        "changes": {"model": model}
    }))
    .unwrap()
}

/// Replace the private state directory with a regular file. The next write cannot create a
/// temporary file, which forces a directory-write failure without touching a user session.
fn sabotage(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap().to_path_buf();
    let moved = parent.with_extension("moved");
    std::fs::rename(&parent, &moved).unwrap();
    std::fs::write(&parent, b"not a directory").unwrap();
    moved
}

#[test]
fn a_failed_directory_write_keeps_the_previous_durable_settings() {
    let root = private_dir();
    let path = root.path().join("settings.json");
    let store = Store::new(path.clone());
    let saved = store.apply(&update(0, "saved")).unwrap();
    assert_eq!(saved.revision, 1);
    let before = std::fs::read(&path).unwrap();
    let moved = sabotage(&path);
    let error = store
        .apply(&update(saved.revision, "next"))
        .err()
        .expect("a directory write failure must be reported");
    // The failure is visible and preserves the last durable revision.
    assert!(!error.to_string().is_empty());
    std::fs::remove_file(path.parent().unwrap()).unwrap();
    std::fs::rename(&moved, path.parent().unwrap()).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let reloaded = Store::new(path.clone()).load().unwrap();
    assert_eq!(reloaded.revision, 1);
    assert!(!reloaded.values.contains_key("model"));
    let persisted = Config::load(&path.with_file_name("config.yml")).unwrap();
    assert_eq!(persisted.model.as_deref(), Some("saved"));
    // A later successful write still uses the next revision, so no state was fabricated.
    let next = store.apply(&update(1, "next")).unwrap();
    assert_eq!(next.revision, 2);
}

#[test]
fn a_missing_state_directory_is_created_private_and_no_temporary_file_leaks() {
    let root = private_dir();
    let nested = root.path().join("state").join("inner");
    let path = nested.join("settings.json");
    let store = Store::new(path.clone());
    let saved = store.apply(&update(0, "next")).unwrap();
    assert_eq!(saved.revision, 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&nested).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    let leftovers: Vec<_> = std::fs::read_dir(&nested)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| {
            !matches!(
                name.as_str(),
                "settings.json" | "settings.lock" | "config.yml"
            )
        })
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    let _ = Config::default();
}

#[test]
fn a_rejected_write_does_not_advance_the_revision() {
    let root = private_dir();
    let path = root.path().join("settings.json");
    let store = Store::new(path.clone());
    let saved = store.apply(&update(0, "saved")).unwrap();
    // An out-of-revision update is refused before any file write.
    assert!(store.apply(&update(0, "next")).is_err());
    let reloaded = store.load().unwrap();
    assert_eq!(reloaded.revision, saved.revision);
    assert!(!reloaded.values.contains_key("model"));
    let persisted = Config::load(&path.with_file_name("config.yml")).unwrap();
    assert_eq!(persisted.model.as_deref(), Some("saved"));
}
