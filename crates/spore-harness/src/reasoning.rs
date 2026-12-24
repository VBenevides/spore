//! Resolve stored reasoning preferences against the selected model's plan.
use crate::model_discovery;
use spore_models::{
    ReasoningEffort,
    auth::Secret,
    http::{HttpProvider, Kind},
};
use std::path::Path;

/// Levels advertised by the bundled catalog plus cached discovery overrides.
pub fn reasoning_levels(kind: Kind, state_dir: &Path, model: &str) -> Vec<ReasoningEffort> {
    reasoning_levels_for_endpoint(kind, state_dir, model, None)
}

pub fn reasoning_levels_for_endpoint(
    kind: Kind,
    state_dir: &Path,
    model: &str,
    endpoint: Option<&str>,
) -> Vec<ReasoningEffort> {
    if kind == Kind::OpenAiCompatible {
        return model_discovery::compatible_reasoning_plan(state_dir, endpoint, model)
            .map_or_else(Vec::new, |plan| plan.supported);
    }
    let Ok(mut provider) = HttpProvider::new(
        kind,
        model,
        Secret::new(String::new()),
        None,
        Some("capability-check".into()),
    ) else {
        return Vec::new();
    };
    if matches!(kind, Kind::OpenCode | Kind::OpenCodeGo)
        && let Some(plan) = model_discovery::reasoning_plan(&kind, state_dir, model)
    {
        provider = provider.with_reasoning_plan(Some(plan));
    }
    provider.reasoning_levels().to_vec()
}

/// Levels for display. Never waits for the network.
pub fn cached_reasoning_levels_for_endpoint(
    kind: Kind,
    state_dir: &Path,
    model: &str,
    endpoint: Option<&str>,
) -> Vec<ReasoningEffort> {
    if kind == Kind::OpenAiCompatible {
        return model_discovery::cached_compatible_reasoning_plan(state_dir, endpoint, model)
            .map_or_else(Vec::new, |plan| plan.supported);
    }
    reasoning_levels_for_endpoint(kind, state_dir, model, endpoint)
}

/// Keep a supported preference, otherwise use the highest advertised level.
/// A model without a reasoning plan clears the preference.
pub fn resolve_reasoning_effort(
    kind: Kind,
    state_dir: &Path,
    model: &str,
    effort: Option<ReasoningEffort>,
) -> Option<ReasoningEffort> {
    resolve_reasoning_effort_for_endpoint(kind, state_dir, model, effort, None)
}

pub fn resolve_reasoning_effort_for_endpoint(
    kind: Kind,
    state_dir: &Path,
    model: &str,
    effort: Option<ReasoningEffort>,
    endpoint: Option<&str>,
) -> Option<ReasoningEffort> {
    let effort = effort?;
    let levels = reasoning_levels_for_endpoint(kind, state_dir, model, endpoint);
    if levels.contains(&effort) {
        return Some(effort);
    }
    levels.into_iter().max()
}
