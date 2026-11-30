use serde_json::json;
use spore_harness::{config::Config, default_models::DefaultModels, settings_store::Store};
use spore_protocol::settings::Update;
use std::collections::BTreeMap;

#[test]
fn later_slots_persist_in_order_and_support_route_updates() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = root.path().join("state");
    spore_harness::state::ensure_private_dir(&state_dir).unwrap();
    let config = Config {
        state_dir: state_dir.clone(),
        default_models: Some(DefaultModels::default()),
        ..Default::default()
    };
    let path = spore_harness::state::config_path(&state_dir);
    config.save_yaml(&path).unwrap();
    let store = Store::new(state_dir.join("settings.json"));
    let slots = ["quinary", "senary", "septenary"];
    store.apply(&Update {
        revision: store.snapshot(&config).unwrap().revision,
        changes: slots.iter().map(|slot| (
            format!("default_models.{slot}"),
            json!({"provider":"openai","model":format!("fixture-{slot}"),"thinking":null}),
        )).collect::<BTreeMap<_, _>>(),
    }).unwrap();
    let saved = Config::load(&path).unwrap();
    let mut defaults = saved.default_models.unwrap();
    assert_eq!(
        defaults.routes().map(|(slot, _)| slot).collect::<Vec<_>>(),
        slots
    );
    for slot in slots {
        assert!(
            defaults
                .route_mut(spore_models::http::Kind::OpenAi, &format!("fixture-{slot}"))
                .is_some()
        );
    }
}
