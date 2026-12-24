//! Bounded rejection classification. Never return provider-controlled text.
use crate::{ModelError, http::Kind};
use serde_json::Value;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(super) async fn rejection(
    kind: Kind,
    mut response: reqwest::Response,
    cancel: CancellationToken,
) -> ModelError {
    let status = response.status().as_u16();
    let retry_after = response.headers().get("retry-after").map(|value| {
        value
            .to_str()
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .map(Duration::from_secs)
            .unwrap_or(Duration::MAX)
    });
    let read = async {
        const LIMIT: usize = 16 * 1024;
        if response
            .content_length()
            .is_some_and(|length| length > LIMIT as u64)
        {
            return None;
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if chunk.len() > LIMIT.saturating_sub(body.len()) {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Value>(&body).ok()
    };
    let body = tokio::select! {
        _ = cancel.cancelled() => return ModelError::Cancelled,
        result = tokio::time::timeout(Duration::from_secs(3), read) => result.ok().flatten(),
    };
    let route = match kind {
        Kind::Codex => "Codex subscription",
        Kind::Claude => "Claude subscription",
        Kind::CommandCode => "Command Code API",
        Kind::CommandCodeSub => "Command Code subscription",
        Kind::OpenAi => "OpenAI API",
        Kind::OpenAiCompatible => "OpenAI-compatible endpoint",
        Kind::Anthropic => "Anthropic API",
        Kind::OpenCode => "OpenCode Zen",
        Kind::OpenCodeGo => "OpenCode Go",
    };
    if let Some(error) = typed_rejection(status, body.as_ref()) {
        return error;
    }
    let reason = body.as_ref().map(classify).unwrap_or("request rejected");
    let diagnostic = if kind == Kind::OpenCodeGo && status == 400 {
        body.as_ref().and_then(safe_error_fields)
    } else {
        None
    };
    let diagnostic = diagnostic
        .map(|fields| format!(" [{fields}]"))
        .unwrap_or_default();
    ModelError::ProviderRejected {
        status: body.as_ref().and_then(payload_status).unwrap_or(status),
        message: format!(
            "{route} HTTP {status}: {reason}{diagnostic}. Credentials and response text were omitted."
        ),
        retry_after,
    }
}

/// Include only short, identifier-shaped error metadata. Messages and bodies never pass.
fn safe_error_fields(body: &Value) -> Option<String> {
    let error = &body["error"];
    let fields = ["code", "type", "param"]
        .into_iter()
        .filter_map(|key| {
            error[key]
                .as_str()
                .and_then(safe_identifier)
                .map(|value| format!("error.{key}={value}"))
        })
        .collect::<Vec<_>>();
    (!fields.is_empty()).then(|| fields.join(", "))
}

fn safe_identifier(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.len() > 64 {
        return None;
    }
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return None;
    }
    Some(value.to_ascii_lowercase())
}

/// Classify the typed rejections that permit quota-aware recovery. Context
/// hits are checked first because they also surface as 429 and must never
/// trigger account rotation.
fn typed_rejection(status: u16, body: Option<&Value>) -> Option<ModelError> {
    if matches!(status, 401 | 403) {
        return Some(ModelError::ProviderRejected {
            status,
            message: format!("HTTP {status}: authentication or permission rejected"),
            retry_after: None,
        });
    }
    if status == 413 || body.is_some_and(context_limit) {
        return Some(ModelError::ContextLimit);
    }
    if quota_status(status) || body.is_some_and(quota_exhausted) {
        return Some(ModelError::Quota);
    }
    None
}

fn quota_status(status: u16) -> bool {
    matches!(status, 402 | 429)
}

/// Stream errors must not trigger pre-stream account/model rotation. Preserve
/// only a safe status; never attach the in-band message or error body.
pub(super) fn payload_rejection(body: &Value) -> ModelError {
    if context_limit(body) {
        return ModelError::ContextLimit;
    }
    if let Some(status) = payload_status(body) {
        if status == 413 {
            return ModelError::ContextLimit;
        }
        return ModelError::ProviderRejected {
            status,
            message: format!(
                "provider emitted an error event (status {status}); payload not logged"
            ),
            retry_after: None,
        };
    }
    ModelError::Provider("provider emitted an error event; payload not logged".into())
}

fn payload_status(body: &Value) -> Option<u16> {
    for pointer in ["/error/code", "/error/type", "/code", "/type"] {
        let Some(code) = body.pointer(pointer).and_then(Value::as_str) else {
            continue;
        };
        let status = match code {
            "authentication_error" | "invalid_api_key" | "unauthorized" => 401,
            "permission_error" | "permission_denied" | "forbidden" => 403,
            "rate_limit_error" | "rate_limit_exceeded" | "too_many_requests" => 429,
            "insufficient_quota"
            | "quota_exceeded"
            | "usage_limit_reached"
            | "billing_hard_limit" => 402,
            "invalid_request_error"
            | "invalid_function_parameters"
            | "invalid_json_schema"
            | "unsupported_parameter"
            | "content_policy_violation"
            | "content_filter"
            | "safety_block" => 400,
            "model_not_found" | "unsupported_model" | "not_found_error" => 404,
            "overloaded_error" => 529,
            _ => continue,
        };
        return Some(status);
    }
    for pointer in [
        "/error/status",
        "/error/status_code",
        "/error/code",
        "/status",
        "/status_code",
        "/code",
    ] {
        let Some(value) = body.pointer(pointer) else {
            continue;
        };
        let status = value
            .as_u64()
            .or_else(|| value.as_str().and_then(|s| s.parse().ok()));
        if let Some(status) = status.filter(|status| (100..=599).contains(status)) {
            return Some(status as u16);
        }
    }
    None
}

fn quota_exhausted(body: &Value) -> bool {
    let code = body["error"]["code"]
        .as_str()
        .or_else(|| body["error"]["type"].as_str())
        .unwrap_or("");
    matches!(
        code,
        "insufficient_quota" | "quota_exceeded" | "usage_limit_reached" | "billing_hard_limit"
    )
}

/// Detect a context-window rejection from bounded codes and messages. The
/// matching text is never returned, logged, or attached to the typed error.
pub(super) fn context_limit(body: &Value) -> bool {
    let error = &body["error"];
    let code = error["code"]
        .as_str()
        .or_else(|| error["type"].as_str())
        .or_else(|| body["code"].as_str())
        .unwrap_or("");
    if matches!(
        code,
        "context_length_exceeded" | "context_limit_exceeded" | "context_window_exceeded"
    ) {
        return true;
    }
    let message = error["message"]
        .as_str()
        .or_else(|| error.as_str())
        .or_else(|| body["detail"].as_str())
        .or_else(|| body["message"].as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    [
        "context_length_exceeded",
        "context length",
        "context_limit",
        "context limit",
        "context_window",
        "context window",
        "maximum context",
        "max context",
        "maximum number of tokens",
        "too many tokens",
        "too many input tokens",
        "prompt is too long",
        "prompt too long",
        "input is too long",
        "input too long",
        "exceeds the context",
        "reduce the length",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

fn classify(body: &Value) -> &'static str {
    let error = &body["error"];
    let code = error["code"].as_str().unwrap_or("");
    let param = error["param"]
        .as_str()
        .unwrap_or("")
        .split(['.', '['])
        .next()
        .unwrap_or("");
    let message = error["message"]
        .as_str()
        .or_else(|| body["detail"].as_str())
        .or_else(|| body["message"].as_str())
        .or_else(|| error.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match code {
        "model_not_found" | "unsupported_model" => {
            return "model unavailable for this provider route";
        }
        "invalid_function_parameters" | "invalid_json_schema" => return "tool schema rejected",
        "unsupported_parameter" => return "unsupported request parameter",
        "context_length_exceeded" => return "model context limit exceeded",
        _ => {}
    }
    if message.contains("model")
        && [
            "not supported",
            "not available",
            "not found",
            "does not exist",
            "do not have access",
        ]
        .iter()
        .any(|phrase| message.contains(phrase))
    {
        return "model unavailable for this provider route";
    }
    if message.contains("schema")
        && (param == "tools" || message.contains("function") || message.contains("tools"))
    {
        return "tool schema rejected";
    }
    if message.contains("unsupported parameter") {
        return "unsupported request parameter";
    }
    // Use fixed labels only. Even error codes and parameter names can echo input.
    match param {
        "tools" => "request rejected (tools)",
        "input" => "request rejected (input)",
        "instructions" => "request rejected (instructions)",
        "model" => "request rejected (model)",
        _ => "request rejected",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn quota_status_accepts_402_and_429_but_not_overload() {
        for status in [402, 429] {
            assert!(quota_status(status), "{status} should be a quota status");
        }
        for status in [400, 401, 403, 404, 500, 502, 503, 529] {
            assert!(
                !quota_status(status),
                "{status} should not be a quota status"
            );
        }
    }

    #[test]
    fn explicit_quota_codes_are_recognized_and_unrelated_codes_rejected() {
        for code in [
            "insufficient_quota",
            "quota_exceeded",
            "usage_limit_reached",
            "billing_hard_limit",
        ] {
            assert!(quota_exhausted(&json!({"error":{"code":code}})), "{code}");
        }
        for code in [
            "invalid_request_error",
            "model_not_found",
            "rate_limit_exceeded",
            "quota",
        ] {
            assert!(!quota_exhausted(&json!({"error":{"code":code}})), "{code}");
        }
    }

    #[test]
    fn typed_rejection_checks_context_before_quota_status() {
        let context = json!({"error":{"code":"context_length_exceeded"}});
        assert!(matches!(
            typed_rejection(429, Some(&context)),
            Some(ModelError::ContextLimit)
        ));

        assert!(matches!(
            typed_rejection(429, None),
            Some(ModelError::Quota)
        ));
        assert!(typed_rejection(529, None).is_none());
    }

    #[test]
    fn typed_rejection_accepts_explicit_quota_codes_at_other_statuses() {
        let quota = json!({"error":{"code":"insufficient_quota"}});
        assert!(matches!(
            typed_rejection(400, Some(&quota)),
            Some(ModelError::Quota)
        ));

        let unrelated = json!({"error":{"code":"server_error"}});
        assert!(typed_rejection(500, Some(&unrelated)).is_none());
        assert!(typed_rejection(400, None).is_none());
    }

    #[test]
    fn in_band_errors_keep_status_and_exclude_deterministic_failures_without_echoing_payloads() {
        for code in [
            "authentication_error",
            "permission_error",
            "rate_limit_error",
            "invalid_function_parameters",
            "invalid_json_schema",
            "unsupported_parameter",
            "model_not_found",
            "unsupported_model",
            "insufficient_quota",
            "quota_exceeded",
            "usage_limit_reached",
            "billing_hard_limit",
            "content_policy_violation",
            "content_filter",
            "safety_block",
        ] {
            let error = payload_rejection(
                &json!({"error":{"code":code,"message":"private-sensitive-text"}}),
            );
            assert!(!error.can_retry(), "{code}: {error}");
            assert!(
                !error.is_quota(),
                "streamed errors must not rotate accounts"
            );
            assert!(!error.to_string().contains("private-sensitive-text"));
        }
        for status in [500, 502, 503, 504, 529] {
            assert!(payload_rejection(&json!({"error":{"code":status}})).can_retry());
        }
        assert!(payload_rejection(&json!({"error":{"type":"overloaded_error"}})).can_retry());
        assert!(
            payload_rejection(
                &json!({"error":{"message":"Provider returned an error in payload"}})
            )
            .can_retry()
        );
        assert!(matches!(
            payload_rejection(&json!({"error":{"code":"context_length_exceeded"}})),
            ModelError::ContextLimit
        ));
    }
}
