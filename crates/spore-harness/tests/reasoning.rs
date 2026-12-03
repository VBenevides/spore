use spore_harness::{
    config::Config,
    default_models::{DefaultModel, DefaultModels},
};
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
    config.resolve_reasoning();
    assert_eq!(config.reasoning_effort, None);
    config.validate().unwrap();
    config.reasoning_effort = None;
    config.validate().unwrap();
    config.provider = Some(Kind::Claude);
    config.reasoning_effort = Some(ReasoningEffort::Low);
    config.resolve_reasoning();
    assert_eq!(config.reasoning_effort, None);
    config.validate().unwrap();
    assert!(
        spore_protocol::settings::choices("reasoning_effort").contains(&serde_json::Value::Null)
    );
}

fn route_config(
    root: &std::path::Path,
    provider: Kind,
    model: &str,
    thinking: ReasoningEffort,
) -> Config {
    Config {
        state_dir: root.to_path_buf(),
        default_models: Some(DefaultModels {
            primary: Some(DefaultModel {
                provider,
                model: model.into(),
                thinking: Some(thinking),
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn stored_reasoning_resolves_to_the_highest_supported_level() {
    let root = tempfile::tempdir().unwrap();
    for (provider, model, thinking, resolved) in [
        (
            Kind::OpenCodeGo,
            "deepseek-v4-pro",
            ReasoningEffort::Low,
            Some(ReasoningEffort::Max),
        ),
        (
            Kind::OpenCodeGo,
            "deepseek-v4.1-flash",
            ReasoningEffort::Minimal,
            Some(ReasoningEffort::Max),
        ),
        (
            Kind::OpenCodeGo,
            "deepseek-v4.1-flash",
            ReasoningEffort::High,
            Some(ReasoningEffort::High),
        ),
        (
            Kind::OpenCodeGo,
            "hy4-flash",
            ReasoningEffort::High,
            Some(ReasoningEffort::High),
        ),
        (
            Kind::OpenCodeGo,
            "gpt-6-luna-decision",
            ReasoningEffort::High,
            None,
        ),
        (Kind::OpenAi, "gpt-4.1", ReasoningEffort::High, None),
    ] {
        let mut config = route_config(root.path(), provider, model, thinking);
        config.resolve_reasoning();
        assert_eq!(
            config
                .default_models
                .as_ref()
                .unwrap()
                .primary
                .as_ref()
                .unwrap()
                .thinking,
            resolved,
            "{model} {thinking:?}"
        );
        config.validate().unwrap();
    }
}

#[test]
fn unsupported_saved_default_route_loads_with_the_resolved_level() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.yml");
    let mut config = route_config(
        root.path(),
        Kind::OpenCodeGo,
        "gpt-6-luna-decision",
        ReasoningEffort::High,
    );
    config.provider = Some(Kind::OpenCodeGo);
    config.model = Some("gpt-6-luna-decision".into());
    config.save_yaml(&path).unwrap();

    let loaded = Config::load(&path).unwrap();
    assert_eq!(loaded.reasoning_effort, None);
    assert_eq!(
        loaded
            .default_models
            .as_ref()
            .unwrap()
            .primary
            .as_ref()
            .unwrap()
            .thinking,
        None
    );

    let path = root.path().join("high.yml");
    let config = route_config(
        root.path(),
        Kind::OpenCodeGo,
        "deepseek-v4-pro",
        ReasoningEffort::Low,
    );
    config.save_yaml(&path).unwrap();
    let loaded = Config::load(&path).unwrap();
    assert_eq!(
        loaded
            .default_models
            .as_ref()
            .unwrap()
            .primary
            .as_ref()
            .unwrap()
            .thinking,
        Some(ReasoningEffort::Max)
    );
}
