use serde_json::json;
use spore_harness::settings::authorize;
use spore_protocol::settings::Update;

#[test]
fn privilege_explanations_come_from_server_inventory_without_live_mutation() {
    let config = spore_harness::config::Config::default();
    let before = serde_json::to_value(&config).unwrap();
    let snapshot = spore_harness::settings::inventory(&config);
    for key in ["backend", "permission_mode", "tools"] {
        let entry = snapshot.entries.iter().find(|e| e.key == key).unwrap();
        assert!(entry.confirmation.as_ref().unwrap().contains("restart"));
    }
    for key in ["backend", "tools"] {
        let entry = snapshot.entries.iter().find(|e| e.key == key).unwrap();
        assert_eq!(entry.application, "applied by an automatic restart");
    }
    assert_eq!(
        snapshot
            .entries
            .iter()
            .find(|e| e.key == "mode")
            .unwrap()
            .application,
        "immediate after Apply"
    );
    assert!(
        snapshot
            .entries
            .iter()
            .find(|e| e.key == "interface.colors")
            .unwrap()
            .confirmation
            .is_none()
    );
    assert_eq!(serde_json::to_value(&config).unwrap(), before);
}
#[test]
fn updates_require_idle_trusted_client_and_matching_revision() {
    let update: Update =
        serde_json::from_value(json!({"revision":2,"changes":{"backend":"none","mode":"act"}}))
            .unwrap();
    assert!(authorize(&update, 2, false, true).is_ok());
    assert!(authorize(&update, 2, true, true).is_err());
    assert!(authorize(&update, 3, false, true).is_err());
    assert!(authorize(&update, 2, false, false).is_err());
    for key in [
        "endpoint",
        "state_dir",
        "workspace",
        "script",
        "modules",
        "allow_once",
        "approval",
        "mcp_server",
        "credential",
        "grant",
    ] {
        let u: Update =
            serde_json::from_value(json!({"revision":2,"changes":{key:"untrusted"}})).unwrap();
        assert!(authorize(&u, 2, false, true).is_err());
    }
}
