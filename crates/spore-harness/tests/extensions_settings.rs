use serde_json::json;
use spore_harness::{config::Config, settings_store::Store};
use spore_protocol::settings::Update;
use std::collections::BTreeMap;

#[test]
fn extension_flags_persist_reload_and_reset_without_editable_install_status() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("settings.json"));
    let config = Config {
        state_dir: root.path().into(),
        ..Config::default()
    };
    let snapshot = store.snapshot(&config).unwrap();
    for name in spore_protocol::extensions::NAMES {
        let key = format!("extensions.{name}");
        let enabled = snapshot.entries.iter().find(|row| row.key == key).unwrap();
        assert_eq!(enabled.value, json!(true));
        assert_eq!(enabled.default, json!(true));
        assert!(enabled.restriction.is_none());
        assert!(enabled.description.chars().count() <= 80);
        let installed = snapshot
            .entries
            .iter()
            .find(|row| row.key == format!("{key}.installed"))
            .unwrap();
        assert!(installed.value.is_boolean());
        assert!(installed.restriction.is_some());
        let update = Update {
            revision: snapshot.revision,
            changes: BTreeMap::from([(installed.key.clone(), json!(true))]),
        };
        assert!(update.validate().is_err());
    }
    store
        .apply(&Update {
            revision: snapshot.revision,
            changes: BTreeMap::from([
                ("extensions.typst".into(), json!(false)),
                ("extensions.ouro".into(), json!(false)),
            ]),
        })
        .unwrap();
    let loaded = Config::load(&spore_harness::state::config_path(root.path())).unwrap();
    assert!(!loaded.extensions.typst);
    assert!(!loaded.extensions.ouro);
    // config.yml is loaded by startup before apply_defaults.
    let mut startup = loaded;
    spore_harness::settings_store::apply_defaults(&mut startup, &[]).unwrap();
    assert!(!startup.extensions.typst);
    let saved = store.snapshot(&startup).unwrap();
    assert_eq!(
        saved
            .entries
            .iter()
            .find(|row| row.key == "extensions.ouro")
            .unwrap()
            .saved,
        Some(json!(false))
    );
    store
        .apply(&Update {
            revision: saved.revision,
            changes: BTreeMap::from([("extensions.typst".into(), json!(null))]),
        })
        .unwrap();
    let reset = Config::load(&spore_harness::state::config_path(root.path())).unwrap();
    assert!(reset.extensions.typst);
    assert!(!reset.extensions.ouro);
}

#[test]
fn configuration_rejects_unknown_extensions_and_non_boolean_flags() {
    assert!(serde_json::from_value::<Config>(json!({"extensions":{"other":true}})).is_err());
    assert!(serde_json::from_value::<Config>(json!({"extensions":{"ouro":"yes"}})).is_err());
    for key in [
        "extensions.other",
        "extensions.typst.installed",
        "extensions.ouro.installed",
    ] {
        assert!(
            Update {
                revision: 0,
                changes: BTreeMap::from([(key.into(), json!(true))])
            }
            .validate()
            .is_err()
        );
    }
}
