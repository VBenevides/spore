//! Bundled chat catalogs: the generated Pi catalogs plus the reviewed OpenCode
//! Go catalog. These records provide names, limits, and transport types, never
//! endpoints or keys. Validated runtime additions follow the bundle, and the
//! bundle always wins over them.
use crate::http::Kind;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{OnceLock, RwLock},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_format: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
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
        models.extend(parse(include_str!("../data/commandcode.json")));
        // The API and subscription routes serve the same models.
        let mut subscription = parse(include_str!("../data/commandcode.json"));
        for model in &mut subscription {
            model.provider = Kind::CommandCodeSub;
        }
        models.extend(subscription);
        models
    })
}
pub fn find(provider: Kind, id: &str) -> Option<&'static CatalogModel> {
    models()
        .iter()
        .find(|model| model.provider == provider && model.id == id)
        .or_else(|| {
            extra_store()
                .read()
                .ok()?
                .iter()
                .copied()
                .find(|model| model.provider == provider && model.id == id)
        })
}

/// Most runtime additions the process keeps. Each accepted entry lives for the
/// rest of the process, so this bounds that memory.
pub const MAX_EXTRA: usize = 1024;
const MAX_NAME_BYTES: usize = 128;
const MAX_FIELD_BYTES: usize = 64;
const MAX_LEVELS: usize = 8;
const LEVEL_NAMES: [&str; 8] = [
    "off", "none", "minimal", "low", "medium", "high", "xhigh", "max",
];

fn extra_store() -> &'static RwLock<Vec<&'static CatalogModel>> {
    static EXTRA: OnceLock<RwLock<Vec<&'static CatalogModel>>> = OnceLock::new();
    EXTRA.get_or_init(|| RwLock::new(Vec::new()))
}

/// Wire names each route can use. A runtime entry never gives a route a
/// transport that the bundle does not already support.
fn transport_allowed(provider: Kind, api: &str) -> bool {
    match provider {
        Kind::Codex => api == "openai-codex-responses",
        Kind::Claude | Kind::Anthropic => api == "anthropic-messages",
        Kind::OpenAi => matches!(api, "openai-responses" | "openai-completions"),
        Kind::OpenCodeGo => api == "openai-chat",
        Kind::CommandCode | Kind::CommandCodeSub => api == "commandcode",
        Kind::OpenAiCompatible | Kind::OpenCode => false,
    }
}

fn plain_text(value: &str, limit: usize) -> bool {
    !value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

/// Whether an entry is safe to add at runtime. This repeats the generator's
/// checks, so a stale or hand-edited cache file cannot widen a limit, change a
/// transport, or put control characters in the interface.
pub fn valid(model: &CatalogModel) -> bool {
    let levels_ok = model.thinking_level_map.len() <= MAX_LEVELS
        && model.thinking_level_map.iter().all(|(level, value)| {
            LEVEL_NAMES.contains(&level.as_str())
                && value
                    .as_deref()
                    .is_none_or(|value| plain_text(value, MAX_FIELD_BYTES))
        });
    crate::discovery::valid_id(&model.id)
        && plain_text(&model.name, MAX_NAME_BYTES)
        && transport_allowed(model.provider, &model.api)
        && (crate::discovery::MIN_LIMIT_TOKENS..=crate::discovery::MAX_LIMIT_TOKENS)
            .contains(&model.context_tokens)
        && (1..=model.context_tokens).contains(&model.output_tokens)
        && levels_ok
        && model
            .thinking_format
            .as_deref()
            .is_none_or(|format| plain_text(format, MAX_FIELD_BYTES))
}

/// Add valid entries that neither the bundle nor an earlier addition has. The
/// bundle always wins, because its limits and reasoning maps were reviewed. An
/// accepted entry stays for the life of the process. Returns how many were added.
pub fn extend(additions: impl IntoIterator<Item = CatalogModel>) -> usize {
    let Ok(mut store) = extra_store().write() else {
        return 0;
    };
    let mut added = 0;
    for model in additions {
        if store.len() >= MAX_EXTRA {
            break;
        }
        let same = |other: &CatalogModel| other.provider == model.provider && other.id == model.id;
        if !valid(&model) || models().iter().any(same) || store.iter().any(|other| same(other)) {
            continue;
        }
        store.push(Box::leak(Box::new(model)));
        added += 1;
    }
    added
}

/// Entries added at runtime, in the order they were accepted.
pub fn extra() -> Vec<&'static CatalogModel> {
    extra_store()
        .read()
        .map(|store| store.clone())
        .unwrap_or_default()
}

/// The bundle followed by the runtime additions.
pub fn all() -> Vec<&'static CatalogModel> {
    models().iter().chain(extra()).collect()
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
            Kind::CommandCode,
            Kind::CommandCodeSub,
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
        assert!(models().len() >= 242 + 116);
        let count = |kind| {
            models()
                .iter()
                .filter(|model| model.provider == kind)
                .count()
        };
        assert!(count(Kind::OpenCodeGo) >= 33);
        assert!(count(Kind::CommandCode) >= 116);
        assert!(find(Kind::Codex, "gpt-6.2-sol").is_some());
        assert!(find(Kind::Claude, "claude-opus-4-6").is_some());
        assert!(find(Kind::Claude, "claude-haiku-4-5").is_some());
        assert!(find(Kind::OpenAi, "gpt-4.1-mini").is_some());
        assert!(find(Kind::OpenCodeGo, "deepseek-v4.1-flash").is_some());
        assert!(find(Kind::CommandCode, "gpt-6-sol").is_some());
        assert!(find(Kind::CommandCode, "claude-sonnet-5").is_some());
        assert!(find(Kind::CommandCodeSub, "deepseek/deepseek-v4.1-flash").is_some());
        assert_eq!(count(Kind::CommandCodeSub), count(Kind::CommandCode));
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
    fn the_bundle_includes_go_models_that_the_public_catalog_added() {
        for id in [
            "beam-contributor",
            "glm-5.4",
            "minimax-m4",
            "muse-ember-1.1-free",
            "step-5",
            "subq-savant-1.4-free",
        ] {
            let model = find(Kind::OpenCodeGo, id).unwrap_or_else(|| panic!("{id}"));
            assert_eq!(model.api, "openai-chat", "{id}");
        }
        // The reviewed entries that Pi does not list stay in the bundle.
        assert!(find(Kind::OpenCodeGo, "kimi-k2.7-code").is_some());
        let glm = find(Kind::OpenCodeGo, "glm-5.4").unwrap();
        assert_eq!(reasoning_levels(glm), vec!["low", "high", "max"]);
        // A model without a level map keeps the default ladder.
        let minimax = find(Kind::OpenCodeGo, "minimax-m4").unwrap();
        assert_eq!(
            reasoning_levels(minimax),
            vec!["none", "minimal", "low", "medium", "high"]
        );
    }

    #[test]
    fn every_bundled_entry_passes_the_runtime_checks() {
        for model in models() {
            assert!(valid(model), "{:?} {}", model.provider, model.id);
        }
    }

    #[test]
    fn reasoning_levels_follow_the_catalog_maps() {
        let deepseek = find(Kind::OpenCodeGo, "deepseek-v4.1-flash").unwrap();
        assert_eq!(
            reasoning_levels(deepseek),
            vec!["low", "medium", "high", "max"]
        );

        for kind in [Kind::CommandCode, Kind::CommandCodeSub] {
            let commandcode = find(kind, "deepseek/deepseek-v4.1-flash").unwrap();
            assert_eq!(
                reasoning_levels(commandcode),
                vec!["none", "low", "medium", "high", "max"]
            );
        }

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
