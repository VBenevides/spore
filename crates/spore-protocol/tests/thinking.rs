use serde_json::json;
use spore_protocol::settings::Update;
use std::collections::BTreeMap;

#[test]
fn thinking_settings_accept_known_levels_and_default_but_reject_unknown_values() {
    for level in ["none", "minimal", "low", "medium", "high", "xhigh", "max"] {
        Update {
            revision: 0,
            changes: BTreeMap::from([("reasoning_effort".into(), json!(level))]),
        }
        .validate()
        .unwrap();
    }
    Update {
        revision: 0,
        changes: BTreeMap::from([("reasoning_effort".into(), json!(null))]),
    }
    .validate()
    .unwrap();
    for value in [json!("invalid"), json!("off"), json!(true), json!(7)] {
        assert!(
            Update {
                revision: 0,
                changes: BTreeMap::from([("reasoning_effort".into(), value)])
            }
            .validate()
            .is_err()
        );
    }
}
