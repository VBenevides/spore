use serde_json::json;
use spore_protocol::{
    decode_request,
    settings::{CONFIG_KEYS, RESTART_KEYS, TOOL_CHOICES, Update, restart_keys},
};

#[test]
fn backend_settings_accept_only_presets_and_reset_without_opening_component_configuration() {
    use spore_protocol::settings::{GROUP_AI, choices, default_value, group, kind, title};
    assert_eq!(
        choices("agent_backend"),
        vec![json!("spore-slim"), json!("spore-regular")]
    );
    assert_eq!(default_value("agent_backend"), "spore-regular");
    assert_eq!(kind("agent_backend"), "enum");
    assert_eq!(title("agent_backend"), "Backend");
    assert_eq!(group("agent_backend"), GROUP_AI);
    for value in [
        json!("spore-slim"),
        json!("spore-regular"),
        json!("pi-rewrite"),
        json!("spore-native"),
        json!("pi-native"),
        json!(null),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":0,"changes":{"agent_backend":value}}))
                .unwrap();
        update.validate().unwrap();
        assert_eq!(restart_keys(&update.changes), vec!["agent_backend"]);
    }
    for value in [
        json!("spore-slim "),
        json!(""),
        json!(false),
        json!(0),
        json!([]),
        json!({}),
        json!({"preset":"spore-slim"}),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":0,"changes":{"agent_backend":value}}))
                .unwrap();
        assert!(update.validate().is_err());
    }
}

#[test]
fn tool_choices_are_the_ordered_builtin_list() {
    let choices = spore_protocol::settings::choices("tools");
    assert_eq!(choices.len(), TOOL_CHOICES.len());
    for (choice, expected) in choices.iter().zip(TOOL_CHOICES) {
        assert_eq!(choice, &json!(expected));
    }
    assert!(
        spore_protocol::settings::choices("interface.status_segments").is_empty(),
        "status segments stay a comma-separated custom list"
    );
}

#[test]
fn tool_choices_start_with_the_minimal_names_then_discovery() {
    use spore_protocol::settings::{MINIMAL_TOOL_CHOICES, OPTIONAL_TOOL_CHOICES};

    assert_eq!(
        TOOL_CHOICES[..MINIMAL_TOOL_CHOICES.len()],
        MINIMAL_TOOL_CHOICES,
        "the minimal names come first"
    );
    assert_eq!(
        TOOL_CHOICES[MINIMAL_TOOL_CHOICES.len()..],
        OPTIONAL_TOOL_CHOICES,
        "the optional names follow in section order"
    );
    assert_eq!(
        OPTIONAL_TOOL_CHOICES[0], "discover_tools",
        "discovery comes first in the optional section"
    );
    assert_eq!(
        MINIMAL_TOOL_CHOICES,
        ["read", "search", "write", "edit", "bash", "jobs", "service"],
        "the minimal section holds the eager schemas"
    );
    let offered: Vec<String> = spore_protocol::settings::choices("tools")
        .iter()
        .filter_map(|choice| choice.as_str().map(str::to_owned))
        .collect();
    assert_eq!(offered[..MINIMAL_TOOL_CHOICES.len()], MINIMAL_TOOL_CHOICES);
    assert_eq!(offered[MINIMAL_TOOL_CHOICES.len()], "discover_tools");
    assert!(spore_protocol::settings::DEFAULT_TOOLS.contains(&"service"));
}

#[test]
fn services_are_an_explicit_tool_with_a_bash_dependency() {
    for (tools, valid) in [
        (json!(["bash", "service"]), true),
        (json!(["bash", "jobs"]), true),
        (json!(["bash", "jobs", "service"]), true),
        (json!(["service"]), false),
        (json!(["bash", "service", "service"]), false),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":3,"changes":{"tools":tools}})).unwrap();
        assert_eq!(update.validate().is_ok(), valid, "{tools}");
    }
}

#[test]
fn settings_updates_are_bounded_typed_and_closed() {
    for changes in [
        json!({"mystery":true}),
        json!({"backend":"firecracker"}),
        json!({"tools":["read","read"]}),
        json!({"tools":["read","unknown_tool"]}),
        json!({"model":""}),
        json!({"interface.colors":"yes"}),
        json!({"endpoint":"https://untrusted"}),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":3,"changes":changes})).unwrap();
        assert!(update.validate().is_err());
    }
    for changes in [
        json!({"backend":"docker"}),
        json!({"backend":"podman"}),
        json!({"tools":["read","debugger","browser","code_worker","mcp","web_search","url_context","resources","runtime_contract","discover_tools","delegate","todo"]}),
        json!({"tools":["read","mcp__server__run"]}),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":3,"changes":changes})).unwrap();
        update.validate().unwrap();
    }
    let update: Update = serde_json::from_value(json!({"revision":3,"changes":{"model":"custom","provider":"codex","interface.colors":false}})).unwrap();
    update.validate().unwrap();
    assert!(decode_request(br#"{"jsonrpc":"2.0","id":"1","method":"get_settings"}"#).is_ok());
    assert!(decode_request(br#"{"jsonrpc":"2.0","id":"2","method":"apply_settings","params":{"revision":3,"changes":{"mode":"act"}}}"#).is_ok());
}

#[test]
fn interface_theme_preset_and_segments_are_closed_and_bounded() {
    for changes in [
        json!({"interface.theme":"neon"}),
        json!({"interface.status_preset":"huge"}),
        json!({"interface.status_segments":["mode","mode"]}),
        json!({"interface.status_segments":["mode","bogus"]}),
        json!({"interface.status_segments":["session"]}),
        json!({"interface.status_segments":["version"]}),
        json!({"interface.status_segments":["workspace"]}),
        json!({"interface.status_segments":["git"]}),
        json!({"interface.status_segments":"mode"}),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":1,"changes":changes})).unwrap();
        assert!(update.validate().is_err());
    }
    let too_many = (0..11)
        .map(|index| json!(format!("segment-{index}")))
        .collect::<Vec<_>>();
    let update: Update = serde_json::from_value(
        json!({"revision":1,"changes":{"interface.status_segments":too_many}}),
    )
    .unwrap();
    assert!(update.validate().is_err());

    for changes in [
        json!({"interface.theme":"system"}),
        json!({"interface.status_preset":"custom"}),
        json!({"interface.status_segments":[]}),
        json!({"interface.status_segments":["cost","mode","rate"]}),
        json!({"interface.status_segments":["cache","cache_hit","quota","model"]}),
        json!({"interface.status_segments":["context","cache-hit","throughput","tokens"]}),
        json!({"interface.colors":false,"interface.theme":"custom"}),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":1,"changes":changes})).unwrap();
        update.validate().unwrap();
    }
    for duplicate in [
        json!({"interface.status_segments":["ctx","context"]}),
        json!({"interface.status_segments":["cache","cache-read"]}),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":1,"changes":duplicate})).unwrap();
        assert!(update.validate().is_err());
    }
    assert_eq!(
        spore_protocol::settings::STATUS_SEGMENTS.len(),
        10,
        "model/metrics segments only; location fields are fixed on row 1"
    );
    assert_eq!(
        spore_protocol::settings::canonical_status_segment("cache-hit"),
        Some("cache_hit")
    );
    assert_eq!(
        spore_protocol::settings::canonical_status_segment("bogus"),
        None
    );
    assert_eq!(
        spore_protocol::settings::canonical_status_segment("git"),
        None
    );
    assert_eq!(
        spore_protocol::settings::default_value("interface.status_segments"),
        json!([
            "mode",
            "model",
            "quota",
            "cache_hit",
            "ctx",
            "tokens",
            "rate",
            "cost"
        ])
    );
    assert_eq!(
        spore_protocol::settings::default_value("interface.theme"),
        json!("dark")
    );
    assert_eq!(
        spore_protocol::settings::default_value("interface.status_preset"),
        json!("compact")
    );
    assert_eq!(
        spore_protocol::settings::kind("interface.status_segments"),
        "list"
    );
}

#[test]
fn fresh_startup_defaults_are_act_undelegated_and_adhd_off() {
    use spore_protocol::settings::default_value;

    assert_eq!(default_value("mode"), json!("act"));
    assert_eq!(default_value("delegation_enabled"), json!(false));
    assert_eq!(default_value("adhd"), json!(false));
}

#[test]
fn no_default_value_renders_as_json_text() {
    use spore_protocol::settings::{CONFIG_KEYS, INTERFACE_KEYS, default_value, display_value};

    for key in CONFIG_KEYS.into_iter().chain(INTERFACE_KEYS) {
        let value = default_value(key);
        if value.is_null() {
            continue;
        }
        let text = display_value(&value);
        assert!(
            !text.contains('{') && !text.contains('}') && !text.contains('"'),
            "{key} renders raw JSON: {text}"
        );
    }
    let quota = display_value(&default_value("quota"));
    assert_eq!(quota, "none", "an unset quota reads as none");
    let pairs = display_value(&serde_json::json!({
        "enabled": true,
        "max_chars": 4_096,
    }));
    assert_eq!(pairs, "enabled: true · max_chars: 4096");
}

#[test]
fn the_general_tab_owns_storage_workspace_and_startup_keys() {
    use spore_protocol::settings::{GROUP_AI, GROUP_SANDBOX, GROUPS, group};

    for key in [
        "session_retention_days",
        "archived_tool_limit_kb",
        "workspace",
        "state_dir",
        "auto_resume",
        "profile",
    ] {
        assert_eq!(group(key), GROUPS[0], "{key}");
    }
    // The sandbox has its own tab, apart from the tools.
    assert_eq!(group("backend"), GROUP_SANDBOX, "the sandbox tab");
    assert_eq!(group("tools"), GROUP_AI, "the tools stay on their tab");
    assert_eq!(GROUP_SANDBOX, "Sandbox");
    assert_eq!(GROUP_AI, "AI Capabilities");
}

#[test]
fn git_identity_settings_are_general_text_with_inherit_default() {
    use spore_protocol::settings::{
        GROUPS, RESETTABLE, default_value, group, kind, max_length, title,
    };

    for (key, name, max) in [("git.name", "Name", 256), ("git.email", "Email", 254)] {
        assert_eq!(group(key), GROUPS[0]);
        assert_eq!(kind(key), "text");
        assert_eq!(title(key), name);
        assert_eq!(max_length(key), max);
        assert_eq!(default_value(key), json!(null));
        assert!(RESETTABLE.contains(&key));
    }
    for changes in [
        json!({"git.name":"Agent User"}),
        json!({"git.email":"agent@example.test"}),
        json!({"git.name":null}),
        json!({"git.email":null}),
        json!({"git.name":""}),
        json!({"git.email":""}),
        json!({"git.name":"Agent User", "git.email":""}),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":1,"changes":changes.clone()})).unwrap();
        update
            .validate()
            .unwrap_or_else(|error| panic!("{changes}: {error}"));
    }
    for changes in [
        json!({"git.name":"bad\nname"}),
        json!({"git.email":"missing-at"}),
        json!({"git.email":"two@@example.test"}),
        json!({"git.email":"space @example.test"}),
        json!({"git.email":true}),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":1,"changes":changes.clone()})).unwrap();
        assert!(update.validate().is_err(), "{changes}");
    }
}

#[test]
fn permission_mode_is_a_nullable_resettable_enum() {
    use spore_protocol::settings::{
        CONFIG_KEYS, GROUPS, RESETTABLE, choices, default_value, group, kind, title,
    };

    assert!(CONFIG_KEYS.contains(&"permission_mode"));
    assert!(RESETTABLE.contains(&"permission_mode"));
    assert_eq!(default_value("permission_mode"), json!(null));
    assert_eq!(
        choices("permission_mode"),
        vec![
            json!(null),
            json!("strict"),
            json!("guarded"),
            json!("permissive"),
            json!("yolo"),
        ]
    );
    assert_eq!(kind("permission_mode"), "enum");
    assert_eq!(title("permission_mode"), "Permission mode");
    assert_eq!(group("permission_mode"), GROUPS[2]);

    for mode in [
        json!(null),
        json!("strict"),
        json!("guarded"),
        json!("permissive"),
        json!("yolo"),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":1,"changes":{"permission_mode":mode}}))
                .unwrap();
        update
            .validate()
            .unwrap_or_else(|error| panic!("{mode}: {error}"));
    }
    for invalid in [
        json!("Strict"),
        json!("safe"),
        json!(true),
        json!(1),
        json!("guarded "),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":1,"changes":{"permission_mode":invalid}}))
                .unwrap();
        assert!(update.validate().is_err(), "{invalid}");
    }
}

#[test]
fn sandbox_network_and_read_only_roots_are_typed_and_bounded() {
    use spore_protocol::settings::{
        CONFIG_KEYS, RESETTABLE, choices, default_value, description, kind, max_length, title,
    };

    assert_eq!(title("backend"), "Default sandbox backend");
    assert!(description("backend").contains("/sandbox"));
    for key in ["sandbox_network", "read_only_roots"] {
        assert!(CONFIG_KEYS.contains(&key), "{key}");
        assert!(RESETTABLE.contains(&key), "{key}");
    }
    assert_eq!(kind("sandbox_network"), "boolean");
    assert_eq!(kind("read_only_roots"), "list");
    assert_eq!(title("sandbox_network"), "Sandbox network");
    assert_eq!(title("read_only_roots"), "Read-only mounts");
    assert_eq!(max_length("read_only_roots"), 4096);
    assert_eq!(default_value("sandbox_network"), json!(true));
    assert_eq!(default_value("read_only_roots"), json!([]));
    assert_eq!(choices("sandbox_network"), vec![json!(false), json!(true)]);
    assert!(choices("read_only_roots").is_empty());
    assert_eq!(
        choices("backend"),
        vec![json!("bubblewrap"), json!("none")],
        "the settings UI offers only the host-isolated backends"
    );

    for changes in [
        json!({"sandbox_network":"yes"}),
        json!({"sandbox_network":1}),
        json!({"read_only_roots":"/tmp"}),
        json!({"read_only_roots":[42]}),
        json!({"read_only_roots":["relative/path"]}),
        json!({"read_only_roots":["./relative"]}),
        json!({"read_only_roots":[""]}),
        json!({"read_only_roots":["/tmp/a","/tmp/a"]}),
        json!({"read_only_roots":["/tmp/bad\u{0}path"]}),
        json!({"read_only_roots":["/tmp/bad\npath"]}),
        json!({"session_retention_days":"7"}),
        json!({"session_retention_days":366}),
        json!({"archived_tool_limit_kb":-1}),
        json!({"archived_tool_limit_kb":1_025}),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":1,"changes":changes.clone()})).unwrap();
        assert!(update.validate().is_err(), "{changes}");
    }

    let boundary = format!("/{}", "a".repeat(4095));
    assert_eq!(boundary.len(), 4096);
    let oversized = format!("/{}", "a".repeat(4096));
    let too_many = (0..33)
        .map(|index| json!(format!("/tmp/root-{index}")))
        .collect::<Vec<_>>();
    for changes in [
        json!({"read_only_roots":[oversized]}),
        json!({"read_only_roots":too_many}),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":1,"changes":changes.clone()})).unwrap();
        assert!(update.validate().is_err(), "{changes}");
    }

    let exactly_32 = (0..32)
        .map(|index| json!(format!("/tmp/root-{index}")))
        .collect::<Vec<_>>();
    for changes in [
        json!({"sandbox_network":true}),
        json!({"sandbox_network":null}),
        json!({"read_only_roots":[]}),
        json!({"read_only_roots":null}),
        json!({"read_only_roots":["/", "/tmp/reference", "/var/lib/spore"]}),
        json!({"read_only_roots":[boundary]}),
        json!({"read_only_roots":exactly_32}),
        json!({"compact_keep_recent_tokens":20_000}),
        json!({"compact_keep_recent_tokens":0}),
        json!({"compact_summary_tokens":16_384}),
        json!({"compact_summary_tokens":0}),
        json!({"session_retention_days":7}),
        json!({"session_retention_days":0}),
        json!({"session_retention_days":null}),
        json!({"archived_tool_limit_kb":32}),
        json!({"archived_tool_limit_kb":0}),
        json!({"archived_tool_limit_kb":null}),
    ] {
        let update: Update =
            serde_json::from_value(json!({"revision":1,"changes":changes.clone()})).unwrap();
        update
            .validate()
            .unwrap_or_else(|error| panic!("{changes}: {error}"));
    }
}

#[test]
fn every_config_key_is_either_live_or_restarted() {
    // Keys the server applies to the running session without a new process.
    let live = [
        "mode",
        "compact_reserve_tokens",
        "compact_threshold_percent",
        "compact_after_tokens",
        "compact_keep_recent_tokens",
        "compact_summary_tokens",
        // The budget is fixed when the session builds its tools.
        "job_budget_ms",
        // A restart cannot resume this session name in the new state directory.
        "state_dir",
        // Storage bounds reach the running process, so `/storage clean` uses them.
        "session_retention_days",
        "archived_tool_limit_kb",
    ];
    let mut restarted = std::collections::BTreeSet::new();
    for key in RESTART_KEYS {
        assert!(CONFIG_KEYS.contains(&key), "{key} is not a config key");
        assert!(restarted.insert(key), "{key} is listed twice");
        assert!(!live.contains(&key), "{key} applies without a restart");
    }
    for key in CONFIG_KEYS {
        assert!(
            restarted.contains(key) || live.contains(&key),
            "{key} has no restart rule"
        );
    }
}

#[test]
fn restart_keys_reports_only_the_changed_launch_settings() {
    let update: Update = serde_json::from_value(json!({
        "revision":1,
        "changes":{"tools":["read"],"mode":"act","sandbox_network":true}
    }))
    .unwrap();
    assert_eq!(
        restart_keys(&update.changes),
        vec!["sandbox_network".to_string(), "tools".to_string()]
    );
    let quiet: Update =
        serde_json::from_value(json!({"revision":1,"changes":{"mode":"plan"}})).unwrap();
    assert!(restart_keys(&quiet.changes).is_empty());
}

#[test]
fn web_network_is_an_editable_boolean_that_defaults_on_and_restarts() {
    use spore_protocol::settings::{RESETTABLE, choices, default_value, kind, title};

    assert_eq!(kind("web_network"), "boolean");
    assert_eq!(title("web_network"), "Web network");
    assert_eq!(default_value("web_network"), json!(true));
    assert_eq!(choices("web_network"), vec![json!(false), json!(true)]);
    assert!(RESETTABLE.contains(&"web_network"));
    assert!(CONFIG_KEYS.contains(&"web_network"));
    assert!(RESTART_KEYS.contains(&"web_network"));
    for value in [json!(true), json!(false), json!(null)] {
        let update: Update =
            serde_json::from_value(json!({"revision":1,"changes":{"web_network":value}})).unwrap();
        update
            .validate()
            .expect("a boolean or a null reset is valid");
    }
    for value in [json!("yes"), json!(1)] {
        let update: Update =
            serde_json::from_value(json!({"revision":1,"changes":{"web_network":value}})).unwrap();
        assert!(update.validate().is_err(), "{value}");
    }
}

#[test]
fn rotation_settings_accept_booleans() {
    for key in ["provider_rotation", "auto_continue_on_quota"] {
        for value in [json!(true), json!(false)] {
            let mut changes = serde_json::Map::new();
            changes.insert(key.into(), value);
            let update: Update =
                serde_json::from_value(json!({"revision": 3, "changes": changes})).unwrap();
            update.validate().expect("a boolean is valid");
        }
        let mut changes = serde_json::Map::new();
        changes.insert(key.into(), json!("yes"));
        let update: Update =
            serde_json::from_value(json!({"revision": 3, "changes": changes})).unwrap();
        assert!(update.validate().is_err(), "{key}");
    }
}

#[test]
fn reset_defaults_match_a_fresh_configuration() {
    use spore_protocol::settings::{DEFAULT_COMPACT_AFTER_TOKENS, DEFAULT_TOOLS, default_value};
    assert_eq!(
        default_value("compact_after_tokens"),
        json!(DEFAULT_COMPACT_AFTER_TOKENS)
    );
    assert_eq!(default_value("tools"), json!(DEFAULT_TOOLS));
}
