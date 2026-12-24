use serde_json::{Value, json};
use spore_harness::{config::Config, settings, settings_store::Store};
use spore_protocol::settings::{self as schema, Update};

const KEY: &str = "sandbox_ssh_agent";

fn update(revision: u64, value: Value) -> Update {
    Update {
        revision,
        changes: [(KEY.into(), value)].into(),
    }
}

#[test]
fn ssh_agent_is_an_opt_in_boolean_with_a_restart_and_risk_confirmation() {
    let config = Config::default();
    assert!(!config.sandbox_ssh_agent);
    assert_eq!(schema::default_value(KEY), json!(false));
    assert_eq!(schema::kind(KEY), "boolean");
    assert_eq!(schema::group(KEY), schema::GROUP_SANDBOX);
    assert_eq!(schema::choices(KEY), vec![json!(false), json!(true)]);
    assert!(schema::CONFIG_KEYS.contains(&KEY));
    assert!(schema::RESETTABLE.contains(&KEY));
    assert!(schema::RESTART_KEYS.contains(&KEY));
    for value in [json!(false), json!(true), Value::Null] {
        let change = update(0, value);
        change.validate().unwrap();
        assert_eq!(schema::restart_keys(&change.changes), vec![KEY]);
    }
    for value in [json!("true"), json!(1), json!([]), json!({})] {
        assert!(update(0, value).validate().is_err());
    }
    let snapshot = settings::inventory(&config);
    let entry = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == KEY)
        .unwrap();
    assert_eq!(entry.value, json!(false));
    assert_eq!(entry.default, json!(false));
    assert_eq!(entry.kind, "boolean");
    assert_eq!(entry.group, schema::GROUP_SANDBOX);
    assert!(entry.restriction.is_none());
    assert_eq!(entry.application, "applied by an automatic restart");
    let warning = entry
        .confirmation
        .as_deref()
        .expect("security confirmation");
    for risk in [
        "sandbox commands authenticate and sign with loaded keys",
        "Private keys are not exposed",
        "not GitHub-scoped",
        "restart that Apply performs",
    ] {
        assert!(warning.contains(risk), "missing risk: {risk}");
    }
}

#[test]
fn ssh_agent_setting_is_restricted_on_other_backends_and_read_only_hosts() {
    for backend in ["none", "docker", "podman"] {
        let config = Config {
            backend: backend.into(),
            ..Default::default()
        };
        let snapshot = settings::inventory(&config);
        let entry = snapshot
            .entries
            .iter()
            .find(|entry| entry.key == KEY)
            .unwrap();
        assert!(entry.restriction.as_deref().unwrap().contains("Bubblewrap"));
    }
    let mut config = Config::default();
    config.force_read_only_host("test host inspection");
    assert!(!config.sandbox_ssh_agent);
    let snapshot = settings::inventory(&config);
    assert!(
        snapshot
            .entries
            .iter()
            .find(|entry| entry.key == KEY)
            .unwrap()
            .restriction
            .is_some()
    );
}

#[test]
fn ssh_agent_saved_toggle_round_trips_and_reset_restores_false() {
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        state_dir: root.path().to_path_buf(),
        ..Default::default()
    };
    let store = Store::new(root.path().join("settings.json"));
    let initial = store.snapshot(&config).unwrap();
    let saved = store.apply(&update(initial.revision, json!(true))).unwrap();
    let mut next = Config::load(&root.path().join("config.yml")).unwrap();
    spore_harness::settings_store::apply_defaults(&mut next, &[]).unwrap();
    assert!(next.sandbox_ssh_agent);
    assert!(
        !config.sandbox_ssh_agent,
        "saving does not mutate the active process"
    );
    assert!(
        !store.load().unwrap().values.contains_key(KEY),
        "general settings live in config.yml"
    );
    let snapshot = store.snapshot(&config).unwrap();
    let entry = snapshot
        .entries
        .iter()
        .find(|entry| entry.key == KEY)
        .unwrap();
    assert_eq!(entry.value, json!(false));
    assert_eq!(entry.saved, Some(json!(true)));
    store.apply(&update(saved.revision, Value::Null)).unwrap();
    let reset = Config::load(&root.path().join("config.yml")).unwrap();
    assert!(!reset.sandbox_ssh_agent);
    assert_eq!(
        store
            .snapshot(&reset)
            .unwrap()
            .entries
            .iter()
            .find(|entry| entry.key == KEY)
            .unwrap()
            .saved,
        Some(json!(false))
    );
    assert!(
        store.apply(&update(saved.revision, json!(true))).is_err(),
        "stale changes remain rejected"
    );
}
