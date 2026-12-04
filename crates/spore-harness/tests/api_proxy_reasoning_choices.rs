use serde_json::{Value, json};
use spore_harness::{config::Config, settings_store::Store};
use spore_models::http::Kind;

#[test]
fn picker_uses_proxy_route_instead_of_unrelated_session_model() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("settings.json"));
    let mut config = Config {
        state_dir: root.path().into(),
        provider: Some(Kind::OpenAi),
        model: Some("gpt-4.1".into()),
        ..Default::default()
    };
    let choices = |config: &Config| -> Vec<Value> {
        store
            .snapshot(config)
            .unwrap()
            .entries
            .into_iter()
            .find(|entry| entry.key == "api_proxy.reasoning_level")
            .unwrap()
            .choices
    };
    assert_eq!(choices(&config), vec![json!("default")]);
    config.api_proxy.provider_model = "openai/o3".into();
    let mut expected = vec![json!("default")];
    expected.extend(
        spore_harness::reasoning::reasoning_levels(Kind::OpenAi, root.path(), "o3")
            .into_iter()
            .map(|level| json!(level.as_str())),
    );
    assert!(expected.len() > 1);
    assert_eq!(choices(&config), expected);
    config.api_proxy.provider_model = "current".into();
    config.model = Some("o3".into());
    assert_eq!(choices(&config), expected);
    config.provider = None;
    assert_eq!(choices(&config), vec![json!("default")]);
}
