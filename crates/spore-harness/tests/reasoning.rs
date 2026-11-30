use spore_harness::config::Config;
use spore_models::{ReasoningEffort, http::Kind};
#[test]
fn reasoning_preference_roundtrips_and_rejects_unsupported_model_changes() {
    let mut config = Config {
        provider: Some(Kind::OpenAi),
        model: Some("gpt-5".into()),
        reasoning_effort: Some(ReasoningEffort::High),
        ..Default::default()
    };
    config.validate().unwrap();
    let restored: Config = serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
    assert_eq!(restored.reasoning_effort, Some(ReasoningEffort::High));
    config.model = Some("gpt-4.1".into());
    assert!(config.validate().is_err());
    config.reasoning_effort = None;
    config.validate().unwrap();
    config.provider = Some(Kind::Claude);
    config.reasoning_effort = Some(ReasoningEffort::Low);
    assert!(config.validate().is_err());
    assert!(
        spore_protocol::settings::choices("reasoning_effort").contains(&serde_json::Value::Null)
    );
}
