//! Public model catalog refresh. The data is the same Pi catalog that
//! `scripts/update_model_catalog.py` bundles. No credential is sent, and an
//! entry can name neither an endpoint nor a route that the bundle lacks.
use crate::{
    ModelError,
    catalog::{self, CatalogModel},
    http::Kind,
};
use serde_json::{Map, Value};
use std::{collections::BTreeSet, time::Duration};
use tokio_util::sync::CancellationToken;

pub const BASE_URL: &str = "https://pi.dev/api/models/providers";
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 512;
const MAX_ETAG_BYTES: usize = 256;
const MAX_REDIRECTS: usize = 3;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const LEVEL_NAMES: [&str; 8] = [
    "off", "none", "minimal", "low", "medium", "high", "xhigh", "max",
];

/// One public catalog and the routes that it feeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub id: &'static str,
    pub routes: &'static [Kind],
}

/// Command Code has no public catalog, so its bundle is the only source.
pub const SOURCES: [Source; 4] = [
    Source {
        id: "openai-codex",
        routes: &[Kind::Codex],
    },
    Source {
        id: "anthropic",
        routes: &[Kind::Claude, Kind::Anthropic],
    },
    Source {
        id: "openai",
        routes: &[Kind::OpenAi],
    },
    Source {
        id: "opencode-go",
        routes: &[Kind::OpenCodeGo],
    },
];

#[derive(Debug)]
pub enum Fetched {
    /// The server confirmed that the stored copy is current.
    NotModified,
    Updated {
        etag: Option<String>,
        models: Vec<CatalogModel>,
    },
}

/// The wire name that spore stores for a source's transport. Go models all use
/// Chat Completions in spore, whatever transport Pi records for them.
fn transport(source: &Source, api: &str) -> Option<&'static str> {
    match (source.id, api) {
        ("openai-codex", "openai-codex-responses") => Some("openai-codex-responses"),
        ("anthropic", "anthropic-messages") => Some("anthropic-messages"),
        ("openai", "openai-responses") => Some("openai-responses"),
        ("openai", "openai-completions") => Some("openai-completions"),
        (
            "opencode-go",
            "anthropic-messages"
            | "google-generative-ai"
            | "openai-completions"
            | "openai-responses",
        ) => Some("openai-chat"),
        _ => None,
    }
}

fn text(value: &Value, limit: usize) -> Option<&str> {
    let value = value.as_str()?;
    (!value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control))
        .then_some(value)
}

fn tokens(value: Option<&Value>) -> Option<usize> {
    let value = usize::try_from(value?.as_u64()?).ok()?;
    (crate::discovery::MIN_LIMIT_TOKENS..=crate::discovery::MAX_LIMIT_TOKENS)
        .contains(&value)
        .then_some(value)
}

/// Level names that spore knows. An unknown name is ignored because plans
/// already ignore it. Any other malformed value rejects the entry.
fn level_map(
    entry: &Map<String, Value>,
) -> Option<std::collections::BTreeMap<String, Option<String>>> {
    let mut map = std::collections::BTreeMap::new();
    let Some(raw) = entry.get("thinkingLevelMap").filter(|raw| !raw.is_null()) else {
        return Some(map);
    };
    for (level, value) in raw.as_object()? {
        if !LEVEL_NAMES.contains(&level.as_str()) {
            continue;
        }
        let value = match value {
            Value::Null => None,
            other => Some(text(other, 64)?.to_owned()),
        };
        map.insert(level.clone(), value);
    }
    Some(map)
}

fn chat_model(source: &Source, key: Option<&str>, entry: &Value) -> Option<CatalogModel> {
    let entry = entry.as_object()?;
    if entry.get("type")?.as_str()? != "chat" {
        return None;
    }
    let id = entry.get("id")?.as_str()?;
    if let Some(key) = key
        && key != id
        && key.strip_prefix("chat:") != Some(id)
    {
        return None;
    }
    if entry.get("provider")?.as_str()? != source.id {
        return None;
    }
    let reasoning = match entry.get("reasoning") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return None,
    };
    let compat = match entry.get("compat") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_object()?),
    };
    let flag = |name: &str| match compat.and_then(|compat| compat.get(name)) {
        None | Some(Value::Null) => Some(None),
        Some(Value::Bool(value)) => Some(Some(*value)),
        Some(_) => None,
    };
    let thinking_format = match compat.and_then(|compat| compat.get("thinkingFormat")) {
        None | Some(Value::Null) => None,
        Some(value) => Some(text(value, 64)?.to_owned()),
    };
    let model = CatalogModel {
        provider: *source.routes.first()?,
        id: id.to_owned(),
        name: text(entry.get("name")?, 128)?.to_owned(),
        api: transport(source, entry.get("api")?.as_str()?)?.to_owned(),
        context_tokens: tokens(entry.get("contextWindow"))?,
        output_tokens: tokens(entry.get("maxTokens"))?,
        reasoning,
        thinking_level_map: level_map(entry)?,
        thinking_format,
        force_adaptive_thinking: flag("forceAdaptiveThinking")? == Some(true),
        supports_reasoning_effort: flag("supportsReasoningEffort")? != Some(false),
    };
    catalog::valid(&model).then_some(model)
}

/// A bare array, `{"models": [...]}`, or an object of entries keyed by id.
fn entries(value: &Value) -> Vec<(Option<&str>, &Value)> {
    match value {
        Value::Array(items) => items.iter().map(|item| (None, item)).collect(),
        Value::Object(map) => match map.get("models") {
            Some(Value::Array(items)) => items.iter().map(|item| (None, item)).collect(),
            _ => map
                .iter()
                .map(|(key, item)| (Some(key.as_str()), item))
                .collect(),
        },
        _ => Vec::new(),
    }
}

/// Convert one public catalog into entries for each route that it feeds.
/// Entries that fail a check are dropped. A list with no usable chat model is an
/// error, so an empty or hostile answer never replaces a stored list.
pub fn parse(source: &Source, body: &[u8]) -> Result<Vec<CatalogModel>, ModelError> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|_| ModelError::Provider("model catalog is not valid JSON".into()))?;
    let entries = entries(&value);
    if entries.len() > MAX_ENTRIES {
        return Err(ModelError::Provider("model catalog is too large".into()));
    }
    let mut seen = BTreeSet::new();
    let mut models = Vec::new();
    for (key, entry) in entries {
        let Some(model) = chat_model(source, key, entry) else {
            continue;
        };
        if !seen.insert(model.id.clone()) {
            continue;
        }
        for route in source.routes {
            models.push(CatalogModel {
                provider: *route,
                ..model.clone()
            });
        }
    }
    if models.is_empty() {
        return Err(ModelError::Provider(
            "model catalog contains no usable chat model".into(),
        ));
    }
    Ok(models)
}

fn valid_etag(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ETAG_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() || byte == b' ')
}

fn client() -> Result<reqwest::Client, ModelError> {
    // Only HTTPS redirects are followed, so the catalog cannot be downgraded.
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS || attempt.url().scheme() != "https" {
            attempt.stop()
        } else {
            attempt.follow()
        }
    });
    reqwest::Client::builder()
        .user_agent(concat!("spore/", env!("CARGO_PKG_VERSION")))
        .redirect(policy)
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .map_err(|_| ModelError::Provider("HTTP client initialization failed".into()))
}

/// Fetch one public catalog. A matching `etag` can answer with `NotModified`.
pub async fn fetch(
    base: &str,
    source: &Source,
    etag: Option<&str>,
    cancel: CancellationToken,
) -> Result<Fetched, ModelError> {
    let url = reqwest::Url::parse(&format!("{}/{}", base.trim_end_matches('/'), source.id))
        .map_err(|_| ModelError::Invalid("invalid model catalog endpoint".into()))?;
    crate::http::check_endpoint(&url)?;
    let mut request = client()?.get(url).header("accept", "application/json");
    let etag = etag.filter(|etag| valid_etag(etag));
    if let Some(etag) = etag {
        request = request.header("if-none-match", etag);
    }
    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(ModelError::Cancelled),
        response = request.send() => response.map_err(|error| ModelError::Transport {
            message: if error.is_timeout() { "deadline exceeded" } else { "connection failed" },
            source: error,
        })?,
    };
    if response.status() == reqwest::StatusCode::NOT_MODIFIED && etag.is_some() {
        return Ok(Fetched::NotModified);
    }
    if !response.status().is_success() {
        return Err(ModelError::Provider(
            "model catalog request was rejected".into(),
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length as usize > MAX_BODY_BYTES)
    {
        return Err(ModelError::Provider("model catalog is too large".into()));
    }
    let etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|value| value.to_str().ok())
        .filter(|value| valid_etag(value))
        .map(str::to_owned);
    let mut response = response;
    let mut body = Vec::new();
    while let Some(chunk) = tokio::select! {
        _ = cancel.cancelled() => return Err(ModelError::Cancelled),
        chunk = response.chunk() => chunk.map_err(|_| ModelError::Provider("model catalog could not be read".into()))?,
    } {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_BODY_BYTES {
            return Err(ModelError::Provider("model catalog is too large".into()));
        }
    }
    Ok(Fetched::Updated {
        etag,
        models: parse(source, &body)?,
    })
}
