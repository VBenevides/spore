use serde_json::json;
use spore_harness::{
    config::{Config, Overrides, Profile},
    settings_store::{Store, apply_defaults},
};
use spore_policy::Mode;

fn tools(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).into()).collect()
}

fn mode(config: &Config) -> &'static str {
    match config.mode {
        Mode::Ask => "ask",
        Mode::Act => "act",
    }
}

fn update(revision: u64, changes: serde_json::Value) -> spore_protocol::settings::Update {
    spore_protocol::settings::Update {
        revision,
        changes: serde_json::from_value(changes).unwrap(),
    }
}

fn saved_config(root: &std::path::Path) -> Config {
    let path = root.join("config.yml");
    if path.is_file() {
        let mut config = Config::load(&path).unwrap();
        config.state_dir = root.into();
        config
    } else {
        Config {
            state_dir: root.into(),
            ..Config::default()
        }
    }
}

#[test]
fn presets_have_fixed_mode_tools_approvals_delegation_and_network_values() {
    let mut default = Config {
        mode: Mode::Act,
        tools: tools(&["read", "write"]),
        tool_approvals: true,
        delegation_enabled: true,
        web_network: true,
        ..Config::default()
    };
    Profile::Default.apply(&mut default, &Overrides::default());
    assert_eq!(default.profile, Some(Profile::Default));
    assert_eq!(mode(&default), "act");
    assert_eq!(default.tools, tools(&["read", "write"]));
    assert!(default.tool_approvals);
    assert!(default.delegation_enabled);
    assert!(default.web_network);

    let mut minimal = Config::default();
    Profile::Minimal.apply(&mut minimal, &Overrides::default());
    assert_eq!(mode(&minimal), "ask");
    assert_eq!(minimal.tools, tools(&["read", "search"]));
    assert!(!minimal.tool_approvals);
    assert!(!minimal.delegation_enabled);
    assert!(!minimal.web_network);

    let mut review = Config::default();
    Profile::Review.apply(&mut review, &Overrides::default());
    assert_eq!(mode(&review), "act");
    assert_eq!(
        review.tools,
        tools(&["read", "write", "edit", "bash", "search"])
    );
    assert!(review.tool_approvals);
    assert!(!review.delegation_enabled);
    assert!(!review.web_network);

    let mut benchmark = Config::default();
    Profile::Benchmark.apply(&mut benchmark, &Overrides::default());
    assert_eq!(mode(&benchmark), "act");
    assert_eq!(benchmark.tools, tools(&["read", "search"]));
    assert!(!benchmark.tool_approvals);
    assert!(!benchmark.delegation_enabled);
    assert!(!benchmark.web_network);

    let mut yolo = Config {
        tools: tools(&["read", "write", "bash"]),
        web_network: true,
        ..Config::default()
    };
    Profile::Yolo.apply(&mut yolo, &Overrides::default());
    assert_eq!(mode(&yolo), "act");
    assert_eq!(yolo.tools, tools(&["read", "write", "bash"]));
    assert!(!yolo.tool_approvals);
    assert!(yolo.delegation_enabled);
    assert!(yolo.web_network);
    assert!(yolo.effective_tools().iter().any(|name| name == "delegate"));
}

#[test]
fn minimal_and_benchmark_exclude_mutation_and_shell_tools() {
    for profile in [Profile::Minimal, Profile::Benchmark] {
        let mut config = Config::default();
        profile.apply(&mut config, &Overrides::default());
        for forbidden in ["write", "edit", "bash"] {
            assert!(
                !config.tools.iter().any(|tool| tool == forbidden),
                "{profile:?} exposed {forbidden}"
            );
        }
    }
}

#[test]
fn review_requires_one_call_approvals() {
    let mut config = Config {
        tool_approvals: false,
        ..Config::default()
    };
    Profile::Review.apply(&mut config, &Overrides::default());
    assert!(config.tool_approvals);
    assert_eq!(mode(&config), "act");
}

#[test]
fn explicit_launch_values_beat_the_profile() {
    let overrides = Overrides {
        mode: Some(Mode::Act),
        tools: Some(tools(&["read"])),
        tool_approvals: Some(true),
        delegation_enabled: Some(false),
        web_network: Some(true),
        backend: Some("bubblewrap".into()),
    };
    let mut config = Config::default();
    overrides.apply(&mut config);
    Profile::Minimal.apply(&mut config, &overrides);
    assert_eq!(mode(&config), "act");
    assert_eq!(config.tools, tools(&["read"]));
    assert!(config.tool_approvals);
    assert!(!config.delegation_enabled);
    assert!(config.web_network);
    assert_eq!(config.backend, "bubblewrap");
}

#[test]
fn invalid_profiles_are_rejected_with_a_fixed_error() {
    for value in ["bogus", "Yolo", "ask", ""] {
        assert_eq!(Profile::parse(value).unwrap_err(), Profile::INVALID);
    }
    assert_eq!(Profile::parse("default").unwrap(), Profile::Default);
    assert_eq!(Profile::parse("minimal").unwrap(), Profile::Minimal);
    assert_eq!(Profile::parse("review").unwrap(), Profile::Review);
    assert_eq!(Profile::parse("benchmark").unwrap(), Profile::Benchmark);
    assert_eq!(Profile::parse("yolo").unwrap(), Profile::Yolo);
    assert!(serde_json::from_str::<Profile>(r#""bogus""#).is_err());
    let config: Config = serde_json::from_str(r#"{"profile":"review"}"#).unwrap();
    assert_eq!(config.profile, Some(Profile::Review));
}

#[test]
fn a_config_file_profile_respects_fields_present_in_that_file() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.json");
    std::fs::write(
        &path,
        r#"{"profile":"minimal","mode":"act","tools":["read","write"],"tool_approvals":true,"delegation_enabled":true,"web_network":true,"backend":"bubblewrap"}"#,
    )
    .unwrap();
    let config = Config::load(&path).unwrap();
    assert_eq!(config.profile, Some(Profile::Minimal));
    assert_eq!(mode(&config), "act");
    assert_eq!(config.tools, tools(&["read", "write"]));
    assert!(config.tool_approvals);
    assert!(config.delegation_enabled);
    assert!(config.web_network);
    assert_eq!(config.backend, "bubblewrap");
}

#[test]
fn saved_defaults_are_below_profile_and_explicit_flags() {
    let root = tempfile::tempdir().unwrap();
    Store::new(root.path().join("settings.json"))
        .apply(&update(
            0,
            json!({
                "mode": "act",
                "tools": ["write"],
                "backend": "none",
                "delegation_enabled": false
            }),
        ))
        .unwrap();

    let mut profile_wins = saved_config(root.path());
    apply_defaults(&mut profile_wins, &[]).unwrap();
    let overrides = Overrides::default();
    overrides.apply(&mut profile_wins);
    Profile::Minimal.apply(&mut profile_wins, &overrides);
    assert_eq!(mode(&profile_wins), "ask");
    assert_eq!(profile_wins.tools, tools(&["read", "search"]));
    assert!(!profile_wins.delegation_enabled);
    assert_eq!(profile_wins.backend, "none");

    let mut explicit_wins = saved_config(root.path());
    explicit_wins.mode = Mode::Act;
    explicit_wins.delegation_enabled = false;
    explicit_wins.backend = "bubblewrap".into();
    let overrides = Overrides {
        mode: Some(Mode::Act),
        delegation_enabled: Some(false),
        backend: Some("bubblewrap".into()),
        ..Overrides::default()
    };
    apply_defaults(
        &mut explicit_wins,
        &[
            "--act".into(),
            "--no-delegate".into(),
            "--backend".into(),
            "bubblewrap".into(),
        ],
    )
    .unwrap();
    overrides.apply(&mut explicit_wins);
    Profile::Minimal.apply(&mut explicit_wins, &overrides);
    assert_eq!(mode(&explicit_wins), "act");
    assert_eq!(explicit_wins.tools, tools(&["read", "search"]));
    assert!(!explicit_wins.delegation_enabled);
    assert_eq!(explicit_wins.backend, "bubblewrap");
    explicit_wins.validate().unwrap();

    let mut explicit_ask = saved_config(root.path());
    explicit_ask.mode = Mode::Ask;
    let overrides = Overrides {
        mode: Some(Mode::Ask),
        ..Overrides::default()
    };
    apply_defaults(&mut explicit_ask, &["--ask".into()]).unwrap();
    overrides.apply(&mut explicit_ask);
    Profile::Benchmark.apply(&mut explicit_ask, &overrides);
    assert_eq!(mode(&explicit_ask), "ask");
    explicit_ask.validate().unwrap();
}

#[test]
fn yolo_never_changes_the_backend_and_still_requires_isolation_for_delegation() {
    let mut explicit = Config::default();
    let overrides = Overrides {
        backend: Some("bubblewrap".into()),
        ..Overrides::default()
    };
    overrides.apply(&mut explicit);
    Profile::Yolo.apply(&mut explicit, &overrides);
    assert_eq!(explicit.backend, "bubblewrap");
    assert!(explicit.delegation_enabled);
    explicit.validate().unwrap();

    let mut none = Config {
        backend: "none".into(),
        delegation_enabled: false,
        ..Config::default()
    };
    Profile::Yolo.apply(&mut none, &Overrides::default());
    assert_eq!(none.backend, "none");
    let error = none.validate().unwrap_err();
    assert!(
        error.contains("delegation requires an isolated execution backend"),
        "{error}"
    );
}
