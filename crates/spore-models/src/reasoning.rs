//! Capability-aware reasoning levels derived from Pi catalog metadata.
use crate::{ReasoningEffort, catalog::CatalogModel, http::Kind};
use std::collections::BTreeMap;

/// The provider wire shape used for one reasoning-capable model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasoningStyle {
    Responses,
    Chat,
    DeepSeek,
    AnthropicAdaptive,
    AnthropicBudget,
}

/// Supported levels plus the exact provider values they serialize to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReasoningPlan {
    pub supported: Vec<ReasoningEffort>,
    pub map: BTreeMap<ReasoningEffort, Option<String>>,
    pub style: ReasoningStyle,
    pub supports_reasoning_effort: bool,
}

const LEVELS: [ReasoningEffort; 7] = [
    ReasoningEffort::None,
    ReasoningEffort::Minimal,
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::XHigh,
    ReasoningEffort::Max,
];

fn level(name: &str) -> Option<ReasoningEffort> {
    match name {
        "off" | "none" => Some(ReasoningEffort::None),
        "minimal" => Some(ReasoningEffort::Minimal),
        "low" => Some(ReasoningEffort::Low),
        "medium" => Some(ReasoningEffort::Medium),
        "high" => Some(ReasoningEffort::High),
        "xhigh" => Some(ReasoningEffort::XHigh),
        "max" => Some(ReasoningEffort::Max),
        _ => None,
    }
}

pub(crate) fn name(effort: ReasoningEffort) -> &'static str {
    match effort {
        ReasoningEffort::None => "none",
        ReasoningEffort::Minimal => "minimal",
        ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High => "high",
        ReasoningEffort::XHigh => "xhigh",
        ReasoningEffort::Max => "max",
    }
}

impl ReasoningPlan {
    /// Catalog plans exist only when Pi marks the model as reasoning-capable.
    pub fn from_catalog(kind: Kind, model: &CatalogModel, responses: bool) -> Option<Self> {
        if !model.reasoning {
            return None;
        }
        let style = if model.thinking_format.as_deref() == Some("deepseek") {
            ReasoningStyle::DeepSeek
        } else if responses {
            ReasoningStyle::Responses
        } else if matches!(kind, Kind::Anthropic | Kind::Claude) {
            if model.force_adaptive_thinking {
                ReasoningStyle::AnthropicAdaptive
            } else {
                ReasoningStyle::AnthropicBudget
            }
        } else {
            ReasoningStyle::Chat
        };
        let mut map = BTreeMap::new();
        for (key, value) in &model.thinking_level_map {
            if let Some(effort) = level(key) {
                map.insert(effort, value.clone());
            }
        }
        let supported = LEVELS
            .into_iter()
            .filter(|effort| match map.get(effort) {
                Some(None) => false,
                Some(Some(_)) => true,
                None if matches!(effort, ReasoningEffort::XHigh | ReasoningEffort::Max) => false,
                None => true,
            })
            .collect();
        Some(Self {
            supported,
            map,
            style,
            supports_reasoning_effort: model.supports_reasoning_effort,
        })
    }

    /// Live discovery has no catalog map, so its effort list is authoritative.
    /// An advertised list that omits off does not gain an unadvertised off
    /// level; a model with no effort ladder keeps the default off ladder.
    pub fn from_discovery(model_id: &str, efforts: &[String]) -> Option<Self> {
        let mut supported = Vec::new();
        if efforts.is_empty() {
            supported.extend([
                ReasoningEffort::None,
                ReasoningEffort::Minimal,
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
            ]);
        } else {
            for effort in efforts.iter().filter_map(|effort| level(effort)) {
                if !supported.contains(&effort) {
                    supported.push(effort);
                }
            }
            supported.sort();
        }
        Some(Self {
            supported,
            map: BTreeMap::new(),
            style: if model_id.to_ascii_lowercase().contains("deepseek") {
                ReasoningStyle::DeepSeek
            } else {
                ReasoningStyle::Chat
            },
            supports_reasoning_effort: true,
        })
    }

    /// Human-readable level list used by unsupported-effort errors.
    pub fn supported_text(&self) -> String {
        self.supported
            .iter()
            .map(|effort| name(*effort))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Exact provider value for one level. Off uses the mapped value, or the
    /// explicit OpenAI-compatible default `none`, unless metadata marks off as
    /// omitted.
    pub fn wire(&self, effort: ReasoningEffort) -> Option<String> {
        if effort == ReasoningEffort::None {
            if let Some(value) = self.off_wire() {
                return Some(value);
            }
            return (!self.off_omitted()).then(|| "none".into());
        }
        match self.map.get(&effort) {
            Some(Some(value)) => Some(value.clone()),
            Some(None) => None,
            None => Some(name(effort).into()),
        }
    }

    /// The explicit off mapping, if the catalog provides one.
    pub fn off_wire(&self) -> Option<String> {
        self.map.get(&ReasoningEffort::None).cloned().flatten()
    }

    /// An explicit `off: null` means the provider should receive no thinking field.
    pub fn off_omitted(&self) -> bool {
        matches!(self.map.get(&ReasoningEffort::None), Some(None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_and_unmapped_levels_are_never_clamped() {
        let plan = ReasoningPlan {
            supported: vec![
                ReasoningEffort::None,
                ReasoningEffort::Low,
                ReasoningEffort::High,
                ReasoningEffort::Max,
            ],
            map: BTreeMap::new(),
            style: ReasoningStyle::Chat,
            supports_reasoning_effort: true,
        };
        assert!(!plan.supported.contains(&ReasoningEffort::Medium));
        assert_eq!(plan.supported_text(), "none, low, high, max");
        assert_eq!(plan.wire(ReasoningEffort::Low), Some("low".into()));
    }

    #[test]
    fn discovery_empty_efforts_get_the_default_ladder() {
        let plan = ReasoningPlan::from_discovery("fixture-model", &[]).unwrap();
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
    }

    #[test]
    fn discovery_lists_are_authoritative_and_detect_deepseek() {
        let efforts = ["low".to_string(), "high".to_string(), "max".to_string()];
        let plan = ReasoningPlan::from_discovery("vendor/deepseek-v4", &efforts).unwrap();
        assert_eq!(
            plan.supported,
            vec![
                ReasoningEffort::Low,
                ReasoningEffort::High,
                ReasoningEffort::Max,
            ]
        );
        assert_eq!(plan.style, ReasoningStyle::DeepSeek);
    }
}
