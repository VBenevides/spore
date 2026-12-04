use serde_json::json;
use spore_harness::{application::api_proxy_provider, config::Config};
use spore_models::http::Kind;
use spore_protocol::api_proxy::{self, Action};

#[test]
fn reasoning_setting_parses_validates_and_preserves_older_configurations() {
    let Action::Set { changes } = api_proxy::parse(&["set", "reasoning-level=high"]).unwrap()
    else {
        panic!()
    };
    assert_eq!(changes["api_proxy.reasoning_level"], "high");
    assert!(api_proxy::parse(&["set", "reasoning-level=invalid"]).is_err());
    let old: api_proxy::Config =
        serde_json::from_value(json!({"port":9001,"provider_model":"current"})).unwrap();
    assert_eq!(old.reasoning_level, "default");
    for level in api_proxy::REASONING_CHOICES {
        let config = api_proxy::Config {
            reasoning_level: level.into(),
            ..Default::default()
        };
        assert!(config.validate().is_ok());
        let roundtrip: api_proxy::Config =
            serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
        assert_eq!(config, roundtrip);
    }
}

#[test]
fn explicit_proxy_level_is_checked_for_current_and_explicit_routes() {
    let root = tempfile::tempdir().unwrap();
    let mut config = Config {
        state_dir: root.path().into(),
        provider: Some(Kind::OpenAi),
        model: Some("gpt-4.1".into()),
        ..Default::default()
    };
    // This model does not support reasoning. An explicit level must not be
    // silently ignored, including when the proxy uses an explicit route.
    config.api_proxy.reasoning_level = "high".into();
    assert!(api_proxy_provider(&config, "current").is_err());
    assert!(api_proxy_provider(&config, "openai/gpt-4.1").is_err());
    config.api_proxy.reasoning_level = "default".into();
    assert!(api_proxy_provider(&config, "openai/gpt-4.1").is_ok());
}
