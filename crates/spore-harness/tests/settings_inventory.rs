use spore_harness::config::Config;
use spore_protocol::settings::{
    CONFIG_KEYS, GROUP_AI, GROUP_API_PROXY, GROUP_COMPACTION, GROUP_GENERAL, GROUP_INTERFACE,
    GROUP_SANDBOX, GROUPS, INTERFACE_KEYS, group,
};

#[test]
fn inventory_covers_every_config_field_and_six_groups() {
    let value = serde_json::to_value(Config::default()).unwrap();
    let fields = value.as_object().unwrap();
    // `yolo`, `permissions`, `api_proxy`, `skills`, `git`, and `extensions` are
    // not settings keys. `git.name` and `git.email` are nested, so they have no
    // top-level JSON key.
    for key in CONFIG_KEYS {
        if !key.contains('.') {
            assert!(fields.contains_key(key), "{key} has no configuration field");
        }
    }
    for key in fields.keys() {
        assert!(
            CONFIG_KEYS.contains(&key.as_str())
                || key == "permissions"
                || key == "api_proxy"
                || key == "skills"
                || key == "git"
                || key == "extensions"
                || key == "yolo",
            "{key}"
        );
    }
    for key in [
        "compact_reserve_tokens",
        "context_prune",
        "shell_environment",
        "shell_home",
    ] {
        assert!(CONFIG_KEYS.contains(&key), "{key}");
    }
    assert!(!CONFIG_KEYS.contains(&"permissions"));
    let proxy = fields["api_proxy"].as_object().unwrap();
    assert_eq!(proxy.len(), spore_protocol::api_proxy::KEYS.len());
    let inventory = spore_harness::settings::inventory(&Config::default());
    for field in proxy.keys() {
        let key = format!("api_proxy.{field}");
        assert!(spore_protocol::api_proxy::KEYS.contains(&key.as_str()));
        assert!(inventory.entries.iter().any(|entry| entry.key == key));
    }
    assert_eq!(GROUPS.len(), 8);
    assert_eq!(GROUPS[7], "Extensions");
    assert_eq!(GROUPS[0], "General");
    assert_eq!(GROUPS[1], "Auth & Models", "model and auth share one tab");
    assert_eq!(GROUPS[2], "AI Capabilities", "one tab owns tools");
    assert_eq!(
        GROUPS[3], "Sandbox",
        "the sandbox has its own tab, apart from the tools"
    );
    assert!(
        spore_protocol::api_proxy::KEYS
            .iter()
            .all(|key| group(key) == GROUP_API_PROXY)
    );
    assert_eq!(CONFIG_KEYS.len(), 65);
    let composition = inventory
        .entries
        .iter()
        .find(|entry| entry.key == "agent_backend")
        .unwrap();
    assert_eq!(composition.kind, "enum");
    assert!(composition.restriction.is_none());
    assert_eq!(composition.value, "spore-regular");
    assert_eq!(
        composition.choices,
        vec![
            serde_json::json!("spore-slim"),
            serde_json::json!("spore-regular")
        ]
    );
    assert_eq!(composition.application, "applied by an automatic restart");
    for key in [
        "compact_reserve_tokens",
        "compact_threshold_percent",
        "compact_after_tokens",
        "compact_keep_recent_tokens",
        "compact_summary_tokens",
    ] {
        assert_eq!(group(key), GROUP_COMPACTION, "{key}");
    }
    assert!(
        INTERFACE_KEYS
            .iter()
            .all(|key| group(key) == GROUP_INTERFACE)
    );
    for key in ["git.name", "git.email"] {
        assert!(CONFIG_KEYS.contains(&key), "{key}");
        assert_eq!(group(key), GROUP_GENERAL);
        assert!(inventory.entries.iter().any(|entry| entry.key == key));
    }
    for key in ["tools", "permission_mode"] {
        assert_eq!(group(key), GROUP_AI, "{key} stays with the tools");
    }
    for key in [
        "backend",
        "container_image",
        "sandbox_network",
        "sandbox_read_only_home",
        "sandbox_scan_limit",
        "read_only_roots",
        "writable_roots",
        "shell_environment",
        "shell_home",
    ] {
        assert_eq!(
            group(key),
            GROUP_SANDBOX,
            "{key} belongs to the sandbox tab"
        );
    }
    assert!(
        spore_protocol::settings::STORAGE_KEYS
            .iter()
            .all(|key| group(key) == GROUP_GENERAL)
    );
}

#[test]
fn the_merged_tab_owns_every_key_of_both_old_tabs() {
    for key in [
        "mode",
        "permission_mode",
        "tools",
        "delegation_enabled",
        "max_subagents",
        "prewalk",
        "prewalk_into",
        "advisor",
        "modules",
        "project_trust",
        "post_edit_diagnostics",
        "background_checks",
    ] {
        assert_eq!(group(key), GROUP_AI, "{key} joins the merged tab");
    }
    assert!(
        !GROUPS
            .iter()
            .any(|name| *name == "Tools & permissions" || *name == "Execution & sandbox"),
        "the two old tab names are gone"
    );
}

#[test]
fn security_relevant_settings_require_an_explicit_confirmation() {
    let snapshot = spore_harness::settings::inventory(&Config::default());
    for key in [
        "backend",
        "mode",
        "permission_mode",
        "tools",
        "defer_optional_tools",
        "delegation_enabled",
        "sandbox_network",
        "sandbox_read_only_home",
        "read_only_roots",
    ] {
        let entry = snapshot.entries.iter().find(|e| e.key == key).unwrap();
        let text = entry.confirmation.as_deref().unwrap_or_default();
        assert!(text.len() > 40, "{key} needs a specific confirmation");
        assert!(entry.restriction.is_none(), "{key} should be editable");
    }
    for key in ["provider", "model"] {
        let entry = snapshot.entries.iter().find(|e| e.key == key).unwrap();
        assert!(entry.confirmation.is_none());
    }
}

#[test]
fn every_entry_carries_typed_metadata_and_a_specific_description() {
    let snapshot = spore_harness::settings::inventory(&Config::default());
    for entry in &snapshot.entries {
        assert!(!entry.kind.is_empty(), "{} has no kind", entry.key);
        assert!(
            entry.description.len() > 20,
            "{} needs a specific description",
            entry.key
        );
        if entry.restriction.is_none() {
            assert_ne!(
                entry.kind, "read-only",
                "editable {} needs an editor kind",
                entry.key
            );
        }
        if matches!(entry.kind.as_str(), "text" | "list" | "enum" | "number") {
            assert!(entry.max_length > 0, "{} needs a bound", entry.key);
        }
        if entry.kind == "action" {
            continue;
        }
        if entry.restriction.is_none()
            && !spore_protocol::settings::DEFAULT_MODEL_KEYS.contains(&entry.key.as_str())
            && !matches!(
                entry.key.as_str(),
                "reasoning_effort"
                    | "permission_mode"
                    | "fallback"
                    | "provider"
                    | "model"
                    | "git.name"
                    | "git.email"
            )
        {
            assert!(
                !entry.default.is_null(),
                "{} needs a restorable default",
                entry.key
            );
        }
    }
}

#[test]
fn context_limits_have_typed_metadata_and_defaults() {
    use spore_protocol::settings::{default_value, kind, title};
    assert_eq!(title("compact_reserve_tokens"), "Compaction reserve tokens");
    assert_eq!(title("context_prune"), "Context pruning");
    assert_eq!(kind("compact_reserve_tokens"), "number");
    assert_eq!(kind("context_prune"), "read-only");
    assert_eq!(
        default_value("compact_reserve_tokens"),
        serde_json::Value::from(16_384)
    );
    let prune = default_value("context_prune");
    assert_eq!(prune["enabled"], true);
    assert_eq!(prune["max_chars"], serde_json::Value::from(4_096));
}

#[test]
fn compaction_thresholds_have_typed_metadata_and_defaults() {
    use spore_protocol::settings::{default_value, description, kind, max_length, title};
    assert_eq!(
        title("compact_threshold_percent"),
        "Compaction threshold percent"
    );
    assert_eq!(kind("compact_threshold_percent"), "number");
    assert_eq!(
        default_value("compact_threshold_percent"),
        serde_json::Value::from(80)
    );
    assert_eq!(max_length("compact_threshold_percent"), 3);

    assert_eq!(title("compact_after_tokens"), "Compaction after tokens");
    assert_eq!(kind("compact_after_tokens"), "number");
    assert_eq!(
        default_value("compact_after_tokens"),
        serde_json::Value::from(0)
    );
    assert_eq!(max_length("compact_after_tokens"), 7);

    for key in [
        "compact_reserve_tokens",
        "compact_threshold_percent",
        "compact_after_tokens",
        "compact_keep_recent_tokens",
        "compact_summary_tokens",
    ] {
        assert!(description(key).len() > 20, "{key} needs a description");
    }
}

#[test]
fn the_module_inventory_lists_compiled_modules() {
    let snapshot = spore_harness::settings::inventory(&Config::default());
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
    assert_eq!(
        spore_protocol::settings::title("max_subagents"),
        "Max subagents"
    );
}

#[test]
fn defer_optional_tools_is_editable_typed_and_defaults_on() {
    use spore_protocol::settings::{default_value, kind, title};
    assert_eq!(title("defer_optional_tools"), "Defer optional tools");
    assert_eq!(kind("defer_optional_tools"), "boolean");
    assert_eq!(
        default_value("defer_optional_tools"),
        serde_json::json!(true)
    );
    let snapshot = spore_harness::settings::inventory(&Config::default());
    let entry = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == "defer_optional_tools")
        .expect("defer_optional_tools inventory entry");
    assert!(entry.restriction.is_none());
    assert_eq!(entry.kind, "boolean");
    assert_eq!(entry.default, serde_json::json!(true));
    assert_eq!(entry.value, serde_json::json!(true));
    assert!(
        entry
            .confirmation
            .as_deref()
            .is_some_and(|text| !text.is_empty())
    );
}

#[test]
fn fallback_adhd_and_rotation_are_editable_with_typed_values() {
    let config = Config {
        adhd: true,
        provider_rotation: true,
        fallback: Some(spore_harness::roles::RoleRoute {
            provider: spore_models::http::Kind::Claude,
            model: "claude-sonnet-4-6".into(),
        }),
        ..Default::default()
    };
    let snapshot = spore_harness::settings::inventory(&config);
    let entry = |key: &str| {
        snapshot
            .entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap_or_else(|| panic!("missing {key}"))
    };
    let fallback = entry("fallback");
    assert_eq!(fallback.value, "claude/claude-sonnet-4-6");
    assert_eq!(fallback.kind, "text");
    assert!(fallback.restriction.is_none());
    assert_eq!(entry("adhd").kind, "boolean");
    assert_eq!(entry("adhd").value, true);
    assert!(entry("adhd").restriction.is_none());
    assert_eq!(entry("provider_rotation").kind, "boolean");
    assert!(entry("provider_rotation").restriction.is_none());
    // The automatic continuation after a quota switch is editable and on by default.
    assert_eq!(entry("auto_continue_on_quota").kind, "boolean");
    assert_eq!(entry("auto_continue_on_quota").value, true);
    assert!(entry("auto_continue_on_quota").restriction.is_none());
}

#[test]
fn shell_environment_and_shell_home_are_read_only_configuration() {
    use spore_protocol::settings::{RESETTABLE, Update, kind, title};

    let snapshot = spore_harness::settings::inventory(&Config::default());
    for key in ["shell_environment", "shell_home"] {
        assert_eq!(kind(key), "read-only", "{key}");
        assert!(!RESETTABLE.contains(&key), "{key}");
        let entry = snapshot
            .entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap_or_else(|| panic!("missing {key}"));
        assert_eq!(entry.kind, "read-only", "{key}");
        assert!(entry.restriction.is_some(), "{key} must not be editable");
        assert!(entry.description.len() > 20, "{key} needs a description");
        assert!(entry.choices.is_empty(), "{key} is not a choice list");
        assert_eq!(entry.max_length, 4096, "{key}");
    }
    assert_eq!(title("shell_environment"), "Shell environment");
    assert_eq!(title("shell_home"), "Shell home");

    for (key, value) in [
        ("shell_environment", serde_json::json!({"PATH": "/usr/bin"})),
        ("shell_home", serde_json::json!("/tmp/shell-home")),
    ] {
        let update = Update {
            revision: 0,
            changes: std::collections::BTreeMap::from([(key.to_string(), value)]),
        };
        assert_eq!(
            update.validate(),
            Err("unknown, read-only, or invalid setting"),
            "{key}"
        );
    }
}

#[test]
fn sandbox_defaults_are_greyed_out_for_other_backends() {
    let snapshot = spore_harness::settings::inventory(&Config {
        backend: "none".into(),
        ..Default::default()
    });
    let restriction = |key: &str| {
        snapshot
            .entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap()
            .restriction
            .clone()
    };
    assert!(restriction("sandbox_network").is_some());
    assert!(restriction("sandbox_read_only_home").is_some());
    // SBX-03 E12: the scratch limit exists only in Bubblewrap, so another
    // backend shows it greyed out with a reason and never ignores it silently.
    let reason = restriction("sandbox_scratch_mb").expect("greyed out under none");
    assert!(reason.contains("scratch limit"), "{reason}");
    // Read-only paths still drive host reads under the none backend.
    assert!(restriction("read_only_roots").is_none());

    let bubblewrap = spore_harness::settings::inventory(&Config::default());
    for key in [
        "sandbox_network",
        "sandbox_read_only_home",
        "sandbox_scratch_mb",
    ] {
        let entry = bubblewrap
            .entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap();
        assert!(entry.restriction.is_none(), "{key} applies to Bubblewrap");
    }
}

#[test]
fn web_network_is_editable_and_on_by_default() {
    let snapshot = spore_harness::settings::inventory(&Config::default());
    let entry = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == "web_network")
        .expect("web_network is listed");
    assert_eq!(entry.kind, "boolean");
    assert_eq!(entry.value, true);
    assert!(entry.restriction.is_none(), "{:?}", entry.restriction);
    assert!(entry.description.contains("web_search"));
}

#[test]
fn e15_each_permission_list_has_its_own_row() {
    let snapshot = spore_harness::settings::inventory(&Config::default());
    for (key, label) in [
        ("permissions.deny_read", "Blocked paths"),
        ("permissions.deny_write", "Read-only paths"),
        ("permissions.allow_exceptions", "Allowed exceptions"),
        ("permissions.writable_roots", "Extra writable roots"),
    ] {
        let entry = snapshot
            .entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap_or_else(|| panic!("{key} is listed"));
        assert_eq!(entry.kind, "action", "{key}");
        assert_eq!(
            entry.group, GROUP_SANDBOX,
            "{key} belongs to the sandbox tab"
        );
        assert!(entry.application.contains("restart"), "{key}");
        assert!(entry.restriction.is_none(), "{key}");
        assert!(
            entry.description.contains(label),
            "{key} names its list: {}",
            entry.description
        );
        assert_eq!(
            spore_protocol::settings::title(key),
            label,
            "{key} has a readable title"
        );
    }
}

#[test]
fn the_settings_client_receives_the_permissions_row() {
    // The TUI reads the store snapshot, not the bare inventory, so the row must
    // survive that path too.
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let workspace = root.path().join("work");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let config = Config {
        state_dir: state.clone(),
        workspace,
        ..Default::default()
    };
    let store = spore_harness::settings_store::Store::new(state.join("settings.json"));
    let snapshot = store.snapshot(&config).unwrap();
    let entry = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == "permissions.deny_read")
        .expect("the store snapshot carries the row");
    assert_eq!(entry.group, "Sandbox");
    assert_eq!(entry.kind, "action");
}
