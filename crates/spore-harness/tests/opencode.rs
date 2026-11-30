use serde_json::json;
use spore_harness::{application::Application, config::Config, state::credential_store};
use spore_models::{
    auth::{Credential, Secret},
    http::Kind,
};

#[tokio::test]
async fn both_routes_support_selection_key_login_and_separate_stored_credentials() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let state = root.path().join("state");
    let config = Config {
        workspace,
        state_dir: state.clone(),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    for route in ["opencode", "opencode-go"] {
        app.add_model(route, "kimi-k3").unwrap();
        app.select_model(route, "kimi-k3").unwrap();
        let models = app.list_models().unwrap();
        assert!(
            models
                .iter()
                .any(|model| model["provider"] == route && model["current"] == true)
        );
    }
    let challenge = app.begin_login("opencode").await.unwrap();
    assert_eq!(challenge["method"], "api_key");
    assert!(challenge["url"].is_null());
    app.cancel_login().await;
    let store = credential_store(&state);
    store
        .put(
            Kind::OpenCode.credential_id(),
            Credential::ApiKey {
                key: Secret::new("zen-fixture"),
            },
        )
        .unwrap();
    store
        .put(
            Kind::OpenCodeGo.credential_id(),
            Credential::ApiKey {
                key: Secret::new("go-fixture"),
            },
        )
        .unwrap();
    store.remove(Kind::OpenCode.credential_id()).unwrap();
    assert!(store.get("opencode").unwrap().is_none());
    assert!(store.get("opencode-go").unwrap().is_some());
    app.shutdown().await.unwrap();
}

#[test]
fn settings_and_configuration_accept_the_same_route_names() {
    for (name, kind) in [
        ("opencode", Kind::OpenCode),
        ("opencode-go", Kind::OpenCodeGo),
    ] {
        let config: Config = serde_json::from_value(json!({"provider": name})).unwrap();
        assert_eq!(config.provider, Some(kind));
        assert_eq!(config.model_id(), "kimi-k3");
        assert!(spore_protocol::settings::choices("provider").contains(&json!(name)));
    }
}
