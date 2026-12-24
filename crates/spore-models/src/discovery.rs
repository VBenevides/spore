//! Bounded provider model-list discovery. Discovered identities are data, not authority.
use crate::{ModelError, auth::Secret, http::Kind};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const MAX_MODELS: usize = 512;
pub const MAX_BODY_BYTES: usize = 256 * 1024;
pub const MAX_ID_CHARS: usize = 128;
/// Provider-reported token limits below this are too small to trust.
pub const MIN_LIMIT_TOKENS: usize = 1024;
/// Provider-reported token limits above this are too large to trust.
pub const MAX_LIMIT_TOKENS: usize = 10_000_000;
pub const MAX_REASONING_EFFORTS: usize = 7;
pub const MAX_REASONING_FIELD_CHARS: usize = 64;

/// The seven names `ReasoningPlan` understands. Anything else is ignored.
const REASONING_LEVELS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteModel {
    pub id: String,
    pub created: Option<u64>,
    /// Context window reported by the provider, when it is plausible.
    #[serde(default)]
    pub context_tokens: Option<usize>,
    /// Maximum output tokens reported by the provider, when it is plausible.
    #[serde(default)]
    pub output_tokens: Option<usize>,
    /// Image input support when the endpoint explicitly lists input modalities.
    #[serde(default)]
    pub supports_images: Option<bool>,
    /// `Some` only for reasoning models. An empty list means reasoning is
    /// supported without an effort ladder; `None` means no reasoning support.
    #[serde(default)]
    pub reasoning_efforts: Option<Vec<String>>,
    /// Chat Completions field the provider expects for reasoning effort.
    #[serde(default)]
    pub reasoning_field: Option<String>,
}

/// Routes that publish a model list. Subscription routes do not.
pub fn supported(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::OpenAi | Kind::OpenAiCompatible | Kind::Anthropic | Kind::OpenCode | Kind::OpenCodeGo
    )
}

fn default_endpoint(kind: Kind) -> &'static str {
    match kind {
        Kind::Anthropic => "https://api.anthropic.com/v1/models",
        Kind::OpenCode => "https://opencode.ai/inference/v1/models",
        Kind::OpenCodeGo => "https://opencode.ai/inference/go/v1/models",
        _ => "https://api.openai.com/v1/models",
    }
}

/// Derive the model-list endpoint from a configured request endpoint.
fn endpoint_for(kind: Kind, endpoint: Option<&str>) -> Result<reqwest::Url, ModelError> {
    let url = match endpoint {
        None if kind == Kind::OpenAiCompatible => {
            return Err(ModelError::Invalid(
                "OpenAI-compatible endpoint is required".into(),
            ));
        }
        None => reqwest::Url::parse(default_endpoint(kind))
            .map_err(|_| ModelError::Invalid("invalid provider endpoint".into()))?,
        Some(endpoint) => {
            let mut url = reqwest::Url::parse(endpoint)
                .map_err(|_| ModelError::Invalid("invalid provider endpoint".into()))?;
            let path = url.path().trim_end_matches('/').to_owned();
            let mut segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
            if matches!(
                segments.last(),
                Some(&"completions" | &"responses" | &"messages")
            ) {
                segments.pop();
                if segments.last() == Some(&"chat") {
                    segments.pop();
                }
            }
            if kind == Kind::OpenAiCompatible && segments.is_empty() {
                segments.push("v1");
            }
            url.set_path(&format!("/{}/models", segments.join("/")));
            url
        }
    };
    crate::http::check_endpoint(&url)?;
    Ok(url)
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_CHARS
        && id
            .chars()
            .all(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\'' | '\\'))
}

fn parse_tokens(value: Option<&serde_json::Value>) -> Option<usize> {
    value
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| (MIN_LIMIT_TOKENS..=MAX_LIMIT_TOKENS).contains(value))
}

fn parse_image_support(entry: &serde_json::Value) -> Option<bool> {
    let modalities = entry
        .get("architecture")?
        .get("input_modalities")?
        .as_array()?;
    if modalities.is_empty()
        || modalities
            .iter()
            .any(|item| item.as_str().is_none_or(str::is_empty))
    {
        return None;
    }
    Some(modalities.iter().any(|item| item.as_str() == Some("image")))
}

fn parse_reasoning_efforts(entry: &serde_json::Value, kind: Kind) -> Option<Vec<String>> {
    if kind == Kind::OpenAiCompatible
        && let Some(values) = entry.get("supported_reasoning_efforts")
    {
        let values = values.as_array()?;
        let mut efforts = Vec::new();
        for effort in values.iter().filter_map(serde_json::Value::as_str) {
            if REASONING_LEVELS.contains(&effort) && !efforts.iter().any(|value| value == effort) {
                efforts.push(effort.to_owned());
            }
        }
        // An empty or invalid list is not evidence of a default effort ladder.
        return (!efforts.is_empty()).then_some(efforts);
    }
    let reasoning = entry.get("capabilities")?.get("reasoning")?;
    if reasoning
        .get("supported")
        .and_then(serde_json::Value::as_bool)
        != Some(true)
    {
        return None;
    }
    let mut efforts = Vec::new();
    if let Some(values) = reasoning
        .get("effort")
        .and_then(serde_json::Value::as_array)
    {
        for effort in values.iter().filter_map(serde_json::Value::as_str) {
            if !REASONING_LEVELS.contains(&effort)
                || efforts
                    .iter()
                    .any(|existing: &String| existing.as_str() == effort)
            {
                continue;
            }
            efforts.push(effort.to_owned());
            if efforts.len() == MAX_REASONING_EFFORTS {
                break;
            }
        }
    }
    Some(efforts)
}

fn parse_reasoning_field(entry: &serde_json::Value) -> Option<String> {
    let value = entry
        .get("api")?
        .get("chat-completions")?
        .get("compatibility")?
        .get("reasoning_field")?
        .as_str()?;
    (!value.is_empty()
        && value.len() <= MAX_REASONING_FIELD_CHARS
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
    .then(|| value.to_owned())
}

fn parse(body: &[u8], kind: Kind) -> Result<Vec<RemoteModel>, ModelError> {
    let value: serde_json::Value = serde_json::from_slice(body)
        .map_err(|_| ModelError::Provider("provider model list is not valid JSON".into()))?;
    let data = value["data"].as_array().ok_or_else(|| {
        ModelError::Provider("provider model list has an unexpected shape".into())
    })?;
    if data.len() > MAX_MODELS {
        return Err(ModelError::Provider(
            "provider model list is too large".into(),
        ));
    }
    let mut models = Vec::new();
    for entry in data {
        let Some(id) = entry["id"].as_str().filter(|id| valid_id(id)) else {
            continue;
        };
        // A discovered list cannot add a route the catalog does not use.
        if models.iter().any(|model: &RemoteModel| model.id == id) {
            continue;
        }
        let limit = entry.get("limit");
        models.push(RemoteModel {
            id: id.into(),
            created: entry["created_at"].as_u64().or(entry["created"].as_u64()),
            context_tokens: parse_tokens(limit.and_then(|limit| limit.get("context"))),
            output_tokens: parse_tokens(limit.and_then(|limit| limit.get("output"))),
            supports_images: parse_image_support(entry),
            reasoning_efforts: parse_reasoning_efforts(entry, kind),
            reasoning_field: parse_reasoning_field(entry),
        });
    }
    if models.is_empty() {
        return Err(ModelError::Provider(
            "provider model list contained no usable identity".into(),
        ));
    }
    let _ = kind;
    Ok(models)
}

pub async fn fetch(
    kind: Kind,
    token: Secret,
    endpoint: Option<&str>,
    cancel: CancellationToken,
) -> Result<Vec<RemoteModel>, ModelError> {
    if !supported(kind) {
        return Err(ModelError::Invalid(crate::NO_MODEL_LIST.into()));
    }
    let url = endpoint_for(kind, endpoint)?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| ModelError::Provider("HTTP client initialization failed".into()))?;
    let mut request = client.get(url).header("accept", "application/json");
    request = match kind {
        Kind::Anthropic => request
            .header("x-api-key", token.expose())
            .header("anthropic-version", "2023-06-01"),
        Kind::OpenAiCompatible if token.expose().is_empty() => request,
        _ => request.bearer_auth(token.expose()),
    };
    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(ModelError::Cancelled),
        response = request.send() => response.map_err(|error| ModelError::Transport {
            message: if error.is_timeout() { "deadline exceeded" } else { "connection failed" },
            source: error,
        })?,
    };
    if !response.status().is_success() {
        return Err(ModelError::Provider(
            "provider model list request was rejected".into(),
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length as usize > MAX_BODY_BYTES)
    {
        return Err(ModelError::Provider(
            "provider model list is too large".into(),
        ));
    }
    let mut body = Vec::new();
    let mut response = response;
    while let Some(chunk) = tokio::select! {
        _ = cancel.cancelled() => return Err(ModelError::Cancelled),
        chunk = response.chunk() => chunk.map_err(|_| ModelError::Provider("provider model list could not be read".into()))?,
    } {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_BODY_BYTES {
            return Err(ModelError::Provider(
                "provider model list is too large".into(),
            ));
        }
    }
    parse(&body, kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn image_input_requires_explicit_valid_modalities() {
        let body = serde_json::json!({"data": [
            {"id":"text", "architecture":{"input_modalities":["text"]}},
            {"id":"vision", "architecture":{"input_modalities":["text","image"]}},
            {"id":"empty", "architecture":{"input_modalities":[]}},
            {"id":"malformed", "architecture":{"input_modalities":["text",null]}},
            {"id":"missing"}
        ]})
        .to_string();
        let models = parse(body.as_bytes(), Kind::OpenAiCompatible).unwrap();
        assert_eq!(
            models.iter().map(|m| m.supports_images).collect::<Vec<_>>(),
            [Some(false), Some(true), None, None, None]
        );
        let old = serde_json::json!({"id":"old", "created":null});
        assert_eq!(
            serde_json::from_value::<RemoteModel>(old)
                .unwrap()
                .supports_images,
            None
        );
    }

    #[test]
    fn unsafe_identities_are_rejected_and_duplicates_are_removed() {
        let body = serde_json::to_vec(&serde_json::json!({"data": [
            {"id": "good-model"},
            {"id": "good-model"},
            {"id": "bad model"},
            {"id": ""},
            {"id": 7},
            {"id": "quo\"te"}
        ]}))
        .unwrap();
        let models = parse(&body, Kind::OpenAi).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "good-model");
        assert!(parse(br#"{"data":[]}"#, Kind::OpenAi).is_err());
        assert!(parse(br#"{"nope":1}"#, Kind::OpenAi).is_err());
        assert!(parse(b"not json", Kind::OpenAi).is_err());
        assert!(parse(br#"{"data":[{"id":""}]}"#, Kind::Anthropic).is_err());
    }
    #[test]
    fn compatible_reasoning_efforts_are_parsed_without_inventing_levels() {
        let body = serde_json::json!({"data": [
            {"id":"local", "supported_reasoning_efforts":["none", "low", "medium", "high", "xhigh", "low", "unknown", null]},
            {"id":"empty", "supported_reasoning_efforts":[]},
            {"id":"invalid", "supported_reasoning_efforts":"high"},
            {"id":"missing"}
        ]}).to_string();
        let models = parse(body.as_bytes(), Kind::OpenAiCompatible).unwrap();
        assert_eq!(
            models[0].reasoning_efforts,
            Some(
                ["none", "low", "medium", "high", "xhigh"]
                    .map(str::to_owned)
                    .to_vec()
            )
        );
        assert!(
            models[1..]
                .iter()
                .all(|model| model.reasoning_efforts.is_none())
        );
    }

    #[test]
    fn opencode_go_metadata_is_parsed_deduplicated_and_bounded() {
        let body = serde_json::json!({"data": [{
            "id": "deepseek-v4.1-flash",
            "created": 1700000000,
            "limit": {"context": 1_000_000, "output": 384_000},
            "capabilities": {"reasoning": {
                "supported": true,
                "effort": ["low", "high", "max", "default", "low", null, 7, "medium", "minimal", "none", "xhigh"]
            }},
            "api": {"chat-completions": {"compatibility": {"reasoning_field": "reasoning_content"}}}
        }]})
        .to_string();
        let models = parse(body.as_bytes(), Kind::OpenCodeGo).unwrap();
        let model = &models[0];
        assert_eq!(model.created, Some(1_700_000_000));
        assert_eq!(model.context_tokens, Some(1_000_000));
        assert_eq!(model.output_tokens, Some(384_000));
        // Unknown names, non-strings, and duplicates are dropped. The seven
        // remaining known levels keep their published order.
        assert_eq!(
            model.reasoning_efforts,
            Some(
                ["low", "high", "max", "medium", "minimal", "none", "xhigh"]
                    .map(str::to_owned)
                    .to_vec()
            )
        );
        assert_eq!(model.reasoning_field.as_deref(), Some("reasoning_content"));
    }

    #[test]
    fn non_reasoning_models_and_invalid_metadata_are_ignored() {
        let body = serde_json::json!({"data": [
            {
                "id": "glm-5",
                "limit": {"context": 200_000, "output": 8_192},
                "capabilities": {"reasoning": {"supported": false, "effort": ["low"]}},
                "api": {"chat-completions": {"compatibility": {"reasoning_field": "bad field!"}}}
            },
            {"id": "tiny", "limit": {"context": 1_023, "output": 10_000_001}},
            {"id": "huge", "limit": {"context": 10_000_001, "output": 0}},
            {"id": "boundary", "limit": {"context": 1_024, "output": 10_000_000}},
            {"id": "no-ladder", "capabilities": {"reasoning": {"supported": true}}}
        ]})
        .to_string();
        let models = parse(body.as_bytes(), Kind::OpenCodeGo).unwrap();
        assert_eq!(models.len(), 5);
        assert_eq!(models[0].reasoning_efforts, None);
        assert_eq!(models[0].reasoning_field, None);
        assert_eq!(models[1].context_tokens, None);
        assert_eq!(models[1].output_tokens, None);
        assert_eq!(models[2].context_tokens, None);
        assert_eq!(models[2].output_tokens, None);
        assert_eq!(models[3].context_tokens, Some(1_024));
        assert_eq!(models[3].output_tokens, Some(10_000_000));
        assert_eq!(models[4].reasoning_efforts, Some(vec![]));
        assert_eq!(models[4].reasoning_field, None);
    }

    #[test]
    fn model_list_endpoints_derive_from_the_request_endpoint() {
        let url =
            endpoint_for(Kind::OpenAi, Some("http://127.0.0.1:9/v1/chat/completions")).unwrap();
        assert_eq!(url.as_str(), "http://127.0.0.1:9/v1/models");
        assert!(endpoint_for(Kind::Anthropic, Some("http://example.com/v1/messages")).is_err());
        assert!(!supported(Kind::Codex) && !supported(Kind::Claude));
        assert_eq!(
            endpoint_for(Kind::OpenCode, None).unwrap().as_str(),
            "https://opencode.ai/inference/v1/models"
        );
        assert_eq!(
            endpoint_for(Kind::OpenCodeGo, None).unwrap().as_str(),
            "https://opencode.ai/inference/go/v1/models"
        );
    }
}
