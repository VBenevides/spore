use serde_json::{Value, json};
use spore_protocol::settings::{DEFAULT_MODEL_KEYS, Update, restart_keys};
use std::collections::BTreeMap;

fn update(key: &str, value: Value) -> Update {
    Update {
        revision: 0,
        changes: BTreeMap::from([(key.into(), value)]),
    }
}

#[test]
fn default_slots_accept_bounded_routes_thinking_and_clear() {
    for key in DEFAULT_MODEL_KEYS {
        for thinking in [
            json!(null),
            json!("none"),
            json!("low"),
            json!("high"),
            json!("max"),
        ] {
            let change = update(
                key,
                json!({"provider":"codex","model":"gpt-6.1-sol","thinking":thinking}),
            );
            change.validate().unwrap();
            assert_eq!(restart_keys(&change.changes), [key]);
        }
        update(key, Value::Null).validate().unwrap();
    }
}

#[test]
fn default_routes_reject_unknown_slots_providers_fields_and_unbounded_input() {
    for value in [
        json!("codex/model"),
        json!([]),
        json!({"provider":"other","model":"model"}),
        json!({"provider":"codex","model":""}),
        json!({"provider":"codex","model":"bad\nmodel"}),
        json!({"provider":"codex","model":"model","thinking":"invalid"}),
        json!({"provider":"codex","model":"model","thinking":true}),
        json!({"provider":"codex","model":"model","credential":"not-allowed"}),
        json!({"provider":"codex","model":"x".repeat(257)}),
    ] {
        assert!(update(DEFAULT_MODEL_KEYS[0], value).validate().is_err());
    }
    assert!(
        update(
            "default_models.fifth",
            json!({"provider":"codex","model":"model"})
        )
        .validate()
        .is_err()
    );
}
