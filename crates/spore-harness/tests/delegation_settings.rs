use serde_json::json;
use spore_harness::{config::Config, delegation::instructions, settings_store::Store};
use spore_protocol::settings::Update;

#[test]
fn delegation_is_on_by_default_and_limits_are_validated() {
    let mut config = Config::default();
    assert!(config.delegation_enabled);
    assert!(
        config
            .effective_tools()
            .iter()
            .any(|name| name == "delegate")
    );
    for value in [0, 9, usize::MAX] {
        config.max_agents = value;
        assert!(config.validate().is_err());
    }
    config.max_agents = 2;
    config.delegation_enabled = false;
    assert!(
        !config
            .effective_tools()
            .iter()
            .any(|name| name == "delegate")
    );
    config.delegation_enabled = true;
    config.backend = "none".into();
    assert!(config.validate().unwrap_err().contains("isolated"));
    let prompt = instructions(3);
    for requirement in [
        "3 concurrent",
        "fresh contexts",
        "non-overlapping",
        "wait",
        "unverified",
        "never merged automatically",
    ] {
        assert!(prompt.contains(requirement), "missing {requirement}");
    }
}

#[test]
fn settings_preserve_the_toggle_and_limit_for_the_next_launch() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    std::fs::create_dir_all(&config.state_dir).unwrap();
    let store = Store::new(config.state_dir.join("settings.json"));
    let initial = store.snapshot(&config).unwrap();
    for (key, value) in [
        ("delegation_enabled", json!(true)),
        ("max_agents", json!(4)),
    ] {
        let item = initial
            .entries
            .iter()
            .find(|setting| setting.key == key)
            .unwrap();
        assert!(item.restriction.is_none());
        let invalid: Update = serde_json::from_value(json!({"revision":initial.revision,"changes":{key: if key == "max_agents" { json!(0) } else { json!("yes") }}})).unwrap();
        assert!(invalid.validate().is_err());
        assert!(item.choices.contains(&value));
    }
    let update: Update = serde_json::from_value(
        json!({"revision":initial.revision,"changes":{"delegation_enabled":true,"max_agents":4}}),
    )
    .unwrap();
    store.apply(&update).unwrap();
    let mut next = Config::load(&config.state_dir.join("config.yml")).unwrap();
    spore_harness::settings_store::apply_defaults(&mut next, &[]).unwrap();
    assert!(next.delegation_enabled);
    assert_eq!(next.max_agents, 4);
    let saved = store.load().unwrap();
    assert!(!saved.values.contains_key("delegation_enabled"));
    assert!(!saved.values.contains_key("max_agents"));
}
