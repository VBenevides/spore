use serde_json::json;
use spore_harness::{config::Config, settings_store::Store};
use spore_protocol::{api_proxy, settings::Update};

fn update(revision: u64, changes: serde_json::Value) -> Update {
    serde_json::from_value(json!({"revision": revision, "changes": changes})).unwrap()
}

#[test]
fn proxy_defaults_partial_updates_reset_and_reload() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("settings.json"));
    let defaults = api_proxy::Config::default();
    assert_eq!(defaults.port, 9001);
    assert_eq!(defaults.provider_model, "current");
    assert_eq!(defaults.compatibility, api_proxy::Compatibility::Auto);
    store
        .apply(&update(
            0,
            json!({"api_proxy.port": 9012, "api_proxy.provider_model": "codex/gpt-5.4"}),
        ))
        .unwrap();
    store
        .apply(&update(1, json!({"api_proxy.compatibility": "anthropic"})))
        .unwrap();
    let config = Config::load(&root.path().join("config.yml")).unwrap();
    assert_eq!(config.api_proxy.port, 9012);
    assert_eq!(config.api_proxy.provider_model, "codex/gpt-5.4");
    assert_eq!(
        config.api_proxy.compatibility,
        api_proxy::Compatibility::Anthropic
    );
    assert_eq!(
        store
            .snapshot(&config)
            .unwrap()
            .entries
            .iter()
            .find(|entry| entry.key == "api_proxy.compatibility")
            .unwrap()
            .choices
            .len(),
        4
    );
    let snapshot = store.snapshot(&config).unwrap();
    let port = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == "api_proxy.port")
        .unwrap();
    assert_eq!(port.saved, Some(json!(9012)));
    store
        .apply(&update(2, json!({"api_proxy.port": null})))
        .unwrap();
    assert_eq!(
        Config::load(&root.path().join("config.yml"))
            .unwrap()
            .api_proxy
            .port,
        9001
    );
}

#[test]
fn invalid_updates_and_failed_writes_preserve_saved_configuration() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("settings.json"));
    store
        .apply(&update(0, json!({"api_proxy.port": 9020})))
        .unwrap();
    let path = root.path().join("config.yml");
    let before = std::fs::read(&path).unwrap();
    for changes in [
        json!({"api_proxy.port": 0}),
        json!({"api_proxy.port": 65536}),
        json!({"api_proxy.port": -1}),
        json!({"api_proxy.provider_model": "missing/model"}),
        json!({"api_proxy.provider_model": "codex/"}),
        json!({"api_proxy.provider_model": "codex/model\n"}),
        json!({"api_proxy.compatibility": "grpc"}),
    ] {
        assert!(store.apply(&update(1, changes)).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    // An occupied destination prevents the atomic rename without changing config.yml.
    std::fs::create_dir(root.path().join("blocked.json")).unwrap();
    let blocked = Store::new(root.path().join("blocked.json"));
    assert!(
        blocked
            .apply(&update(0, json!({"api_proxy.port": 9021})))
            .is_err()
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn body_limit_defaults_to_16_mib_and_refuses_values_outside_the_bounds() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("settings.json"));
    let defaults = api_proxy::Config::default();
    assert_eq!(defaults.max_body_bytes, 16 * 1024 * 1024);
    store
        .apply(&update(0, json!({"api_proxy.max_body_bytes": 33_554_432})))
        .unwrap();
    assert_eq!(
        Config::load(&root.path().join("config.yml"))
            .unwrap()
            .api_proxy
            .max_body_bytes,
        33_554_432
    );
    let path = root.path().join("config.yml");
    let before = std::fs::read(&path).unwrap();
    for value in [
        json!(0),
        json!(1023),
        json!(api_proxy::MAX_BODY_BYTES + 1),
        json!("big"),
    ] {
        assert!(
            store
                .apply(&update(1, json!({"api_proxy.max_body_bytes": value})))
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    let snapshot = store.snapshot(&Config::load(&path).unwrap()).unwrap();
    let entry = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == "api_proxy.max_body_bytes")
        .unwrap();
    assert_eq!(entry.saved, Some(json!(33_554_432)));
    assert_eq!(entry.kind, "number");
}
