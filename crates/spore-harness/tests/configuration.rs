use spore_harness::config::Config;
use spore_policy::guard::GuardAction;
use spore_policy::{Mode, PermissionMode};

#[test]
fn yaml_config_round_trips_tools_roots_backend_and_mode() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.yml");
    let reference = root.path().join("reference");
    let config = Config {
        backend: "none".into(),
        delegation_enabled: false,
        mode: spore_policy::Mode::Act,
        tools: vec!["read".into(), "write".into(), "edit".into()],
        read_only_roots: vec![reference.clone()],
        ..Default::default()
    };
    config.save_yaml(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    let loaded = Config::load(&path).unwrap();
    assert_eq!(loaded.backend, "none");
    assert_eq!(loaded.mode, spore_policy::Mode::Act);
    assert_eq!(loaded.tools, config.tools);
    assert_eq!(loaded.read_only_roots, vec![reference]);
}

#[test]
fn sandbox_network_defaults_on_and_round_trips_yaml_both_ways() {
    let default: Config = serde_json::from_str("{}").unwrap();
    assert!(
        default.sandbox_network,
        "Bubblewrap shares host networking by default"
    );
    assert!(default.web_network, "web network is on by default");

    let root = tempfile::tempdir().unwrap();
    for (name, sandbox_network) in [("enabled", true), ("disabled", false)] {
        let path = root.path().join(format!("{name}.yml"));
        let config = Config {
            sandbox_network,
            web_network: false,
            ..Default::default()
        };
        config.save_yaml(&path).unwrap();
        let bytes = std::fs::read_to_string(&path).unwrap();
        assert!(
            bytes.contains(&format!("sandbox_network: {sandbox_network}")),
            "{bytes}"
        );
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded.sandbox_network, sandbox_network, "{name}");
        assert!(
            !loaded.web_network,
            "{name}: web network stays separate from the sandbox"
        );
    }
}

#[test]
fn unknown_extension_falls_back_between_yaml_and_json() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config");
    std::fs::write(
        &path,
        br#"{"backend":"none","mode":"act","delegation_enabled":false}"#,
    )
    .unwrap();
    let config = Config::load(&path).unwrap();
    assert_eq!(config.backend, "none");
    assert_eq!(config.mode, spore_policy::Mode::Act);
}

#[test]
fn yaml_profile_respects_fields_present_in_the_file() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.yaml");
    std::fs::write(
        &path,
        "profile: minimal\nmode: act\ntools:\n  - read\n  - write\nbackend: none\n",
    )
    .unwrap();
    let config = Config::load(&path).unwrap();
    assert_eq!(
        config.profile,
        Some(spore_harness::config::Profile::Minimal)
    );
    assert_eq!(config.mode, spore_policy::Mode::Act);
    assert_eq!(config.tools, vec!["read", "write"]);
    assert_eq!(config.backend, "none");
}

#[test]
fn yaml_role_errors_keep_the_fixed_sanitized_messages() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.yml");
    std::fs::write(&path, "roles:\n  smol: openai/\n").unwrap();
    assert_eq!(
        Config::load(&path).unwrap_err(),
        spore_harness::roles::INVALID_ROLE_MODEL
    );
    std::fs::write(&path, "roles:\n  watchdog: openai/model\n").unwrap();
    assert_eq!(
        Config::load(&path).unwrap_err(),
        spore_harness::roles::INVALID_ROLE
    );
    std::fs::write(&path, "unknown_setting: true\n").unwrap();
    assert_eq!(
        Config::load(&path).unwrap_err(),
        "invalid configuration or unknown fields"
    );
}

#[test]
fn unknown_settings_are_rejected_and_isolation_is_the_default() {
    assert!(serde_json::from_str::<Config>(r#"{"approval_policy":true}"#).is_err());
    let config: Config = serde_json::from_str("{}").unwrap();
    assert_eq!(config.backend, "bubblewrap");
    assert_eq!(config.mode, spore_policy::Mode::Act);
    assert!(!config.delegation_enabled);
    assert!(!config.adhd);
    assert_eq!(config.provider_retries, 2);
    assert!(config.modules.is_empty());
    assert!(!config.tools.iter().any(|name| name == "ast_search"));
    assert!(config.validate().is_ok());
    let optional: Config = serde_json::from_str(r#"{"tools":["read","ast_search"]}"#).unwrap();
    assert!(optional.validate().is_ok());
}

#[test]
fn compaction_reserve_and_context_prune_defaults_are_bounded() {
    let config: Config = serde_json::from_str("{}").unwrap();
    assert_eq!(config.compact_reserve_tokens, 16_384);
    assert_eq!(config.compact_threshold_percent, 80);
    assert_eq!(config.compact_after_tokens, 0);
    assert!(!config.compact_background);
    assert!(config.context_prune.enabled);
    assert_eq!(config.context_prune.max_chars, 4_096);
    assert_eq!(config.stale_tool_chars, None);
    assert!(config.validate().is_ok());

    let partial: Config = serde_json::from_str(r#"{"context_prune":{"enabled":false}}"#).unwrap();
    assert!(!partial.context_prune.enabled);
    assert_eq!(partial.context_prune.max_chars, 4_096);
    let partial: Config = serde_json::from_str(r#"{"context_prune":{"max_chars":512}}"#).unwrap();
    assert!(partial.context_prune.enabled);
    assert_eq!(partial.context_prune.max_chars, 512);

    let boundary: Config = serde_json::from_str(r#"{"compact_reserve_tokens":1000000}"#).unwrap();
    assert!(boundary.validate().is_ok());
    let excessive: Config = serde_json::from_str(r#"{"compact_reserve_tokens":1000001}"#).unwrap();
    assert!(excessive.validate().is_err());
    for percent in [0, 101] {
        let invalid: Config =
            serde_json::from_str(&format!(r#"{{"compact_threshold_percent":{percent}}}"#)).unwrap();
        assert!(invalid.validate().is_err(), "{percent}");
    }
    let excessive: Config = serde_json::from_str(r#"{"compact_after_tokens":1000001}"#).unwrap();
    assert!(excessive.validate().is_err());
    for max_chars in [255, 16_385] {
        let invalid: Config = serde_json::from_str(&format!(
            r#"{{"context_prune":{{"max_chars":{max_chars}}}}}"#
        ))
        .unwrap();
        assert!(invalid.validate().is_err(), "{max_chars}");
    }
}

#[test]
fn deferred_tools_authorize_discovery_without_an_explicit_policy_entry() {
    let config: Config = serde_json::from_str(
        r#"{"tools":["read"],"deferred_tools":["web_search"],"delegation_enabled":false}"#,
    )
    .unwrap();
    assert!(config.validate().is_ok());
    assert_eq!(config.effective_tools(), ["read", "discover_tools"]);

    let explicit: Config = serde_json::from_str(
        r#"{"tools":["read","discover_tools"],"deferred_tools":["web_search"],"delegation_enabled":false}"#,
    )
    .unwrap();
    assert_eq!(explicit.effective_tools(), ["read", "discover_tools"]);

    let empty: Config = serde_json::from_str(
        r#"{"tools":["read"],"deferred_tools":[],"delegation_enabled":false}"#,
    )
    .unwrap();
    assert_eq!(empty.effective_tools(), ["read"]);

    let delegated: Config = serde_json::from_str(
        r#"{"tools":["read"],"deferred_tools":["web_search"],"delegation_enabled":true}"#,
    )
    .unwrap();
    assert_eq!(
        delegated.effective_tools(),
        ["read", "delegate", "discover_tools"]
    );

    let undelegated: Config = serde_json::from_str(
        r#"{"tools":["read"],"deferred_tools":["web_search"],"delegation_enabled":false}"#,
    )
    .unwrap();
    assert_eq!(undelegated.effective_tools(), ["read", "discover_tools"]);
}

#[test]
fn optional_tool_schemas_are_deferred_by_default_unless_opted_out() {
    let default: Config = serde_json::from_str("{}").unwrap();
    assert!(default.defer_optional_tools);
    assert_eq!(
        default.effective_deferred_tools(),
        ["web_search", "ask_user_question", "resources"]
    );
    assert!(
        default
            .effective_tools()
            .iter()
            .any(|name| name == "discover_tools")
    );

    let config: Config = serde_json::from_str(
        r#"{"tools":["read","write","edit","bash","search","discover_tools","web_search","ask_user_question","mcp__server__tool"],"deferred_tools":["todo","read","discover_tools","mcp__server__tool"],"delegation_enabled":false}"#,
    )
    .unwrap();
    assert_eq!(
        config.effective_deferred_tools(),
        ["todo", "web_search", "ask_user_question"],
        "explicit names stay first, minimal names and discovery stay eager, and MCP call names stay eager"
    );
    assert!(
        config
            .effective_tools()
            .iter()
            .any(|name| name == "discover_tools")
    );

    let delegated: Config =
        serde_json::from_str(r#"{"tools":["read"],"delegation_enabled":true}"#).unwrap();
    assert_eq!(delegated.effective_deferred_tools(), ["delegate"]);

    let eager: Config = serde_json::from_str(
        r#"{"tools":["read","search","web_search","ask_user_question"],"deferred_tools":["todo"],"defer_optional_tools":false,"delegation_enabled":false}"#,
    )
    .unwrap();
    assert_eq!(eager.effective_deferred_tools(), ["todo"]);
    assert!(
        eager
            .effective_tools()
            .iter()
            .any(|name| name == "discover_tools"),
        "explicit deferred tools still require discovery"
    );

    let eager_without_explicit: Config = serde_json::from_str(
        r#"{"tools":["read","search"],"defer_optional_tools":false,"delegation_enabled":false}"#,
    )
    .unwrap();
    assert!(eager_without_explicit.effective_deferred_tools().is_empty());
    assert_eq!(eager_without_explicit.effective_tools(), ["read", "search"]);
}

#[test]
fn jobs_and_services_are_selected_explicitly_without_changing_saved_tools() {
    for (tools, count) in [
        (vec!["read"], 0),
        (vec!["jobs", "bash"], 0),
        (vec!["service", "bash"], 1),
        (vec!["jobs", "bash", "service"], 1),
    ] {
        let config = Config {
            tools: tools.iter().map(|name| (*name).into()).collect(),
            delegation_enabled: false,
            ..Default::default()
        };
        assert_eq!(
            config
                .effective_tools()
                .iter()
                .filter(|name| *name == "service")
                .count(),
            count
        );
        assert_eq!(config.tools, tools);
        config.validate().unwrap();
        assert!(config.effective_deferred_tools().is_empty());
    }
    let without_bash = Config {
        tools: vec!["service".into()],
        ..Default::default()
    };
    assert_eq!(
        without_bash.validate().unwrap_err(),
        "managed services require enabled bash"
    );

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.yaml");
    for preset in [
        spore_harness::config::MINIMAL_PROFILE_TOOLS.as_slice(),
        spore_protocol::settings::DEFAULT_TOOLS.as_slice(),
    ] {
        let config = Config {
            tools: preset
                .iter()
                .filter(|name| **name != "service")
                .map(|name| (*name).into())
                .collect(),
            ..Default::default()
        };
        config.save_yaml(&path).unwrap();
        let loaded = Config::load(&path).unwrap();
        assert_eq!(
            loaded.tools, config.tools,
            "an explicit service opt-out must survive reload"
        );
        assert!(
            !loaded
                .effective_tools()
                .iter()
                .any(|name| name == "service")
        );
    }
}

#[test]
fn every_enabled_non_minimal_tool_is_deferred_by_the_default_rule() {
    let config: Config = serde_json::from_str(
        r#"{"tools":["read","write","edit","bash","jobs","search","ast_search","ask_user_question","inspect"],"delegation_enabled":false}"#,
    )
    .unwrap();
    assert_eq!(
        config.effective_deferred_tools(),
        ["ast_search", "ask_user_question", "inspect"],
        "only the minimal profile stays eager"
    );
    assert!(
        !config
            .effective_deferred_tools()
            .iter()
            .any(|name| name == "discover_tools"),
        "discovery is never deferred"
    );
    assert_eq!(
        config.effective_tools(),
        [
            "read",
            "write",
            "edit",
            "bash",
            "jobs",
            "search",
            "ast_search",
            "ask_user_question",
            "inspect",
            "discover_tools"
        ],
        "the deferred set adds discovery and keeps every enabled tool"
    );
}

#[test]
fn native_search_is_enabled_and_eager_without_overriding_custom_restrictions() {
    let config = Config::default();
    assert!(config.tools.iter().any(|name| name == "search"));
    assert!(
        !config
            .effective_deferred_tools()
            .iter()
            .any(|name| name == "search")
    );
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.yaml");
    for names in [
        spore_protocol::settings::DEFAULT_TOOLS
            .iter()
            .filter(|&&name| name != "search")
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>(),
        vec![
            "read".into(),
            "write".into(),
            "edit".into(),
            "bash".into(),
            "jobs".into(),
            "discover_tools".into(),
            "web_search".into(),
            "ask_user_question".into(),
        ],
    ] {
        std::fs::write(
            &path,
            serde_json::json!({"tools":names,"backend":"none","delegation_enabled":false})
                .to_string(),
        )
        .unwrap();
        let config = Config::load(&path).unwrap();
        assert_eq!(
            config.tools.iter().filter(|name| *name == "search").count(),
            1
        );
        assert!(
            !config
                .effective_deferred_tools()
                .iter()
                .any(|name| name == "search")
        );
    }
    for names in [vec!["read"], vec!["read", "bash"], vec![]] {
        std::fs::write(
            &path,
            serde_json::json!({"tools":names,"backend":"none","delegation_enabled":false})
                .to_string(),
        )
        .unwrap();
        assert_eq!(Config::load(&path).unwrap().tools, names);
    }
}

#[test]
fn the_default_tool_list_matches_the_settings_ui_default() {
    let default = Config::default();
    assert_eq!(
        default.tools,
        spore_protocol::settings::DEFAULT_TOOLS
            .iter()
            .map(|name| (*name).to_string())
            .collect::<Vec<_>>(),
        "the harness default and the settings-UI default share one list"
    );
}

#[test]
fn disabling_isolation_requires_explicit_configuration() {
    let config: Config =
        serde_json::from_str(r#"{"backend":"none","delegation_enabled":false}"#).unwrap();
    assert_eq!(config.backend, "none");
    assert!(!config.delegation_enabled);
    let invalid: Config = serde_json::from_str(r#"{"tools":["read","read"]}"#).unwrap();
    assert!(invalid.validate().is_err());
    let retries: Config = serde_json::from_str(r#"{"provider_retries":2}"#).unwrap();
    assert!(retries.validate().is_ok());
    let excessive: Config = serde_json::from_str(r#"{"provider_retries":3}"#).unwrap();
    assert!(excessive.validate().is_err());
}

#[test]
fn permission_mode_defaults_off_and_applies_each_preset() {
    let factory: Config = serde_json::from_str("{}").unwrap();
    assert_eq!(factory.permission_mode, None);
    assert_eq!(
        factory.permissions,
        spore_harness::config::PermissionsConfig::default()
    );
    assert_eq!(factory.permissions.outside_read, GuardAction::Ask);
    assert_eq!(factory.permissions.outside_write, GuardAction::Deny);
    assert_eq!(factory.permissions.outside_shell, GuardAction::Ask);
    assert_eq!(factory.permissions.protected_read, GuardAction::Ask);
    assert_eq!(factory.permissions.protected_write, GuardAction::Deny);

    for (preset, initial_mode, expected_mode, expected_approvals) in [
        (PermissionMode::Strict, Mode::Act, Mode::Ask, false),
        (PermissionMode::Guarded, Mode::Ask, Mode::Act, true),
        (PermissionMode::Permissive, Mode::Ask, Mode::Act, true),
        (PermissionMode::Yolo, Mode::Ask, Mode::Act, false),
    ] {
        let mut config = Config {
            permission_mode: Some(preset),
            mode: initial_mode,
            tool_approvals: true,
            ..Config::default()
        };
        config.apply_permission_mode();
        assert_eq!(config.mode, expected_mode, "{preset:?}");
        assert_eq!(config.tool_approvals, expected_approvals, "{preset:?}");
    }

    let mut unchanged = Config {
        mode: Mode::Ask,
        tool_approvals: true,
        ..Config::default()
    };
    unchanged.apply_permission_mode();
    assert_eq!(unchanged.mode, Mode::Ask);
    assert!(unchanged.tool_approvals);
}

#[test]
fn permission_mode_and_partial_permissions_round_trip_yaml() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.yml");
    std::fs::write(
        &path,
        "backend: none\ndelegation_enabled: false\npermission_mode: guarded\npermissions:\n  outside_write: ask\n  bash_default: allow\n",
    )
    .unwrap();
    let config = Config::load(&path).unwrap();
    assert_eq!(config.permission_mode, Some(PermissionMode::Guarded));
    assert_eq!(config.permissions.outside_write, GuardAction::Ask);
    assert_eq!(config.permissions.bash_default, GuardAction::Allow);
    assert_eq!(config.permissions.outside_read, GuardAction::Ask);
    assert_eq!(config.permissions.outside_shell, GuardAction::Ask);
    assert!(!config.permissions.bash_allow.is_empty());
    assert!(!config.permissions.bash_deny.is_empty());

    let saved = root.path().join("round-trip.yml");
    config.save_yaml(&saved).unwrap();
    let loaded = Config::load(&saved).unwrap();
    assert_eq!(loaded.permission_mode, Some(PermissionMode::Guarded));
    assert_eq!(loaded.permissions, config.permissions);
}

#[test]
fn validation_rejects_invalid_guard_patterns_when_a_mode_is_set() {
    let mut config = Config {
        permission_mode: Some(PermissionMode::Guarded),
        backend: "none".into(),
        delegation_enabled: false,
        ..Config::default()
    };
    config.permissions.bash_allow = vec!["[".into()];
    assert!(config.validate().is_err());
    config.permission_mode = None;
    assert!(
        config.validate().is_ok(),
        "guard patterns are validated only when a permission mode is selected"
    );
}

#[test]
fn fallback_route_parses_validates_and_rotation_defaults_on() {
    let config: Config =
        serde_json::from_str(r#"{"fallback":"claude/claude-sonnet-4-6"}"#).unwrap();
    let fallback = config.fallback.as_ref().expect("fallback");
    assert_eq!(fallback.provider, spore_models::http::Kind::Claude);
    assert_eq!(fallback.model, "claude-sonnet-4-6");
    assert!(config.validate().is_ok());
    assert!(
        Config::default().provider_rotation,
        "automatic account rotation is on by default"
    );

    for invalid in [
        r#"{"fallback":"missing/model"}"#,
        r#"{"fallback":"claude/"}"#,
        r#"{"fallback":"/model"}"#,
        r#"{"fallback":"claude/bad model"}"#,
    ] {
        let parsed = serde_json::from_str::<Config>(invalid);
        assert!(
            parsed
                .map(|config| config.validate().is_err())
                .unwrap_or(true),
            "{invalid}"
        );
    }
    let adhd: Config = serde_json::from_str(r#"{"adhd":true}"#).unwrap();
    assert!(adhd.adhd);
    assert!(adhd.validate().is_ok());
}

#[test]
fn explicit_legacy_default_tools_gain_jobs_and_search_but_custom_lists_do_not() {
    let root = tempfile::tempdir().unwrap();
    let legacy = root.path().join("legacy.yml");
    std::fs::write(
        &legacy,
        "backend: none\ndelegation_enabled: false\ntools:\n  - read\n  - write\n  - edit\n  - bash\n  - discover_tools\n  - web_search\n  - ask_user_question\n",
    )
    .unwrap();
    assert_eq!(
        Config::load(&legacy).unwrap().tools,
        [
            "read",
            "search",
            "write",
            "edit",
            "bash",
            "jobs",
            "discover_tools",
            "web_search",
            "ask_user_question",
        ]
        .map(str::to_string)
        .to_vec()
    );

    let custom = root.path().join("custom.yml");
    std::fs::write(
        &custom,
        "backend: none\ndelegation_enabled: false\ntools: [read, write, edit, bash]\n",
    )
    .unwrap();
    assert_eq!(
        Config::load(&custom).unwrap().tools,
        ["read", "write", "edit", "bash"]
            .map(str::to_string)
            .to_vec()
    );
}

#[test]
fn legacy_max_agents_config_key_still_loads_and_is_saved_as_max_subagents() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("legacy.yml");
    std::fs::write(
        &path,
        "backend: none\ndelegation_enabled: false\nmax_agents: 3\n",
    )
    .unwrap();
    let config = Config::load(&path).unwrap();
    assert_eq!(config.max_subagents, 3);

    let saved = root.path().join("saved.yml");
    config.save_yaml(&saved).unwrap();
    let text = std::fs::read_to_string(&saved).unwrap();
    assert!(text.contains("max_subagents: 3"), "{text}");
    assert!(!text.contains("max_agents"), "{text}");

    let legacy_json = root.path().join("legacy.json");
    std::fs::write(
        &legacy_json,
        br#"{"backend":"none","delegation_enabled":false,"max_agents":3}"#,
    )
    .unwrap();
    assert_eq!(Config::load(&legacy_json).unwrap().max_subagents, 3);
}

#[test]
fn profiles_and_custom_tools_control_native_search_availability() {
    let root = tempfile::tempdir().unwrap();
    let cases = [
        (
            "default.json",
            r#"{"profile":"default","backend":"none","delegation_enabled":false}"#,
            true,
            false,
        ),
        (
            "minimal.json",
            r#"{"profile":"minimal","backend":"none"}"#,
            true,
            true,
        ),
        (
            "review.json",
            r#"{"profile":"review","backend":"none"}"#,
            true,
            false,
        ),
        (
            "benchmark.json",
            r#"{"profile":"benchmark","backend":"none"}"#,
            true,
            false,
        ),
        (
            "custom-without-search.json",
            r#"{"backend":"none","delegation_enabled":false,"defer_optional_tools":false,"tools":["read"]}"#,
            false,
            false,
        ),
        (
            "custom-with-search.json",
            r#"{"backend":"none","delegation_enabled":false,"defer_optional_tools":false,"tools":["read","search"]}"#,
            true,
            false,
        ),
    ];
    for (name, contents, advertised, ask_mode) in cases {
        let path = root.path().join(name);
        std::fs::write(&path, contents).unwrap();
        let config = Config::load(&path).unwrap();
        assert_eq!(
            config.effective_tools().iter().any(|tool| tool == "search"),
            advertised,
            "{name}"
        );
        assert!(
            !config
                .effective_deferred_tools()
                .iter()
                .any(|tool| tool == "search"),
            "native search must stay eager when enabled: {name}"
        );
        if ask_mode {
            assert_eq!(config.mode, spore_policy::Mode::Ask, "{name}");
            spore_policy::ToolPolicy::new(config.mode, config.effective_tools())
                .authorize("search", true, &tokio_util::sync::CancellationToken::new())
                .unwrap();
        }
        if !advertised {
            assert!(
                spore_policy::ToolPolicy::new(config.mode, config.effective_tools())
                    .authorize("search", true, &tokio_util::sync::CancellationToken::new())
                    .is_err(),
                "{name}"
            );
        }
    }
}
