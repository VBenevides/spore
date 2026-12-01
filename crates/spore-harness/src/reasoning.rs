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

/// Keep a supported preference, otherwise use the highest advertised level.
/// A model without a reasoning plan clears the preference.
pub fn resolve_reasoning_effort(
    kind: Kind,
    state_dir: &Path,
    model: &str,
    effort: Option<ReasoningEffort>,
) -> Option<ReasoningEffort> {
    let effort = effort?;
    let levels = reasoning_levels(kind, state_dir, model);
    if levels.contains(&effort) {
        return Some(effort);
    }
    levels.into_iter().max()
}
