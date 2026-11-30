use spore_harness::{
    config::Config,
    state::{self, DEFAULT_DIRECTORY, Search},
};
use std::path::{Path, PathBuf};

fn private_directory(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    std::fs::create_dir_all(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

#[test]
fn a_fresh_home_resolves_to_dot_spore_without_creating_it() {
    let home = tempfile::tempdir().unwrap();
    let resolved = Search {
        home: Some(home.path().into()),
        ..Default::default()
    }
    .resolve();
    assert_eq!(resolved, home.path().join(DEFAULT_DIRECTORY));
    assert!(!resolved.exists());
}

#[test]
fn an_existing_legacy_directory_is_used_in_place() {
    let home = tempfile::tempdir().unwrap();
    let legacy = private_directory(&home.path().join(".local").join("share"), "spore");
    let resolved = Search {
        home: Some(home.path().into()),
        ..Default::default()
    }
    .resolve();
    assert_eq!(resolved, legacy);
    assert!(!home.path().join(DEFAULT_DIRECTORY).exists());
}

#[test]
fn xdg_data_home_is_checked_before_the_home_legacy_fallback() {
    let home = tempfile::tempdir().unwrap();
    let xdg = tempfile::tempdir().unwrap();
    let xdg_state = private_directory(xdg.path(), "spore");
    let legacy = private_directory(&home.path().join(".local").join("share"), "spore");
    let resolved = Search {
        home: Some(home.path().into()),
        xdg_data_home: Some(xdg.path().into()),
        ..Default::default()
    }
    .resolve();
    assert_eq!(resolved, xdg_state);
    assert_ne!(resolved, legacy);
}

#[test]
fn an_existing_dot_spore_wins_over_both_legacy_directories() {
    let home = tempfile::tempdir().unwrap();
    let xdg = tempfile::tempdir().unwrap();
    let preferred = private_directory(home.path(), DEFAULT_DIRECTORY);
    private_directory(xdg.path(), "spore");
    private_directory(&home.path().join(".local").join("share"), "spore");
    let resolved = Search {
        home: Some(home.path().into()),
        xdg_data_home: Some(xdg.path().into()),
        ..Default::default()
    }
    .resolve();
    assert_eq!(resolved, preferred);
}

#[test]
fn an_explicit_value_wins_over_every_existing_directory() {
    let home = tempfile::tempdir().unwrap();
    let xdg = tempfile::tempdir().unwrap();
    let explicit = tempfile::tempdir().unwrap();
    private_directory(home.path(), DEFAULT_DIRECTORY);
    private_directory(xdg.path(), "spore");
    private_directory(&home.path().join(".local").join("share"), "spore");
    let resolved = Search {
        home: Some(home.path().into()),
        explicit: Some(explicit.path().into()),
        xdg_data_home: Some(xdg.path().into()),
    }
    .resolve();
    assert_eq!(resolved, explicit.path());
}

#[test]
fn config_defaults_to_the_resolved_state_directory() {
    assert_eq!(Config::default().state_dir, state::default_dir());
    let partial: Config = serde_json::from_str("{}").unwrap();
    assert_eq!(partial.state_dir, state::default_dir());
}

#[cfg(unix)]
#[test]
fn a_new_state_directory_is_created_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("nested").join("state");
    state::ensure_private_dir(&path).unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
        0
    );
}

#[cfg(unix)]
#[test]
fn an_existing_public_state_directory_is_rejected_without_changing_access() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("state");
    std::fs::create_dir(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let error = state::ensure_private_dir(&path).unwrap_err();
    assert!(error.to_string().contains("owner-only"));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[test]
fn a_file_at_the_state_path_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("state");
    std::fs::write(&path, b"not a directory").unwrap();
    let error = state::ensure_private_dir(&path).unwrap_err();
    assert!(error.to_string().contains("not a directory"));
}

#[cfg(unix)]
#[test]
fn ensure_layout_creates_private_sessions_agent_skills_and_auth() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let state_dir = root.path().join("nested").join("state");
    state::ensure_layout(&state_dir).unwrap();
    for name in [
        state::SESSIONS_DIRECTORY,
        state::AGENT_DIRECTORY,
        state::SKILLS_DIRECTORY,
        state::AUTH_DIRECTORY,
    ] {
        let path = state_dir.join(name);
        assert!(path.is_dir(), "{}", path.display());
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
            0,
            "{} must be owner-only",
            path.display()
        );
    }
}

#[test]
fn credential_store_migrates_a_legacy_root_file() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = root.path().join("state");
    state::ensure_layout(&state_dir).unwrap();
    let legacy = state_dir.join(state::AUTH_FILE);
    let contents = serde_json::to_vec(&serde_json::json!({
        "claude": {"type": "api_key", "key": "legacy-key"}
    }))
    .unwrap();
    std::fs::write(&legacy, &contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    let store = state::credential_store(&state_dir);
    assert_eq!(store.path(), state::auth_path(&state_dir));
    let accounts = store.accounts("claude").unwrap();
    assert_eq!(accounts.len(), 1);
    assert!(accounts[0].id.starts_with("account-"));
    assert!(matches!(
        &accounts[0].credential,
        spore_models::auth::Credential::ApiKey { key } if key.expose() == "legacy-key"
    ));
    assert_eq!(std::fs::read(&legacy).unwrap(), contents);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(state::auth_path(&state_dir))
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
        assert_eq!(
            std::fs::metadata(state::auth_dir(&state_dir))
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
    }
}

#[test]
fn prepare_state_seeds_config_without_overwriting_or_following_symlinks() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let state_dir = root.path().join("state");
    let mut config = Config {
        workspace,
        state_dir: state_dir.clone(),
        ..Default::default()
    };
    config.prepare_state().unwrap();
    assert_eq!(config.sessions_dir(), state_dir.join("sessions"));
    for name in [
        state::SESSIONS_DIRECTORY,
        state::AGENT_DIRECTORY,
        state::SKILLS_DIRECTORY,
        state::AUTH_DIRECTORY,
    ] {
        assert!(state_dir.join(name).is_dir(), "{name}");
    }
    let path = state::config_path(&state_dir);
    assert!(path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    let seeded = Config::load(&path).unwrap();
    assert_eq!(seeded.state_dir, config.state_dir);
    assert_eq!(seeded.workspace, config.workspace);

    std::fs::write(&path, b"backend: none\nmode: act\n").unwrap();
    let original = std::fs::read(&path).unwrap();
    let mut second = Config {
        workspace: config.workspace.clone(),
        state_dir: state_dir.clone(),
        ..Default::default()
    };
    second.prepare_state().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), original);

    #[cfg(unix)]
    {
        std::fs::remove_file(&path).unwrap();
        let target = root.path().join("target.yml");
        std::fs::write(&target, b"backend: none\n").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let mut third = Config {
            workspace: config.workspace.clone(),
            state_dir,
            ..Default::default()
        };
        third.prepare_state().unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"backend: none\n");
        assert!(
            std::fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}
