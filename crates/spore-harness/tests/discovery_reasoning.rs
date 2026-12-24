use spore_harness::{
    config::Config,
    model_discovery::{self, CACHE_VERSION},
};
use spore_models::{ReasoningEffort, ReasoningStyle, discovery::RemoteModel, http::Kind};
use std::path::Path;

fn state_dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn write_cache(state_dir: &Path, version: u32, routes: serde_json::Value) {
    let cache = serde_json::json!({"version": version, "routes": routes});
    std::fs::write(
        state_dir.join("model-discovery.json"),
        serde_json::to_vec(&cache).unwrap(),
    )
    .unwrap();
}

fn config(kind: Kind, model: &str, state_dir: &Path, effort: ReasoningEffort) -> Config {
    Config {
        provider: Some(kind),
        model: Some(model.into()),
        state_dir: state_dir.to_path_buf(),
        reasoning_effort: Some(effort),
        ..Default::default()
    }
}

#[test]
fn cache_v2_roundtrips_reasoning_metadata_and_limits() {
    assert_eq!(CACHE_VERSION, 2);
    let root = state_dir();
    write_cache(
        root.path(),
        2,
        serde_json::json!({
            "opencode-go": {
                "fetched_at": 1,
                "models": [{
                    "id": "deepseek-v4.1-flash",
                    "created": 1_700_000_000u64,
                    "context_tokens": 1_000_000,
                    "output_tokens": 384_000,
                    "reasoning_efforts": ["low", "high", "max"],
                    "reasoning_field": "reasoning_content"
                }]
            }
        }),
    );

    let cache = model_discovery::load(root.path());
    assert_eq!(cache.version, CACHE_VERSION);
    let entry = cache.routes.get("opencode-go").expect("cached route");
    assert_eq!(
        entry.models,
        vec![RemoteModel {
            id: "deepseek-v4.1-flash".into(),
            created: Some(1_700_000_000),
            context_tokens: Some(1_000_000),
            output_tokens: Some(384_000),
            supports_images: None,
            reasoning_efforts: Some(["low", "high", "max"].map(str::to_owned).to_vec()),
            reasoning_field: Some("reasoning_content".into()),
        }]
    );

    let plan =
        model_discovery::reasoning_plan(&Kind::OpenCodeGo, root.path(), "deepseek-v4.1-flash")
            .expect("discovered reasoning plan");
    assert_eq!(
        plan.supported,
        vec![
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Max,
        ]
    );
    assert_eq!(plan.style, ReasoningStyle::DeepSeek);
    assert_eq!(
        model_discovery::limits(Kind::OpenCodeGo, root.path(), "deepseek-v4.1-flash"),
        Some((1_000_000, 384_000))
    );
}

#[test]
fn cached_empty_effort_list_uses_the_default_reasoning_ladder() {
    let root = state_dir();
    write_cache(
        root.path(),
        2,
        serde_json::json!({
            "opencode-go": {
                "fetched_at": 1,
                "models": [{
                    "id": "glm-5",
                    "created": null,
                    "reasoning_efforts": []
                }]
            }
        }),
    );

    let plan = model_discovery::reasoning_plan(&Kind::OpenCodeGo, root.path(), "glm-5")
        .expect("reasoning without an effort ladder");
    assert_eq!(
        plan.supported,
        vec![
            ReasoningEffort::None,
            ReasoningEffort::Minimal,
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
        ]
    );
    assert_eq!(plan.style, ReasoningStyle::Chat);
    assert!(plan.supports_reasoning_effort);
}

#[test]
fn cached_non_reasoning_entry_has_no_plan() {
    let root = state_dir();
    write_cache(
        root.path(),
        2,
        serde_json::json!({
            "opencode-go": {
                "fetched_at": 1,
                "models": [{
                    "id": "deepseek-v4.1-flash",
                    "created": null,
                    "reasoning_efforts": null
                }]
            }
        }),
    );

    // The cache says this exact identity does not reason, so the reviewed
    // fallback must not override it.
    assert!(
        model_discovery::reasoning_plan(&Kind::OpenCodeGo, root.path(), "deepseek-v4.1-flash")
            .is_none()
    );
}

#[test]
fn old_cache_version_is_ignored() {
    let root = state_dir();
    write_cache(
        root.path(),
        1,
        serde_json::json!({
            "opencode-go": {
                "fetched_at": 1,
                "models": [
                    {
                        "id": "deepseek-v4.1-flash",
                        "created": null,
                        "context_tokens": 1_000_000,
                        "output_tokens": 384_000,
                        "reasoning_efforts": ["medium"]
                    },
                    {
                        "id": "unknown-model",
                        "created": null,
                        "reasoning_efforts": ["high"]
                    }
                ]
            }
        }),
    );

    let cache = model_discovery::load(root.path());
    assert_eq!(cache.version, CACHE_VERSION);
    assert!(cache.routes.is_empty(), "version 1 must not be reused");

    let plan =
        model_discovery::reasoning_plan(&Kind::OpenCodeGo, root.path(), "deepseek-v4.1-flash")
            .expect("reviewed fallback");
    assert_eq!(
        plan.supported,
        vec![
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Max,
        ]
    );
    assert!(
        model_discovery::reasoning_plan(&Kind::OpenCodeGo, root.path(), "unknown-model").is_none()
    );
}

#[test]
fn fallback_without_cache_stays_narrow() {
    let root = state_dir();
    assert!(!root.path().join("model-discovery.json").exists());

    let flash =
        model_discovery::reasoning_plan(&Kind::OpenCodeGo, root.path(), "deepseek-v4.1-flash")
            .expect("flash fallback");
    assert_eq!(
        flash.supported,
        vec![
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Max,
        ]
    );

    let pro = model_discovery::reasoning_plan(&Kind::OpenCodeGo, root.path(), "deepseek-v4-pro")
        .expect("pro fallback");
    assert_eq!(
        pro.supported,
        vec![ReasoningEffort::High, ReasoningEffort::Max]
    );

    assert!(model_discovery::reasoning_plan(&Kind::OpenCodeGo, root.path(), "unknown").is_none());
    assert!(
        model_discovery::reasoning_plan(&Kind::OpenAi, root.path(), "deepseek-v4.1-flash")
            .is_none()
    );
}

#[test]
fn cached_limits_are_bounded_and_only_apply_to_opencode_routes() {
    let root = state_dir();
    write_cache(
        root.path(),
        2,
        serde_json::json!({
            "opencode-go": {
                "fetched_at": 1,
                "models": [
                    {"id": "valid", "created": null, "context_tokens": 200_000, "output_tokens": 8_192},
                    {"id": "max-context", "created": null, "context_tokens": 10_000_000, "output_tokens": 8_192},
                    {"id": "equal", "created": null, "context_tokens": 100_000, "output_tokens": 100_000},
                    {"id": "zero", "created": null, "context_tokens": 0, "output_tokens": 0},
                    {"id": "zero-output", "created": null, "context_tokens": 200_000, "output_tokens": 0},
                    {"id": "tiny", "created": null, "context_tokens": 1_023, "output_tokens": 512},
                    {"id": "huge-context", "created": null, "context_tokens": 10_000_001, "output_tokens": 8_192},
                    {"id": "huge-output", "created": null, "context_tokens": 20_000_000, "output_tokens": 10_000_001},
                    {"id": "missing", "created": null}
                ]
            },
            "opencode": {
                "fetched_at": 1,
                "models": [{
                    "id": "opencode-valid",
                    "created": null,
                    "context_tokens": 64_000,
                    "output_tokens": 4_096
                }]
            },
            "openai-api": {
                "fetched_at": 1,
                "models": [{
                    "id": "openai-valid",
                    "created": null,
                    "context_tokens": 1_047_576,
                    "output_tokens": 32_768
                }]
            }
        }),
    );

    assert_eq!(
        model_discovery::limits(Kind::OpenCodeGo, root.path(), "valid"),
        Some((200_000, 8_192))
    );
    assert_eq!(
        model_discovery::limits(Kind::OpenCodeGo, root.path(), "max-context"),
        Some((10_000_000, 8_192))
    );
    for invalid in [
        "equal",
        "zero",
        "zero-output",
        "tiny",
        "huge-context",
        "huge-output",
        "missing",
    ] {
        assert_eq!(
            model_discovery::limits(Kind::OpenCodeGo, root.path(), invalid),
            None,
            "{invalid}"
        );
    }

    assert_eq!(
        model_discovery::limits(Kind::OpenCode, root.path(), "opencode-valid"),
        Some((64_000, 4_096))
    );
    assert_eq!(
        model_discovery::limits(Kind::OpenAi, root.path(), "openai-valid"),
        None
    );
    assert_eq!(
        model_discovery::limits(Kind::Anthropic, root.path(), "openai-valid"),
        None
    );
}

#[test]
fn config_validate_accepts_discovered_fallback_reasoning_levels() {
    let root = state_dir();
    for effort in [
        ReasoningEffort::Low,
        ReasoningEffort::Medium,
        ReasoningEffort::High,
        ReasoningEffort::Max,
    ] {
        config(Kind::OpenCodeGo, "deepseek-v4.1-flash", root.path(), effort)
            .validate()
            .unwrap_or_else(|error| panic!("{effort:?} should validate: {error}"));
    }

    let mut minimal = config(
        Kind::OpenCodeGo,
        "deepseek-v4.1-flash",
        root.path(),
        ReasoningEffort::Minimal,
    );
    minimal.resolve_reasoning();
    assert_eq!(minimal.reasoning_effort, Some(ReasoningEffort::Max));
    minimal.validate().unwrap();

    // OpenCode without a cached entry and without a fallback has no reasoning
    // support at all, so the stored preference is cleared.
    let mut unresolved = config(Kind::OpenCode, "glm-5", root.path(), ReasoningEffort::Low);
    unresolved.resolve_reasoning();
    assert_eq!(unresolved.reasoning_effort, None);
    unresolved.validate().unwrap();
}

#[test]
fn config_validate_keeps_catalog_plans_for_other_providers() {
    let root = state_dir();
    let mut non_reasoning = config(Kind::OpenAi, "gpt-4.1", root.path(), ReasoningEffort::Low);
    non_reasoning.resolve_reasoning();
    assert_eq!(non_reasoning.reasoning_effort, None);
    non_reasoning.validate().unwrap();

    config(
        Kind::Anthropic,
        "claude-opus-4-6",
        root.path(),
        ReasoningEffort::Medium,
    )
    .validate()
    .expect("claude-opus-4-6 keeps its catalog reasoning plan");
}
