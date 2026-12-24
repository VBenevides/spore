//! Picker types and model display metadata.
//!
//! The rail and model metadata carry display rows only. Endpoints, keys, and
//! token material are rejected rather than rendered.

use crate::sanitize;
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PickerKind {
    Sessions,
    Profiling,
    ProfilingDetails,
    Models,
    DefaultThinking,
    LoginCategory,
    LoginProviders,
    Providers,
    AddModel,
    Accounts,
    Usage,
    Tree,
    Rewind,
    Goals,
    Permissions,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RailFocus {
    Providers,
    #[default]
    Models,
}

/// One provider row in the model picker rail. `provider` is `None` for `All`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderRow {
    pub provider: Option<String>,
    pub label: String,
    pub count: usize,
    pub current: bool,
    /// Menu section heading shown above the first row of each group.
    pub section: Option<&'static str>,
    /// True when the provider has at least one account or API key configured.
    pub active: bool,
}

/// Rail selection state. Rows are derived from the current model list so a
/// refresh cannot leave stale providers behind.
#[derive(Clone, Debug, Default)]
pub struct Rail {
    pub selected: usize,
}

/// Non-secret display metadata parsed from model-discovery items. Every field
/// except the identities is optional and omitted when the server did not send it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelMeta {
    pub provider: String,
    pub model_id: String,
    pub context_window: Option<u64>,
    pub cost: Option<String>,
    pub auth: Option<String>,
    pub current: bool,
    /// The provider has at least one stored account or API key.
    pub configured: bool,
    /// The pair is in the workspace catalog, so it can be removed.
    pub catalog: bool,
    pub reasoning_efforts: Vec<String>,
}

impl ModelMeta {
    pub(super) fn parse(item: &Value, provider: &str, model_id: &str) -> Self {
        Self {
            provider: provider.into(),
            model_id: model_id.into(),
            context_window: item["context_window"]
                .as_u64()
                .or_else(|| item["context"].as_u64())
                .filter(|value| *value > 0),
            cost: model_cost(&item["cost"]),
            auth: safe_metadata(&item["auth"]).or_else(|| safe_metadata(&item["billing"])),
            current: item["current"] == true,
            configured: item["configured"] == true,
            catalog: item["catalog"] == true,
            reasoning_efforts: item["reasoning_efforts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|level| {
                    ["none", "minimal", "low", "medium", "high", "xhigh", "max"].contains(level)
                })
                .map(str::to_owned)
                .collect(),
        }
    }

    /// Compact display suffix. Absent values stay absent; nothing is invented.
    pub fn detail(&self) -> String {
        let mut parts = Vec::new();
        if let Some(context) = self.context_window {
            parts.push(format_context(context));
        }
        if let Some(cost) = &self.cost {
            parts.push(cost.clone());
        }
        if let Some(auth) = &self.auth {
            parts.push(auth.clone());
        }
        parts.join(" · ")
    }
}

fn format_context(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        let millions = tokens as f64 / 1_000_000.0;
        if (millions - millions.round()).abs() < 0.05 {
            format!("{}M", millions.round() as u64)
        } else {
            format!("{millions:.1}M")
        }
    } else if tokens >= 1_000 {
        format!("{}k", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}

fn trimmed_number(value: f64) -> String {
    if (value - value.round()).abs() < f64::EPSILON {
        format!("{}", value.round() as u64)
    } else {
        format!("{value:.2}")
    }
}

/// Cost values may be a plain string or explicit input/output numbers. Only
/// present values are shown; no default price is assumed.
fn model_cost(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => safe_text(text, 32),
        Value::Number(number) => Some(format!("${}", trimmed_number(number.as_f64()?))),
        Value::Object(fields) => {
            let input = fields.get("input").and_then(Value::as_f64);
            let output = fields.get("output").and_then(Value::as_f64);
            match (input, output) {
                (Some(input), Some(output)) => Some(format!(
                    "${}/{}",
                    trimmed_number(input),
                    trimmed_number(output)
                )),
                (Some(input), None) => Some(format!("${}", trimmed_number(input))),
                (None, Some(output)) => Some(format!("$0/{}", trimmed_number(output))),
                (None, None) => None,
            }
        }
        _ => None,
    }?;
    (!text.is_empty()).then_some(text)
}

/// Metadata is display text only. Endpoints, URLs, keys, and token material
/// are rejected rather than rendered.
fn safe_metadata(value: &Value) -> Option<String> {
    let text = safe_text(value.as_str()?, 32)?;
    let lower = text.to_lowercase();
    let forbidden = [
        "://",
        "endpoint",
        "api_key",
        "apikey",
        "key=",
        "token",
        "secret",
        "bearer",
        "authorization",
    ];
    (!forbidden.iter().any(|word| lower.contains(word))).then_some(text)
}

pub(super) fn safe_text(text: &str, limit: usize) -> Option<String> {
    let text: String = sanitize(text)
        .chars()
        .filter(|character| !character.is_control())
        .take(limit)
        .collect();
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}
