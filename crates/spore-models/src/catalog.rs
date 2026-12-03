//! Bundled chat catalogs: the generated Pi catalogs plus the reviewed OpenCode
//! Go catalog. These records provide names, limits, and transport types, never
//! endpoints or keys.
use crate::http::Kind;
use serde::Deserialize;
use std::{collections::BTreeMap, sync::OnceLock};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogModel {
    pub provider: Kind,
    pub id: String,
    pub name: String,
    pub api: String,
    pub context_tokens: usize,
    pub output_tokens: usize,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub thinking_level_map: BTreeMap<String, Option<String>>,
    #[serde(default)]
    pub thinking_format: Option<String>,
    #[serde(default)]
    pub force_adaptive_thinking: bool,
    #[serde(default = "supports_reasoning_effort_default")]
    pub supports_reasoning_effort: bool,
}
fn supports_reasoning_effort_default() -> bool {
    true
}
#[derive(Deserialize)]
struct Catalog {
    version: u8,
    models: Vec<CatalogModel>,
}
fn parse(raw: &str) -> Vec<CatalogModel> {
    let catalog: Catalog = serde_json::from_str(raw).expect("bundled catalog must be valid");
    assert_eq!(catalog.version, 1, "unsupported bundled catalog version");
    catalog.models
}
pub fn models() -> &'static [CatalogModel] {
    static CATALOG: OnceLock<Vec<CatalogModel>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut models = parse(include_str!("../data/catalog.json"));
        models.extend(parse(include_str!("../data/opencode-go.json")));
        models
    })
}
pub fn find(provider: Kind, id: &str) -> Option<&'static CatalogModel> {
    models()
        .iter()
        .find(|model| model.provider == provider && model.id == id)
}

/// Reasoning levels advertised by a catalog entry, in standard order. This
/// mirrors [`crate::ReasoningPlan::from_catalog`]: explicit nulls are
/// unsupported, and unlisted `xhigh`/`max` are unsupported while the lower
/// unlisted levels fall back to their own names. The generated catalog spells
/// off as `off`, which is the same level as `none`.
pub fn reasoning_levels(model: &CatalogModel) -> Vec<&'static str> {
    if !model.reasoning {
        return Vec::new();
    }
    const LEVELS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
    LEVELS
        .into_iter()
        .filter(|level| {
            let mapped = if *level == "none" {
                model
                    .thinking_level_map
                    .get(*level)
                    .or_else(|| model.thinking_level_map.get("off"))
            } else {
                model.thinking_level_map.get(*level)
            };
            match mapped {
                Some(None) => false,
                Some(Some(_)) => true,
                None if matches!(*level, "xhigh" | "max") => false,
                None => true,
            }
        })
        .collect()
}

/// Limits from the bundled catalogs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub context_tokens: usize,
    pub output_tokens: usize,
    pub api: &'static str,
}

pub fn limits(provider: Kind, id: &str) -> Option<Limits> {
    find(provider, id).map(|model| Limits {
        context_tokens: model.context_tokens,
        output_tokens: model.output_tokens,
        api: model.api.as_str(),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bundle_has_complete_distinct_provider_catalogs_and_valid_limits() {
        for provider in [
            Kind::Codex,
            Kind::Claude,
            Kind::Anthropic,
            Kind::OpenAi,
            Kind::OpenCodeGo,
        ] {
            let entries: Vec<_> = models()
                .iter()
                .filter(|model| model.provider == provider)
                .collect();
            assert!(
                entries.len() > 4,
                "provider catalog cannot be a single default"
            );
            let mut seen = std::collections::BTreeSet::new();
            for entry in entries {
                assert!(seen.insert(&entry.id));
                assert!(entry.context_tokens >= 1024);
                assert!(entry.output_tokens > 0);
            }
        }
        assert_eq!(models().len(), 126);
        assert_eq!(
            models()
                .iter()
                .filter(|model| model.provider == Kind::OpenCodeGo)
                .count(),
            33
        );
        assert!(find(Kind::Codex, "gpt-6.2-sol").is_some());
        assert!(find(Kind::Claude, "claude-opus-4-6").is_some());
        assert!(find(Kind::Claude, "claude-haiku-4-5").is_some());
        assert!(find(Kind::OpenAi, "gpt-4.1-mini").is_some());
        assert!(find(Kind::OpenCodeGo, "deepseek-v4.1-flash").is_some());
        assert!(
            find(Kind::Codex, "gpt-4.1-mini").is_none(),
            "API models must not leak into the subscription route"
        );
        assert_eq!(
            limits(Kind::OpenCodeGo, "deepseek-v4.1-flash"),
            Some(Limits {
                context_tokens: 1_000_000,
                output_tokens: 384_000,
                api: "openai-chat"
            })
        );
        assert_eq!(
            limits(Kind::OpenCodeGo, "hy4-flash"),
            Some(Limits {
                context_tokens: 1_048_576,
                output_tokens: 65_536,
                api: "openai-chat"
            })
        );
        assert!(limits(Kind::OpenCodeGo, "unknown-model").is_none());
    }

    #[test]
    fn reasoning_levels_follow_the_catalog_maps() {
        let deepseek = find(Kind::OpenCodeGo, "deepseek-v4.1-flash").unwrap();
        assert_eq!(
            reasoning_levels(deepseek),
            vec!["low", "medium", "high", "max"]
        );

        let kimi = find(Kind::OpenCodeGo, "kimi-k2.7-code").unwrap();
        assert_eq!(
            reasoning_levels(kimi),
            vec!["none", "minimal", "low", "medium", "high"]
        );

        let decision = find(Kind::OpenCodeGo, "gpt-6-luna-decision").unwrap();
        assert!(!decision.reasoning);
        assert!(reasoning_levels(decision).is_empty());
    }

    #[test]
    fn reasoning_levels_match_catalog_plans_for_every_entry() {
        for model in models() {
            let expected = crate::ReasoningPlan::from_catalog(model.provider, model, false)
                .map(|plan| {
                    plan.supported
                        .iter()
                        .map(|effort| crate::reasoning::name(*effort))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            assert_eq!(reasoning_levels(model), expected, "{}", model.id);
        }
    }
}
