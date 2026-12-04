//! Shared API proxy configuration. This type never contains credentials.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Status,
    Log,
    Enable,
    Disable,
    Set {
        changes: std::collections::BTreeMap<String, Value>,
    },
}

/// Parse slash-command arguments without accepting unrelated settings keys.
pub fn parse(words: &[&str]) -> Result<Action, &'static str> {
    match words {
        [] | ["status"] => Ok(Action::Status),
        ["log"] => Ok(Action::Log),
        ["enable"] => Ok(Action::Enable),
        ["disable"] => Ok(Action::Disable),
        ["set", rest @ ..] if !rest.is_empty() => {
            let mut changes = std::collections::BTreeMap::new();
            for word in rest {
                let (name, value) = word
                    .split_once('=')
                    .ok_or("Use name=value for each setting")?;
                let key = format!("api_proxy.{}", name.replace('-', "_"));
                if !KEYS.contains(&key.as_str()) {
                    return Err("Unknown API proxy setting");
                }
                let value = match key.as_str() {
                    "api_proxy.provider_model"
                    | "api_proxy.compatibility"
                    | "api_proxy.reasoning_level" => Value::String(value.into()),
                    "api_proxy.port" => {
                        Value::from(value.parse::<u16>().map_err(|_| "Invalid proxy port")?)
                    }
                    "api_proxy.max_body_bytes" => {
                        Value::from(value.parse::<u64>().map_err(|_| "Invalid body limit")?)
                    }
                    _ => return Err("Unknown API proxy setting"),
                };
                if !valid_value(&key, &value) {
                    return Err("Invalid API proxy setting");
                }
                if changes.insert(key, value).is_some() {
                    return Err("Duplicate API proxy setting");
                }
            }
            Ok(Action::Set { changes })
        }
        _ => Err("Usage: /api-proxy {set name=value...,status,log,enable,disable}"),
    }
}

pub const KEYS: [&str; 5] = [
    "api_proxy.port",
    "api_proxy.provider_model",
    "api_proxy.reasoning_level",
    "api_proxy.compatibility",
    "api_proxy.max_body_bytes",
];

/// Endpoint family a client speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Openai,
    Anthropic,
}

/// Which endpoint family the listener serves for the configured route.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Compatibility {
    /// Follow the route's provider: OpenAI-family providers serve the OpenAI
    /// endpoints and Anthropic-family providers serve the Messages endpoint.
    #[default]
    Auto,
    Openai,
    Anthropic,
    /// Serve both families at once.
    Both,
}
pub const REASONING_CHOICES: [&str; 8] = [
    "default", "none", "minimal", "low", "medium", "high", "xhigh", "max",
];
pub const COMPATIBILITY_CHOICES: [&str; 4] = ["auto", "openai", "anthropic", "both"];
impl Compatibility {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "openai" => Some(Self::Openai),
            "anthropic" => Some(Self::Anthropic),
            "both" => Some(Self::Both),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Openai => "openai",
            Self::Anthropic => "anthropic",
            Self::Both => "both",
        }
    }

    /// Endpoint families this setting serves for a route on `family`.
    pub fn serves(self, family: Family) -> [bool; 2] {
        match self {
            Self::Auto => [family == Family::Openai, family == Family::Anthropic],
            Self::Openai => [true, false],
            Self::Anthropic => [false, true],
            Self::Both => [true, true],
        }
    }
}

/// Family a provider speaks when the setting is `auto`.
pub fn family_of(provider: &str) -> Family {
    match provider {
        "anthropic" | "claude" => Family::Anthropic,
        _ => Family::Openai,
    }
}

/// Family of a route string. `current` cannot be known without the session, so
/// it falls back to the OpenAI family; the listener resolves it per request.
pub fn route_family(route: &str) -> Family {
    route
        .split_once('/')
        .map(|(provider, _)| family_of(provider))
        .unwrap_or(Family::Openai)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Saved", into = "Saved")]
pub struct Config {
    pub port: u16,
    pub provider_model: String,
    pub reasoning_level: String,
    pub compatibility: Compatibility,
    pub max_body_bytes: u64,
}

/// Persisted shape. The three endpoint booleans are read from older files and
/// folded into `compatibility`; they are never written again.
#[derive(Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Saved {
    port: u16,
    provider_model: String,
    reasoning_level: String,
    compatibility: Option<Compatibility>,
    max_body_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    chat_completions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    responses: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    messages: Option<bool>,
}
impl Default for Saved {
    fn default() -> Self {
        let config = Config::default();
        Self {
            port: config.port,
            provider_model: config.provider_model,
            reasoning_level: config.reasoning_level,
            // Left absent so a file holding only legacy switches still migrates.
            compatibility: None,
            max_body_bytes: config.max_body_bytes,
            chat_completions: None,
            responses: None,
            messages: None,
        }
    }
}
impl From<Config> for Saved {
    fn from(config: Config) -> Self {
        Self {
            port: config.port,
            provider_model: config.provider_model,
            reasoning_level: config.reasoning_level,
            compatibility: Some(config.compatibility),
            max_body_bytes: config.max_body_bytes,
            chat_completions: None,
            responses: None,
            messages: None,
        }
    }
}
impl TryFrom<Saved> for Config {
    type Error = String;
    fn try_from(saved: Saved) -> std::result::Result<Self, String> {
        let compatibility = match (saved.compatibility, legacy_compatibility(&saved)) {
            (Some(compatibility), _) => compatibility,
            (None, Some(compatibility)) => compatibility,
            (None, None) => Compatibility::default(),
        };
        Ok(Self {
            port: saved.port,
            provider_model: saved.provider_model,
            reasoning_level: saved.reasoning_level,
            compatibility,
            max_body_bytes: saved.max_body_bytes,
        })
    }
}

/// Compatibility an older file encoded through its endpoint booleans.
fn legacy_compatibility(saved: &Saved) -> Option<Compatibility> {
    let openai = saved.chat_completions? || saved.responses?;
    let anthropic = saved.messages?;
    Some(match (openai, anthropic) {
        (true, true) => Compatibility::Both,
        (true, false) => Compatibility::Openai,
        (false, true) => Compatibility::Anthropic,
        (false, false) => Compatibility::Auto,
    })
}
impl Default for Config {
    fn default() -> Self {
        Self {
            port: 9001,
            provider_model: "current".into(),
            reasoning_level: "default".into(),
            compatibility: Compatibility::Auto,
            max_body_bytes: 16 * 1024 * 1024,
        }
    }
}
impl Config {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !REASONING_CHOICES.contains(&self.reasoning_level.as_str()) {
            return Err("Invalid API proxy reasoning level");
        }
        if self.port == 0 {
            return Err("API proxy port must be between 1 and 65535");
        }
        if !valid_route(&self.provider_model) {
            return Err("API proxy route must be current or a known provider/model");
        }
        if !(MIN_BODY_BYTES..=MAX_BODY_BYTES).contains(&self.max_body_bytes) {
            return Err("API proxy body limit must be between 1 KiB and 64 MiB");
        }
        Ok(())
    }
}

/// Smallest accepted request body limit.
pub const MIN_BODY_BYTES: u64 = 1024;
/// Largest accepted request body limit.
pub const MAX_BODY_BYTES: u64 = 64 * 1024 * 1024;

pub fn valid_route(route: &str) -> bool {
    route == "current"
        || (route.len() <= 512
            && !route.chars().any(|c| c.is_control() || c.is_whitespace())
            && route.split_once('/').is_some_and(|(provider, model)| {
                crate::providers::is_known(provider) && !model.is_empty()
            }))
}

pub fn valid_value(key: &str, value: &Value) -> bool {
    match key {
        "api_proxy.port" => value
            .as_u64()
            .is_some_and(|port| (1..=65535).contains(&port)),
        "api_proxy.provider_model" => value.as_str().is_some_and(valid_route),
        "api_proxy.reasoning_level" => value
            .as_str()
            .is_some_and(|level| REASONING_CHOICES.contains(&level)),
        "api_proxy.compatibility" => value
            .as_str()
            .is_some_and(|value| Compatibility::parse(value).is_some()),
        "api_proxy.max_body_bytes" => value
            .as_u64()
            .is_some_and(|bytes| (MIN_BODY_BYTES..=MAX_BODY_BYTES).contains(&bytes)),
        _ => false,
    }
}

pub fn default_value(key: &str) -> Value {
    let config = serde_json::to_value(Config::default()).expect("serializable proxy defaults");
    key.strip_prefix("api_proxy.")
        .and_then(|field| config.get(field))
        .cloned()
        .unwrap_or(Value::Null)
}
