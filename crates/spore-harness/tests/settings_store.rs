use serde_json::json;
use spore_harness::{config::Config, settings_store::Store};
use spore_protocol::settings::Update;

fn update(revision: u64, changes: serde_json::Value) -> Update {
    serde_json::from_value(json!({"revision":revision,"changes":changes})).unwrap()
}

fn config_path(root: &std::path::Path) -> std::path::PathBuf {
    root.join("config.yml")
}

#[test]
fn backend_presets_persist_reset_and_replace_mixed_component_overrides() {
    use spore_agent::native::{Composition, PARTS, Source};
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("settings.json"));
    let mut config = Config {
        state_dir: root.path().into(),
        agent_backend: Composition {
            context: Some(Source::Pi),
            pi_sdk: Some("/unused/sdk".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    config.save_yaml(&config_path(root.path())).unwrap();
    for (revision, value, expected) in [
        (0, json!("spore-slim"), Source::Pi),
        (1, json!("spore-regular"), Source::Spore),
        (2, json!(null), Source::Spore),
        (3, json!("pi-rewrite"), Source::Pi),
        (4, json!("spore-native"), Source::Spore),
        (5, json!("pi-native"), Source::Pi),
    ] {
        store
            .apply(&update(revision, json!({"agent_backend":value})))
            .unwrap();
        config = Config::load(&config_path(root.path())).unwrap();
        assert_eq!(config.agent_backend.preset, expected);
        assert!(config.agent_backend.pi_sdk.is_none());
        for part in PARTS {
            assert_eq!(config.agent_backend.source(part), expected);
        }
        assert_eq!(
            serde_json::to_value(&config.agent_backend).unwrap(),
            serde_json::to_value(Composition {
                preset: expected,
                ..Default::default()
            })
            .unwrap()
        );
        let entry = Store::new(root.path().join("settings.json"))
            .snapshot(&config)
            .unwrap()
            .entries
            .into_iter()
            .find(|entry| entry.key == "agent_backend")
            .unwrap();
        let name = serde_json::to_value(expected).unwrap();
        assert_eq!(entry.value, name);
        assert_eq!(entry.saved, Some(name));
        assert!(!store.load().unwrap().values.contains_key("agent_backend"));
    }
}

#[test]
fn invalid_backend_values_fail_without_a_save_and_untrusted_changes_stay_rejected() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("settings.json"));
    for value in [
        json!(""),
        json!(false),
        json!(0),
        json!({}),
        json!({"preset":"spore-slim"}),
        json!("spore-slim "),
    ] {
        assert!(
            store
                .apply(&update(0, json!({"agent_backend":value})))
                .is_err()
        );
        assert!(!config_path(root.path()).exists());
        assert_eq!(store.load().unwrap().revision, 0);
    }
    let config = Config {
        provider: Some(spore_models::http::Kind::Codex),
        ..Default::default()
    };
    let change = update(0, json!({"agent_backend":"spore-slim"}));
    assert!(spore_harness::settings::authorize(&change, 0, false).is_err());
    assert!(spore_harness::settings_store::validate_config_update(&config, &change).is_ok());
    assert!(
        spore_harness::settings_store::validate_config_update(
            &config,
            &update(
                0,
                json!({"provider":"commandcode","agent_backend":"spore-slim"})
            )
        )
        .is_ok()
    );
}

#[test]
fn backend_changes_preserve_every_registered_provider_and_model() {
    for name in spore_protocol::providers::names() {
        let root = tempfile::tempdir().unwrap();
        let kind = serde_json::from_value(json!(name)).unwrap();
        let config = Config {
            provider: Some(kind),
            model: Some("selected-model".into()),
            state_dir: root.path().into(),
            ..Default::default()
        };
        config.save_yaml(&config_path(root.path())).unwrap();
        let store = Store::new(root.path().join("settings.json"));
        for (revision, preset) in ["spore-slim", "spore-regular"].into_iter().enumerate() {
            let change = update(revision as u64, json!({"agent_backend":preset}));
            spore_harness::settings_store::validate_config_update(&config, &change).unwrap();
            store.apply(&change).unwrap();
            let saved = Config::load(&config_path(root.path())).unwrap();
            assert_eq!(saved.provider, Some(kind), "{name}");
            assert_eq!(saved.model.as_deref(), Some("selected-model"), "{name}");
            assert_eq!(
                serde_json::to_value(saved.agent_backend.preset).unwrap(),
                preset
            );
        }
    }
}

#[test]
fn composer_line_numbers_persist_as_a_local_interface_setting() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("settings.json");
    let key = "interface.composer_line_numbers";
    assert_eq!(spore_protocol::settings::default_value(key), false);
    assert!(update(0, json!({key: "yes"})).validate().is_err());
    let changes = update(0, json!({key: true}));
    assert!(spore_protocol::settings::restart_keys(&changes.changes).is_empty());
    Store::new(path.clone()).apply(&changes).unwrap();
    let store = Store::new(path);
    assert_eq!(store.load().unwrap().values[key], true);
    // The credential summary of `snapshot` locks a file below `state_dir`. The
    // default state directory lives below HOME, which can be read-only.
    let config = Config {
        state_dir: root.path().join("state"),
        ..Config::default()
    };
    let snapshot = store.snapshot(&config).unwrap();
    let entry = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == key)
        .unwrap();
    assert_eq!(entry.value, true);
    assert_eq!(entry.kind, "boolean");
    store.apply(&update(1, json!({key: null}))).unwrap();
    assert!(!store.load().unwrap().values.contains_key(key));
}

#[test]
fn vim_composer_setting_persists_and_resets_without_engine_restart() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("settings.json");
    Store::new(path.clone())
        .apply(&update(0, json!({"interface.composer_mode":"vim"})))
        .unwrap();
    let store = Store::new(path);
    assert_eq!(
        store.load().unwrap().values["interface.composer_mode"],
        "vim"
    );
    let config = Config {
        state_dir: root.path().join("state"),
        ..Config::default()
    };
    let snapshot = store.snapshot(&config).unwrap();
    let entry = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == "interface.composer_mode")
        .unwrap();
    assert_eq!(entry.value, "vim");
    assert_eq!(entry.kind, "enum");
    store
        .apply(&update(1, json!({"interface.composer_mode":null})))
        .unwrap();
    assert!(
        !store
            .load()
            .unwrap()
            .values
            .contains_key("interface.composer_mode")
    );
}

#[test]
fn settings_are_atomic_private_revisioned_and_do_not_change_active_config() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("settings.json"));
    let config = Config::default();
    store
        .apply(&update(
            0,
            json!({"backend":"none","delegation_enabled":false,"model":"saved","interface.colors":false}),
        ))
        .unwrap();
    assert!(store.apply(&update(0, json!({"model":"stale"}))).is_err());
    assert_eq!(config.backend, "bubblewrap");
    let saved = store.load().unwrap();
    assert_eq!(saved.revision, 1);
    assert!(!saved.values.contains_key("backend"));
    assert!(!saved.values.contains_key("model"));
    assert_eq!(saved.values["interface.colors"], false);
    let persisted = Config::load(&config_path(root.path())).unwrap();
    assert_eq!(persisted.backend, "none");
    assert_eq!(persisted.model.as_deref(), Some("saved"));
    // Every successful update advances the settings revision, even when a
    // general value is already stored in config.yml.
    store.apply(&update(1, json!({"model":"saved"}))).unwrap();
    assert_eq!(store.load().unwrap().revision, 2);
    assert!(store.apply(&update(2, json!({"endpoint":"bad"}))).is_err());
    assert_eq!(
        Config::load(&config_path(root.path()))
            .unwrap()
            .model
            .as_deref(),
        Some("saved")
    );
    assert!(
        store
            .apply(&update(2, json!({"interface.colors":"no"})))
            .is_err()
    );
    assert_eq!(store.load().unwrap().values["interface.colors"], false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [store.path(), config_path(root.path()).as_path()] {
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600,
                "{}",
                path.display()
            );
        }
    }
    std::fs::write(store.path(), b"bad json").unwrap();
    assert!(store.load().is_err());
    assert!(
        store
            .apply(&update(2, json!({"model":"overwrite"})))
            .is_err()
    );
    assert_eq!(std::fs::read(store.path()).unwrap(), b"bad json");
}
#[cfg(unix)]
#[test]
fn settings_symlinks_and_concurrent_writers_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("settings.json"));
    let target = root.path().join("target");
    std::fs::write(&target, b"keep").unwrap();
    std::os::unix::fs::symlink(&target, store.path()).unwrap();
    assert!(store.load().is_err());
    assert!(store.apply(&update(0, json!({"model":"bad"}))).is_err());
    assert_eq!(std::fs::read(target).unwrap(), b"keep");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.path().join("other.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(Store::new(root.path().join("other.json")).load().is_err());
}

#[test]
fn git_identity_persists_in_config_and_resets_to_inherit() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("settings.json"));
    store
        .apply(&update(
            0,
            json!({"git.name":" Agent User ","git.email":"agent@example.test"}),
        ))
        .unwrap();
    let persisted = Config::load(&config_path(root.path())).unwrap();
    assert_eq!(persisted.git.name.as_deref(), Some("Agent User"));
    assert_eq!(persisted.git.email.as_deref(), Some("agent@example.test"));
    let snapshot = store.snapshot(&persisted).unwrap();
    for (key, value) in [
        ("git.name", "Agent User"),
        ("git.email", "agent@example.test"),
    ] {
        let entry = snapshot
            .entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap();
        assert_eq!(entry.value, value);
        assert_eq!(
            entry.saved.as_ref().and_then(|value| value.as_str()),
            Some(value)
        );
        assert_eq!(entry.group, "General");
    }
    store
        .apply(&update(1, json!({"git.name":null,"git.email":null})))
        .unwrap();
    let persisted = Config::load(&config_path(root.path())).unwrap();
    assert!(persisted.git.name.is_none());
    assert!(persisted.git.email.is_none());
}

#[test]
fn empty_git_identity_values_persist_independently_from_inherit() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("settings.json"));
    for (revision, changes, name, email) in [
        (
            0,
            json!({"git.name":"Agent User", "git.email":""}),
            Some("Agent User"),
            Some(""),
        ),
        (
            1,
            json!({"git.name":"", "git.email":"agent@example.test"}),
            Some(""),
            Some("agent@example.test"),
        ),
        (2, json!({"git.name":null, "git.email":null}), None, None),
    ] {
        store.apply(&update(revision, changes)).unwrap();
        let config = Config::load(&config_path(root.path())).unwrap();
        assert_eq!(config.git.name.as_deref(), name);
        assert_eq!(config.git.email.as_deref(), email);
        let snapshot = store.snapshot(&config).unwrap();
        for (key, expected) in [("git.name", name), ("git.email", email)] {
            let entry = snapshot
                .entries
                .iter()
                .find(|entry| entry.key == key)
                .unwrap();
            assert_eq!(entry.value.as_str(), expected);
            assert_eq!(
                entry.saved.as_ref().and_then(|value| value.as_str()),
                expected
            );
        }
    }
}

#[test]
fn git_inherit_is_visible_in_the_first_save_reply_before_restart() {
    for (key, current) in [
        ("git.name", ""),
        ("git.email", ""),
        ("git.name", "Agent User"),
        ("git.email", "agent@example.test"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path().join("settings.json"));
        let mut initial = json!({"git.name":"Agent User", "git.email":"agent@example.test"});
        initial[key] = json!(current);
        store.apply(&update(0, initial)).unwrap();
        let active = Config::load(&config_path(root.path())).unwrap();
        let mut changes = serde_json::Map::new();
        changes.insert(key.into(), serde_json::Value::Null);
        store.apply(&update(1, changes.into())).unwrap();
        // The server responds before restarting, using its still-active config.
        let snapshot = store.snapshot(&active).unwrap();
        let snapshot: spore_protocol::settings::Snapshot =
            serde_json::from_value(serde_json::to_value(snapshot).unwrap()).unwrap();
        let entry = snapshot
            .entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap();
        assert!(entry.value.is_null(), "{key}: {current:?}");
        assert!(entry.saved.is_none());
        let (active_value, other_key, other_value) = if key == "git.name" {
            (
                active.git.name.as_deref(),
                "git.email",
                "agent@example.test",
            )
        } else {
            (active.git.email.as_deref(), "git.name", "Agent User")
        };
        assert_eq!(
            active_value,
            Some(current),
            "the active turn must not change"
        );
        let other = snapshot
            .entries
            .iter()
            .find(|entry| entry.key == other_key)
            .unwrap();
        assert_eq!(
            other.saved.as_ref().and_then(|value| value.as_str()),
            Some(other_value)
        );
        let reloaded = Config::load(&config_path(root.path())).unwrap();
        let after_restart = store.snapshot(&reloaded).unwrap();
        let entry = after_restart
            .entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap();
        assert!(entry.value.is_null());
        assert!(entry.saved.is_none());
    }
}

#[test]
fn general_settings_write_config_yml_and_reload_with_config_load() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("settings.json"));
    store
        .apply(&update(
            0,
            json!({
                "provider":"openai",
                "model":"saved",
                "fallback":"claude/claude-sonnet-4-6",
                "adhd":true
            }),
        ))
        .unwrap();
    let persisted = Config::load(&config_path(root.path())).unwrap();
    assert!(matches!(
        persisted.provider,
        Some(spore_models::http::Kind::OpenAi)
    ));
    assert_eq!(persisted.model.as_deref(), Some("saved"));
    assert_eq!(
        persisted.fallback.as_ref().map(|route| route.label()),
        Some("claude/claude-sonnet-4-6".into())
    );
    assert!(persisted.adhd);
    let saved = store.load().unwrap();
    assert!(saved.values.is_empty(), "{:?}", saved.values);
}

#[test]
fn interface_settings_stay_in_settings_json() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("settings.json"));
    store
        .apply(&update(
            0,
            json!({"interface.colors":false,"interface.theme":"system"}),
        ))
        .unwrap();
    assert!(!config_path(root.path()).exists());
    let saved = store.load().unwrap();
    assert_eq!(saved.values["interface.colors"], false);
    assert_eq!(saved.values["interface.theme"], "system");
    store.apply(&update(1, json!({"adhd":true}))).unwrap();
    let persisted = Config::load(&config_path(root.path())).unwrap();
    assert!(persisted.adhd);
    let saved = store.load().unwrap();
    assert!(!saved.values.contains_key("adhd"));
    assert!(!saved.values.contains_key("model"));
    assert_eq!(saved.values["interface.colors"], false);
    assert_eq!(saved.values["interface.theme"], "system");
}

#[test]
fn legacy_general_values_migrate_when_config_yml_is_absent() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    let state_dir = root.path().join("state");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&state_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let settings = state_dir.join("settings.json");
    std::fs::write(
        &settings,
        serde_json::to_vec(&json!({
            "revision":4,
            "values":{
                "model":"legacy",
                "provider":"openai",
                "adhd":true,
                "interface.colors":false
            }
        }))
        .unwrap(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&settings, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut config = Config {
        workspace,
        state_dir: state_dir.clone(),
        ..Config::default()
    };
    assert!(!config_path(&state_dir).exists());
    spore_harness::settings_store::apply_defaults(&mut config, &[]).unwrap();
    assert_eq!(config.model.as_deref(), Some("legacy"));
    assert!(matches!(
        config.provider,
        Some(spore_models::http::Kind::OpenAi)
    ));
    assert!(config.adhd);
    config.prepare_state().unwrap();
    let seeded = Config::load(&config_path(&state_dir)).unwrap();
    assert_eq!(seeded.model.as_deref(), Some("legacy"));
    assert!(matches!(
        seeded.provider,
        Some(spore_models::http::Kind::OpenAi)
    ));
    assert!(seeded.adhd);
    assert_eq!(seeded.state_dir, config.state_dir);
}

#[test]
fn explicit_launch_values_override_user_defaults_across_workspaces() {
    let root = tempfile::tempdir().unwrap();
    Store::new(root.path().join("settings.json"))
        .apply(&update(
            0,
            json!({"model":"saved","provider":"claude","backend":"none","delegation_enabled":false}),
        ))
        .unwrap();
    let mut config = Config::load(&config_path(root.path())).unwrap();
    config.state_dir = root.path().into();
    spore_harness::settings_store::apply_defaults(&mut config, &[]).unwrap();
    assert_eq!(config.model.as_deref(), Some("saved"));
    assert_eq!(config.backend, "none");
    let mut explicit = Config {
        state_dir: root.path().into(),
        provider: Some(spore_models::http::Kind::Codex),
        model: Some("explicit".into()),
        ..Config::default()
    };
    spore_harness::settings_store::apply_defaults(
        &mut explicit,
        &[
            "--provider".into(),
            "codex".into(),
            "--model".into(),
            "explicit".into(),
            "--backend".into(),
            "bubblewrap".into(),
        ],
    )
    .unwrap();
    assert_eq!(explicit.model.as_deref(), Some("explicit"));
    assert_eq!(explicit.backend, "bubblewrap");
    let snapshot = Store::new(root.path().join("settings.json"))
        .snapshot(&explicit)
        .unwrap();
    let model = snapshot.entries.iter().find(|e| e.key == "model").unwrap();
    assert_eq!(model.value, "explicit");
    assert_eq!(model.saved.as_ref().unwrap(), "saved");
    Store::new(root.path().join("settings.json"))
        .apply(&update(1, json!({"provider":"openai"})))
        .unwrap();
    let mut next = Config::load(&config_path(root.path())).unwrap();
    spore_harness::settings_store::apply_defaults(&mut next, &[]).unwrap();
    assert!(matches!(
        next.provider,
        Some(spore_models::http::Kind::OpenAi)
    ));
}

#[test]
fn a_null_value_removes_a_saved_override() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        state_dir: root.path().into(),
        ..Default::default()
    };
    let store = Store::new(root.path().join("settings.json"));
    store.apply(&update(0, json!({"model":"saved"}))).unwrap();
    let saved = store.apply(&update(1, json!({"model":null}))).unwrap();
    assert!(!saved.values.contains_key("model"));
    let persisted = Config::load(&config_path(root.path())).unwrap();
    assert!(persisted.model.is_none());
    let snapshot = store.snapshot(&config).unwrap();
    let model = snapshot.entries.iter().find(|e| e.key == "model").unwrap();
    assert!(model.saved.is_none());
    assert_ne!(model.value, "saved");
    assert!(store.apply(&update(2, json!({"workspace":null}))).is_err());
}

#[test]
fn a_failed_save_reports_the_real_validation_message() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("settings.json"));
    let error = store
        .apply(&update(0, json!({"writable_roots":["/"]})))
        .err()
        .expect("the dangerous writable root is refused");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(
        error.to_string().contains("writable root is refused"),
        "the configuration reason survives: {error}"
    );
    assert!(
        !config_path(root.path()).exists(),
        "a refused save writes nothing"
    );
}

#[test]
fn a_malformed_saved_file_keeps_the_generic_message() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(config_path(root.path()), "backend: [unclosed\n").unwrap();
    let store = Store::new(root.path().join("settings.json"));
    let error = store
        .apply(&update(0, json!({"model":"saved"})))
        .err()
        .expect("a malformed saved file is refused");
    assert_eq!(error.to_string(), "saved configuration is invalid");
    assert!(
        !error.to_string().contains("unclosed"),
        "a parse error never echoes file content"
    );
}

#[test]
fn providers_belong_only_to_auth_and_models() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        state_dir: root.path().into(),
        ..Default::default()
    };
    let snapshot = Store::new(root.path().join("settings.json"))
        .snapshot(&config)
        .unwrap();
    let providers: Vec<_> = snapshot
        .entries
        .iter()
        .filter(|entry| entry.key.starts_with("auth."))
        .collect();
    assert_eq!(providers.len(), 9);
    assert!(
        providers
            .iter()
            .any(|provider| provider.key == "auth.openai-compatible")
    );
    assert!(
        providers
            .iter()
            .any(|provider| provider.key == "auth.commandcode")
    );
    assert!(
        providers
            .iter()
            .any(|provider| provider.key == "auth.commandcode-sub")
    );
    for provider in providers {
        assert_eq!(provider.group, spore_protocol::settings::GROUPS[1]);
    }
}

#[test]
fn settings_have_no_project_scope() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        state_dir: root.path().into(),
        ..Default::default()
    };
    let store = Store::new(root.path().join("settings.json"));
    assert!(store.path().starts_with(&config.state_dir));
    let snapshot = store.snapshot(&config).unwrap();
    for entry in &snapshot.entries {
        assert!(
            matches!(entry.scope.as_str(), "user default" | "user credential"),
            "{}",
            entry.key
        );
        assert!(
            matches!(
                entry.source.as_str(),
                "default"
                    | "active configuration"
                    | "credential service"
                    | "discovery"
                    | "Built-in"
                    | "Global"
                    | "Workspace / configured"
                    | "agent override"
                    | "inherit (not configured)"
                    | "inherited from local"
                    | "inherited from global"
            ),
            "{}",
            entry.key
        );
    }
    assert!(!root.path().join("spore.toml").exists());
}

#[test]
fn modules_can_be_selected_for_the_next_launch() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        state_dir: root.path().into(),
        ..Default::default()
    };
    let store = Store::new(root.path().join("settings.json"));
    store
        .apply(&update(0, json!({"modules":["runtime_contract"]})))
        .unwrap();
    let mut next = Config::load(&config_path(root.path())).unwrap();
    spore_harness::settings_store::apply_defaults(&mut next, &[]).unwrap();
    assert_eq!(next.modules, vec!["runtime_contract"]);
    assert!(
        store
            .apply(&update(1, json!({"modules":["Bad Name"]})))
            .is_err()
    );
    assert_eq!(
        Config::load(&config_path(root.path())).unwrap().modules,
        vec!["runtime_contract"]
    );
    let snapshot = store.snapshot(&config).unwrap();
    let modules = snapshot
        .entries
        .iter()
        .find(|e| e.key == "modules")
        .unwrap();
    assert!(
        modules
            .choices
            .iter()
            .any(|choice| choice == "runtime_contract")
    );
    assert!(modules.restriction.is_none());
    assert_eq!(modules.saved, Some(json!(["runtime_contract"])));
}
