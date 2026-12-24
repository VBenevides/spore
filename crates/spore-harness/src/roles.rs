//! Named model roles. A role is an explicit provider/model route; it is never
//! inferred from another role unless that fallback is documented below.
use crate::config::Config;
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{self, MapAccess, Visitor},
};
use spore_models::http::Kind;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

/// At most one route for each supported role.
pub const MAX_ROLES: usize = 8;
/// Bound for a model identity. Providers may still reject a well-formed id.
pub const MAX_MODEL_CHARS: usize = 256;

pub const INVALID_ROLE: &str =
    "model role must be default, smol, slow, plan, commit, vision, task, or advisor";
pub const INVALID_ROLE_ASSIGNMENT: &str = "model role assignment must be ROLE=provider/model";
pub const INVALID_ROLE_ROUTE: &str =
    "model role route must be provider/model or an object with provider and model";
pub const INVALID_ROLE_MODEL: &str = "model role model must be 1 to 256 non-control characters";
pub const INVALID_ROLE_COUNT: &str = "at most 8 model roles may be configured";
pub const INVALID_PREWALK: &str = "prewalk must be off, auto, or on";
pub const INVALID_PREWALK_ROLE: &str = "prewalk_into requires a configured model role";
pub const INVALID_ADVISOR_ROLE: &str = "advisor role requires a configured model role";

/// Role identities. The variants are also the accepted configuration keys.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    #[default]
    Default,
    Smol,
    Slow,
    Plan,
    Commit,
    Vision,
    Task,
    Advisor,
}

impl Role {
    pub const ALL: [Self; 8] = [
        Self::Default,
        Self::Smol,
        Self::Slow,
        Self::Plan,
        Self::Commit,
        Self::Vision,
        Self::Task,
        Self::Advisor,
    ];

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "default" => Ok(Self::Default),
            "smol" => Ok(Self::Smol),
            "slow" => Ok(Self::Slow),
            "plan" => Ok(Self::Plan),
            "commit" => Ok(Self::Commit),
            "vision" => Ok(Self::Vision),
            "task" => Ok(Self::Task),
            "advisor" => Ok(Self::Advisor),
            _ => Err(INVALID_ROLE.into()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Smol => "smol",
            Self::Slow => "slow",
            Self::Plan => "plan",
            Self::Commit => "commit",
            Self::Vision => "vision",
            Self::Task => "task",
            Self::Advisor => "advisor",
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A provider/model pair for one role.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoleRoute {
    pub provider: Kind,
    pub model: String,
}

impl RoleRoute {
    /// Parse the compact `provider/model` form and validate the model identity.
    pub fn parse(value: &str) -> Result<Self, String> {
        let route = Self::parse_shape(value)?;
        route.validate()?;
        Ok(route)
    }

    fn parse_shape(value: &str) -> Result<Self, String> {
        let (provider, model) = value
            .split_once('/')
            .ok_or_else(|| INVALID_ROLE_ROUTE.to_string())?;
        let provider = parse_provider(provider).ok_or_else(|| INVALID_ROLE_ROUTE.to_string())?;
        Ok(Self {
            provider,
            model: model.to_owned(),
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.model.is_empty()
            || self.model.chars().count() > MAX_MODEL_CHARS
            || self
                .model
                .chars()
                .any(|character| character.is_control() || character.is_whitespace())
        {
            return Err(INVALID_ROLE_MODEL.into());
        }
        Ok(())
    }

    pub fn label(&self) -> String {
        format!("{}/{}", provider_name(self.provider), self.model)
    }
}

fn parse_provider(value: &str) -> Option<Kind> {
    match value {
        "openai" | "open_ai" | "open-ai" => Some(Kind::OpenAi),
        "openai-compatible" => Some(Kind::OpenAiCompatible),
        "anthropic" => Some(Kind::Anthropic),
        "codex" => Some(Kind::Codex),
        "claude" => Some(Kind::Claude),
        "opencode" => Some(Kind::OpenCode),
        "opencode-go" | "opencode_go" => Some(Kind::OpenCodeGo),
        "commandcode" => Some(Kind::CommandCode),
        "commandcode-sub" | "commandcode_sub" => Some(Kind::CommandCodeSub),
        _ => None,
    }
}

pub fn provider_name(provider: Kind) -> &'static str {
    match provider {
        Kind::OpenAi => "openai",
        Kind::OpenAiCompatible => "openai-compatible",
        Kind::Anthropic => "anthropic",
        Kind::Codex => "codex",
        Kind::Claude => "claude",
        Kind::OpenCode => "opencode",
        Kind::OpenCodeGo => "opencode-go",
        Kind::CommandCode => "commandcode",
        Kind::CommandCodeSub => "commandcode-sub",
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRoute {
    provider: String,
    model: String,
}

impl<'de> Deserialize<'de> for RoleRoute {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct RouteVisitor;

        impl<'de> Visitor<'de> for RouteVisitor {
            type Value = RoleRoute;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("provider/model or an object with provider and model")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                RoleRoute::parse_shape(value).map_err(E::custom)
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let raw = RawRoute::deserialize(de::value::MapAccessDeserializer::new(map))?;
                let provider = parse_provider(&raw.provider)
                    .ok_or_else(|| de::Error::custom(INVALID_ROLE_ROUTE))?;
                Ok(RoleRoute {
                    provider,
                    model: raw.model,
                })
            }
        }

        deserializer.deserialize_any(RouteVisitor)
    }
}

impl Serialize for RoleRoute {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("RoleRoute", 2)?;
        state.serialize_field("provider", &self.provider)?;
        state.serialize_field("model", &self.model)?;
        state.end()
    }
}

/// Prewalk mode. `off` is the default; the runtime behavior is applied by a
/// later turn-routing layer.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Prewalk {
    #[default]
    Off,
    Auto,
    On,
}

impl Prewalk {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "off" => Ok(Self::Off),
            "auto" => Ok(Self::Auto),
            "on" => Ok(Self::On),
            _ => Err(INVALID_PREWALK.into()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::On => "on",
        }
    }
}

/// Passive advisor configuration. Execution is intentionally absent here.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Advisor {
    pub enabled: bool,
    pub role: Role,
}

impl Default for Advisor {
    fn default() -> Self {
        Self {
            enabled: false,
            role: Role::Default,
        }
    }
}

/// Validated role configuration resolved into effective routes.
#[derive(Clone, Debug)]
pub struct RoleTable {
    routes: BTreeMap<Role, RoleRoute>,
    default: RoleRoute,
}

impl RoleTable {
    /// Resolve the configured roles. Invalid keys are left to validation.
    pub fn from_config(config: &Config) -> Self {
        if let Some(pinned) = &config.pinned_model {
            return Self {
                routes: BTreeMap::new(),
                default: pinned.clone(),
            };
        }
        let routes = config
            .roles
            .iter()
            .filter_map(|(name, route)| Role::parse(name).ok().map(|role| (role, route.clone())))
            .collect::<BTreeMap<_, _>>();
        let default = match (&config.model, routes.get(&Role::Default)) {
            (Some(model), _) => RoleRoute {
                provider: config.provider.unwrap_or(Kind::Codex),
                model: model.clone(),
            },
            (None, Some(route)) => route.clone(),
            (None, None) => RoleRoute {
                provider: config.provider.unwrap_or(Kind::Codex),
                model: config.model_id().to_owned(),
            },
        };
        Self { routes, default }
    }

    /// Effective route for a role.
    ///
    /// `smol`, `slow`, `plan`, and `vision` fall back to the default route.
    /// `task` and `commit` prefer their own route, then `smol`, then default.
    pub fn resolve(&self, role: Role) -> RoleRoute {
        match role {
            Role::Default => self.default.clone(),
            Role::Smol | Role::Slow | Role::Plan | Role::Vision | Role::Advisor => self
                .routes
                .get(&role)
                .cloned()
                .unwrap_or_else(|| self.default.clone()),
            Role::Task | Role::Commit => self
                .routes
                .get(&role)
                .cloned()
                .or_else(|| self.routes.get(&Role::Smol).cloned())
                .unwrap_or_else(|| self.default.clone()),
        }
    }

    pub fn explicit(&self, role: Role) -> bool {
        self.routes.contains_key(&role)
    }

    pub fn default_route(&self) -> &RoleRoute {
        &self.default
    }
}

/// Exact role keys are required for opt-in features. The default role is always
/// available; other roles must be explicitly configured before use.
pub fn role_configured(config: &Config, role: Role) -> bool {
    role == Role::Default
        || config
            .roles
            .keys()
            .any(|name| Role::parse(name).is_ok_and(|configured| configured == role))
}

/// Validate role names, routes, and opt-in role references.
pub fn validate_config(config: &Config) -> Result<(), String> {
    if config.roles.len() > MAX_ROLES {
        return Err(INVALID_ROLE_COUNT.into());
    }
    let mut seen = BTreeSet::new();
    for (name, route) in &config.roles {
        let role = Role::parse(name).map_err(|_| INVALID_ROLE.to_string())?;
        if !seen.insert(role) {
            return Err(INVALID_ROLE.into());
        }
        route.validate()?;
    }
    if config.prewalk != Prewalk::Off && !role_configured(config, config.prewalk_into) {
        return Err(INVALID_PREWALK_ROLE.into());
    }
    if config.advisor.enabled && !role_configured(config, config.advisor.role) {
        return Err(INVALID_ADVISOR_ROLE.into());
    }
    Ok(())
}
