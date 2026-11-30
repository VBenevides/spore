use spore_harness::{config::Config, settings_store::Store, state::credential_store};
use spore_models::auth::Credential;

#[test]
fn snapshots_expose_authentication_status_but_never_secret_values() {
    let root = tempfile::tempdir().unwrap();
    let secret = "fake-settings-secret-must-not-escape";
    credential_store(root.path())
        .put("openai-api", Credential::api_key(secret))
        .unwrap();
    let config = Config {
        state_dir: root.path().into(),
        endpoint: Some(format!(
            "https://user:{secret}@example.invalid/?token={secret}"
        )),
        ..Config::default()
    };
    let snapshot = Store::new(root.path().join("settings.json"))
        .snapshot(&config)
        .unwrap();
    let text = serde_json::to_string(&snapshot).unwrap();
    assert!(!text.contains(secret));
    assert!(!format!("{snapshot:?}").contains(secret));
    assert!(
        snapshot
            .entries
            .iter()
            .any(|e| e.key == "auth.openai" && e.value.as_str().unwrap().contains("configured"))
    );
    assert!(
        snapshot
            .entries
            .iter()
            .filter(|e| e.key.starts_with("auth."))
            .all(|e| e.restriction.is_some())
    );
}
