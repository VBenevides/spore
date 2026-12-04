//! Bounded hosted-search fallback. Every stage is optional and every failure is
//! classified: transport/provider failures may fall through, cancellation and
//! host policy denials stop the chain immediately.
use super::{WebFailure, denied, failed, fetch, read_body_with_types, validate};
use async_trait::async_trait;
use reqwest::{
    Client, Url,
    header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue},
};
use serde_json::{Value, json};
use spore_models::auth::{Secret, resolve_key};
use spore_policy::ExecutionError;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const PARALLEL_ENDPOINT: &str = "https://search.parallel.ai/mcp";
const EXA_ENDPOINT: &str = "https://mcp.exa.ai/mcp";
const MCP_TYPES: [&str; 2] = ["application/json", "text/event-stream"];
const REQUEST_BYTES: usize = 16_384;
const MAX_RESULTS: usize = 5;
const MAX_TEXT: usize = 12_000;
const MAX_ENTRY_TEXT: usize = 2_000;
const MAX_TITLE: usize = 512;
const MAX_URL: usize = 2_048;
const MAX_REASON: usize = 240;
const MAX_EVENTS: usize = 64;
pub(super) const SEARCH_DEADLINE: Duration = Duration::from_secs(15);
const STAGE_DEADLINE: Duration = Duration::from_secs(6);
const SESSION_CLEANUP_DEADLINE: Duration = Duration::from_secs(1);

/// A stage failure that may continue the chain, or a terminal failure that must
/// never trigger another provider.
enum StageError {
    Fallback(String),
    Stop(ExecutionError),
}

#[async_trait]
trait SearchProvider: Send + Sync {
    fn label(&self) -> &'static str;
    async fn search(&self, query: &str) -> Result<Value, StageError>;
}

/// Host-controlled credentials. Provider account credentials are deliberately
/// not consulted, and secrets are resolved only for the selected search service.
/// Both hosted providers accept anonymous requests, so every secret is optional.
struct Credentials {
    parallel: Option<Secret>,
    exa: Option<Secret>,
}
impl Credentials {
    fn from_environment() -> Result<Self, ExecutionError> {
        Ok(Self {
            parallel: environment_key("PARALLEL_API_KEY", "Parallel")?,
            exa: environment_key("EXA_API_KEY", "Exa")?,
        })
    }
}
fn environment_key(name: &str, provider: &str) -> Result<Option<Secret>, ExecutionError> {
    match std::env::var(name) {
        Ok(value) => parse_environment_key(provider, &value),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(denied(format!(
            "{provider} search credential is not valid UTF-8"
        ))),
    }
}
/// Validate an optional host key without echoing its value. An empty or
/// whitespace-only value is treated as absent so an exported empty variable
/// keeps the anonymous path. Resolution is deliberately restricted to the two
/// search-specific process variables; model account credentials and the worker
/// environment are never consulted.
fn parse_environment_key(provider: &str, value: &str) -> Result<Option<Secret>, ExecutionError> {
    if value.trim().is_empty() {
        return Ok(None);
    }
    resolve_key(None, Some(value), None)
        .map(Some)
        .map_err(|_| denied(format!("{provider} search credential is invalid")))
}

pub(super) async fn run(query: &str, cancel: &CancellationToken) -> Result<Value, ExecutionError> {
    let credentials = Credentials::from_environment()?;
    let parallel = HostedMcp::new(Hosted::Parallel, credentials.parallel.clone());
    let native = NativeSearch;
    let exa = HostedMcp::new(Hosted::Exa, credentials.exa.clone());
    let wikipedia = Wikipedia;
    // Parallel hosted MCP -> provider-native diagnostic -> Exa hosted MCP ->
    // keyless public index. The hosted endpoints are anonymous by default;
    // optional keys only add auth headers and higher limits. The native stage
    // documents the current provider-adapter gap instead of fabricating a
    // transport.
    let providers = configured_chain(&parallel, &native, &exa, &wikipedia);
    run_chain(&providers, query, cancel).await
}

fn configured_chain<'a>(
    parallel: &'a dyn SearchProvider,
    native: &'a dyn SearchProvider,
    exa: &'a dyn SearchProvider,
    wikipedia: &'a dyn SearchProvider,
) -> Vec<&'a dyn SearchProvider> {
    vec![parallel, native, exa, wikipedia]
}

async fn run_chain(
    providers: &[&dyn SearchProvider],
    query: &str,
    cancel: &CancellationToken,
) -> Result<Value, ExecutionError> {
    let mut attempts = Vec::new();
    for provider in providers {
        if cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ExecutionError::Cancelled),
            outcome = tokio::time::timeout(STAGE_DEADLINE, provider.search(query)) => outcome,
        };
        match outcome {
            Err(_) => attempts.push(json!({
                "provider": provider.label(),
                "error": "provider deadline exceeded"
            })),
            Ok(Err(StageError::Stop(error))) => return Err(error),
            Ok(Err(StageError::Fallback(reason))) => attempts.push(json!({
                "provider": provider.label(),
                "error": bounded(&reason, MAX_REASON)
            })),
            Ok(Ok(mut value)) => {
                if let Some(object) = value.as_object_mut() {
                    object.insert("attempts".into(), Value::Array(attempts));
                }
                return Ok(value);
            }
        }
    }
    let reasons = attempts
        .iter()
        .map(|attempt| {
            format!(
                "{}: {}",
                attempt["provider"].as_str().unwrap_or("search provider"),
                attempt["error"].as_str().unwrap_or("failed")
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    Err(failed(format!(
        "all web search providers failed: {reasons}"
    )))
}

fn bounded(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .take(limit)
        .collect()
}

/// Map a typed stage failure. Provider transport, protocol, and content
/// failures fall through; policy, credential, and cancellation failures stop.
fn classify(error: WebFailure, provider: &str) -> StageError {
    match error {
        WebFailure::Terminal(error) => StageError::Stop(error),
        WebFailure::Recoverable(error) => {
            StageError::Fallback(bounded(&format!("{provider}: {error}"), MAX_REASON))
        }
    }
}

#[derive(Clone, Copy)]
enum Hosted {
    Parallel,
    Exa,
}
impl Hosted {
    fn label(self) -> &'static str {
        match self {
            Self::Parallel => "Parallel hosted MCP",
            Self::Exa => "Exa hosted MCP",
        }
    }
    fn endpoint(self) -> &'static str {
        match self {
            Self::Parallel => PARALLEL_ENDPOINT,
            Self::Exa => EXA_ENDPOINT,
        }
    }
    fn tool(self) -> &'static str {
        match self {
            Self::Parallel => "web_search",
            Self::Exa => "web_search_exa",
        }
    }
    fn arguments(self, query: &str) -> Value {
        match self {
            // One search query is valid; Parallel recommends two or three.
            Self::Parallel => json!({"objective":query,"search_queries":[query]}),
            // Exa's current schema requires both fields; send the query for both.
            Self::Exa => json!({"query":query,"objective":query}),
        }
    }
    fn authorization(self, secret: &Secret) -> Result<(HeaderName, HeaderValue), ExecutionError> {
        let (name, value) = match self {
            Self::Parallel => (
                HeaderName::from_static("authorization"),
                format!("Bearer {}", secret.expose()),
            ),
            Self::Exa => (
                HeaderName::from_static("x-api-key"),
                secret.expose().to_owned(),
            ),
        };
        if value.len() > 4_096 {
            return Err(denied("search credential is too long"));
        }
        HeaderValue::from_str(&value)
            .map(|value| (name, value))
            .map_err(|_| denied("search credential cannot be used as an HTTP header"))
    }
}

struct HostedMcp {
    hosted: Hosted,
    secret: Option<Secret>,
}
impl HostedMcp {
    fn new(hosted: Hosted, secret: Option<Secret>) -> Self {
        Self { hosted, secret }
    }
}
#[async_trait]
impl SearchProvider for HostedMcp {
    fn label(&self) -> &'static str {
        self.hosted.label()
    }
    async fn search(&self, query: &str) -> Result<Value, StageError> {
        let endpoint = validate(self.hosted.endpoint())
            .map_err(|error| classify(WebFailure::Terminal(error), self.hosted.label()))?;
        self.mcp_search(&endpoint, query)
            .await
            .map_err(|error| classify(error, self.hosted.label()))
    }
}
impl HostedMcp {
    async fn mcp_search(&self, endpoint: &Url, query: &str) -> Result<Value, WebFailure> {
        let client = super::pinned_client(endpoint).await?;
        self.mcp_search_with_client(&client, endpoint, query).await
    }
    async fn mcp_search_with_client(
        &self,
        client: &Client,
        endpoint: &Url,
        query: &str,
    ) -> Result<Value, WebFailure> {
        let label = self.hosted.label();
        let mut headers = HeaderMap::new();
        if let Some(secret) = &self.secret {
            let (name, value) = self
                .hosted
                .authorization(secret)
                .map_err(WebFailure::Terminal)?;
            headers.insert(name, value);
        }
        let initialize = json!({
            "jsonrpc":"2.0",
            "id":1,
            "method":"initialize",
            "params":{
                "protocolVersion":"2025-03-26",
                "capabilities":{},
                "clientInfo":{"name":"spore-web-search","version":"0.1"}
            }
        });
        let response = post_mcp(
            client,
            endpoint,
            &initialize,
            &headers,
            None,
            None,
            true,
            label,
        )
        .await?;
        let session = response.session.clone();
        let mut protocol = None;
        let outcome = async {
            let initialized = parse_mcp_response(&response.content_type, &response.body, 1, label)
                .map_err(WebFailure::Recoverable)?;
            let negotiated = initialized["protocolVersion"]
                .as_str()
                .filter(|value| {
                    !value.is_empty()
                        && value.len() <= 32
                        && value
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"-. ".contains(&byte))
                })
                .ok_or_else(|| {
                    WebFailure::Recoverable(failed(format!(
                        "{label} returned an invalid protocol version"
                    )))
                })?;
            protocol = Some(negotiated.to_owned());
            let notification = json!({
                "jsonrpc":"2.0",
                "method":"notifications/initialized"
            });
            post_mcp(
                client,
                endpoint,
                &notification,
                &headers,
                session.as_deref(),
                Some(negotiated),
                false,
                label,
            )
            .await?;
            let call = json!({
                "jsonrpc":"2.0",
                "id":2,
                "method":"tools/call",
                "params":{
                    "name":self.hosted.tool(),
                    "arguments":self.hosted.arguments(query)
                }
            });
            let response = post_mcp(
                client,
                endpoint,
                &call,
                &headers,
                session.as_deref(),
                Some(negotiated),
                true,
                label,
            )
            .await?;
            let result = parse_mcp_response(&response.content_type, &response.body, 2, label)
                .map_err(WebFailure::Recoverable)?;
            normalize_result(self.hosted, result, self.secret.as_ref())
                .map_err(WebFailure::Recoverable)
        }
        .await;
        if let Some(session) = session.as_deref() {
            cleanup_session(client, endpoint, &headers, session, protocol.as_deref()).await;
        }
        outcome
    }
}

#[derive(Debug)]
struct McpResponse {
    content_type: String,
    body: String,
    session: Option<String>,
}

/// Best-effort, bounded cleanup of the fixed same-origin endpoint. Redirects are
/// never followed, no server-provided URL is used, and failures cannot change the
/// search result.
async fn cleanup_session(
    client: &Client,
    endpoint: &Url,
    credentials: &HeaderMap,
    session: &str,
    protocol: Option<&str>,
) {
    let cleanup = async {
        let mut request = client
            .delete(endpoint.clone())
            .header("mcp-session-id", session)
            .timeout(SESSION_CLEANUP_DEADLINE);
        for (name, value) in credentials {
            request = request.header(name, value);
        }
        if let Some(protocol) = protocol {
            request = request.header("mcp-protocol-version", protocol);
        }
        let _ = request.send().await;
    };
    let _ = tokio::time::timeout(SESSION_CLEANUP_DEADLINE, cleanup).await;
}

#[expect(
    clippy::too_many_arguments,
    reason = "one explicit request boundary keeps every MCP header and response check visible"
)]
async fn post_mcp(
    client: &Client,
    endpoint: &Url,
    payload: &Value,
    credentials: &HeaderMap,
    session: Option<&str>,
    protocol: Option<&str>,
    expect_body: bool,
    label: &str,
) -> Result<McpResponse, WebFailure> {
    let body = serde_json::to_vec(payload)
        .map_err(|error| WebFailure::Recoverable(failed(error.to_string())))?;
    if body.len() > REQUEST_BYTES {
        return Err(WebFailure::Recoverable(failed(
            "hosted MCP request exceeds the byte limit",
        )));
    }
    let mut request = client
        .post(endpoint.clone())
        .header(ACCEPT, "application/json, text/event-stream")
        .header(CONTENT_TYPE, "application/json")
        .body(body)
        .timeout(Duration::from_secs(5));
    for (name, value) in credentials {
        request = request.header(name, value);
    }
    if let Some(session) = session {
        request = request.header("mcp-session-id", session);
    }
    if let Some(protocol) = protocol {
        request = request.header("mcp-protocol-version", protocol);
    }
    let response = request.send().await.map_err(|error| {
        WebFailure::Recoverable(failed(format!(
            "{label} request failed: {}",
            error.without_url()
        )))
    })?;
    let session = response
        .headers()
        .get("mcp-session-id")
        .map(|value| {
            value.to_str().map(str::to_owned).map_err(|_| {
                WebFailure::Recoverable(failed(format!(
                    "{label} returned an invalid session identity"
                )))
            })
        })
        .transpose()?;
    if let Some(session) = &session
        && (session.is_empty()
            || session.len() > 256
            || !session.bytes().all(|byte| byte.is_ascii_graphic()))
    {
        return Err(WebFailure::Recoverable(failed(format!(
            "{label} returned an invalid session identity"
        ))));
    }
    if !response.status().is_success() {
        return Err(WebFailure::Recoverable(failed(format!(
            "{label} returned HTTP {}",
            response.status().as_u16()
        ))));
    }
    if !expect_body {
        return Ok(McpResponse {
            content_type: String::new(),
            body: String::new(),
            session,
        });
    }
    let (content_type, body) = read_body_with_types(response, &MCP_TYPES).await?;
    Ok(McpResponse {
        content_type,
        body,
        session,
    })
}

fn parse_mcp_response(
    content_type: &str,
    body: &str,
    id: u64,
    label: &str,
) -> Result<Value, ExecutionError> {
    let messages = match content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "application/json" => serde_json::from_str::<Value>(body)
            .map(|value| match value {
                Value::Array(values) => values,
                value => vec![value],
            })
            .map_err(|_| failed(format!("{label} returned invalid JSON")))?,
        "text/event-stream" => sse_messages(body, label)?,
        _ => {
            return Err(failed(format!(
                "{label} returned an unsupported content type"
            )));
        }
    };
    for message in messages {
        if message["id"] != json!(id) {
            continue;
        }
        if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(failed(format!(
                "{label} returned an invalid JSON-RPC version"
            )));
        }
        if let Some(code) = message["error"]["code"].as_i64() {
            return Err(failed(format!(
                "{label} returned JSON-RPC error code {code}"
            )));
        }
        return message
            .get("result")
            .cloned()
            .ok_or_else(|| failed(format!("{label} returned no JSON-RPC result")));
    }
    Err(failed(format!(
        "{label} returned no matching JSON-RPC response"
    )))
}

/// Count one finished SSE event and keep its JSON message. `[DONE]` and data
/// that is not JSON are dropped.
fn finish_event(
    data: &str,
    events: &mut usize,
    messages: &mut Vec<Value>,
    label: &str,
) -> Result<(), ExecutionError> {
    *events += 1;
    if *events > MAX_EVENTS {
        return Err(failed(format!("{label} returned too many SSE events")));
    }
    if data.trim() != "[DONE]"
        && let Ok(message) = serde_json::from_str::<Value>(data)
    {
        messages.push(message);
    }
    Ok(())
}

fn sse_messages(body: &str, label: &str) -> Result<Vec<Value>, ExecutionError> {
    let mut messages = Vec::new();
    let mut data = String::new();
    let mut events = 0;
    for line in body.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(value) = line.strip_prefix("data:") {
            let value = value.strip_prefix(' ').unwrap_or(value);
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value);
        } else if line.is_empty() && !data.is_empty() {
            finish_event(&data, &mut events, &mut messages, label)?;
            data.clear();
        }
    }
    if !data.is_empty() {
        finish_event(&data, &mut events, &mut messages, label)?;
    }
    Ok(messages)
}

fn check_error_flag(flag: Option<&Value>, label: &str) -> Result<(), ExecutionError> {
    match flag {
        None | Some(Value::Bool(false)) => Ok(()),
        Some(Value::Bool(true)) => Err(failed(format!("{label} reported a search error"))),
        Some(_) => Err(failed(format!("{label} returned a non-boolean isError"))),
    }
}

/// The non-empty text items of a tool result, at most 64 items.
fn text_chunks(content: Option<&Value>, label: &str) -> Result<Vec<String>, ExecutionError> {
    let Some(content) = content.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    if content.len() > 64 {
        return Err(failed(format!("{label} returned too many content items")));
    }
    Ok(content
        .iter()
        .filter(|item| item["type"] == "text")
        .filter_map(|item| item["text"].as_str())
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
        .collect())
}

fn normalize_result(
    hosted: Hosted,
    result: Value,
    secret: Option<&Secret>,
) -> Result<Value, ExecutionError> {
    let label = hosted.label();
    let object = result
        .as_object()
        .ok_or_else(|| failed(format!("{label} returned an invalid tool result")))?;
    check_error_flag(object.get("isError"), label)?;
    let chunks = text_chunks(object.get("content"), label)?;
    let structured = object
        .get("structuredContent")
        .filter(|value| !value.is_null())
        .cloned();
    let joined = if chunks.is_empty() {
        structured
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| failed(error.to_string()))?
            .unwrap_or_default()
    } else {
        chunks.join("\n\n")
    };
    if joined.trim().is_empty() {
        return Err(failed(format!("{label} returned no search content")));
    }
    let mut results = Vec::new();
    if let Some(structured) = &structured {
        extract_results(structured, hosted, secret, &mut results, 0);
    }
    for chunk in &chunks {
        if results.len() >= MAX_RESULTS {
            break;
        }
        if let Ok(value) = serde_json::from_str::<Value>(chunk) {
            extract_results(&value, hosted, secret, &mut results, 0);
        }
    }
    if results.is_empty() {
        for chunk in chunks.iter().take(MAX_RESULTS) {
            results.push(entry(
                Some(label),
                Some(hosted.endpoint()),
                Some(chunk.as_str()),
                hosted,
                secret,
            ));
        }
    }
    let joined = redact(&joined, secret);
    let truncated = joined.chars().count() > MAX_TEXT;
    Ok(json!({
        "provider":label,
        "source_url":hosted.endpoint(),
        "untrusted_remote_data":true,
        "truncated":truncated,
        "text":joined.chars().take(MAX_TEXT).collect::<String>(),
        "results":results
    }))
}

fn redact(value: &str, secret: Option<&Secret>) -> String {
    match secret {
        Some(secret) if !secret.expose().is_empty() => value.replace(secret.expose(), "[REDACTED]"),
        _ => value.to_owned(),
    }
}
fn leaks_secret(value: &str, secret: Option<&Secret>) -> bool {
    secret.is_some_and(|secret| !secret.expose().is_empty() && value.contains(secret.expose()))
}

/// Add one entry for an object that names a source or carries text.
fn push_object_result(
    object: &serde_json::Map<String, Value>,
    hosted: Hosted,
    secret: Option<&Secret>,
    results: &mut Vec<Value>,
) {
    let carries_result = object.keys().any(|key| {
        matches!(
            key.as_str(),
            "url" | "link" | "source_url" | "source" | "text" | "snippet"
        )
    });
    if !carries_result {
        return;
    }
    let url = ["url", "link", "source_url", "source"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str));
    let title = ["title", "name"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str));
    let snippet = text_value(object, &["snippet", "text", "excerpt", "description"]);
    if url.is_none() && snippet.is_none() {
        return;
    }
    let url = url.filter(|url| {
        (url.starts_with("https://") || url.starts_with("http://"))
            && url.len() <= MAX_URL
            && !leaks_secret(url, secret)
    });
    results.push(entry(title, url, snippet.as_deref(), hosted, secret));
}

fn extract_results(
    value: &Value,
    hosted: Hosted,
    secret: Option<&Secret>,
    results: &mut Vec<Value>,
    depth: usize,
) {
    if results.len() >= MAX_RESULTS || depth > 3 {
        return;
    }
    match value {
        Value::Array(items) => {
            for item in items {
                extract_results(item, hosted, secret, results, depth + 1);
                if results.len() >= MAX_RESULTS {
                    break;
                }
            }
        }
        Value::Object(object) => extract_object_results(object, hosted, secret, results, depth),
        Value::String(text) if !text.trim().is_empty() => {
            results.push(entry(None, None, Some(text), hosted, secret))
        }
        _ => {}
    }
}

fn extract_object_results(
    object: &serde_json::Map<String, Value>,
    hosted: Hosted,
    secret: Option<&Secret>,
    results: &mut Vec<Value>,
    depth: usize,
) {
    for key in ["results", "search_results", "sources", "citations", "data"] {
        if let Some(value) = object.get(key) {
            extract_results(value, hosted, secret, results, depth + 1);
            if results.len() >= MAX_RESULTS {
                return;
            }
        }
    }
    push_object_result(object, hosted, secret, results);
}

fn text_value(object: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        match object.get(*key) {
            Some(Value::String(value)) if !value.trim().is_empty() => return Some(value.clone()),
            Some(Value::Array(values)) => {
                let joined = values
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                if !joined.is_empty() {
                    return Some(joined);
                }
            }
            _ => {}
        }
    }
    None
}

fn entry(
    title: Option<&str>,
    url: Option<&str>,
    snippet: Option<&str>,
    hosted: Hosted,
    secret: Option<&Secret>,
) -> Value {
    let source_url = url
        .filter(|url| !leaks_secret(url, secret))
        .unwrap_or(hosted.endpoint());
    json!({
        "title":bounded(&redact(title.unwrap_or(hosted.label()), secret), MAX_TITLE),
        "source_url":source_url,
        "snippet":bounded(&redact(snippet.unwrap_or(""), secret), MAX_ENTRY_TEXT)
    })
}

struct NativeSearch;
#[async_trait]
impl SearchProvider for NativeSearch {
    fn label(&self) -> &'static str {
        "provider-native search"
    }
    async fn search(&self, _query: &str) -> Result<Value, StageError> {
        // The model adapters expose chat/responses only. Do not invent a
        // provider search request or spend provider billing without a primitive.
        Err(StageError::Fallback(
            "provider-native search is unavailable because this build does not expose a provider search primitive"
                .into(),
        ))
    }
}

struct Wikipedia;
#[async_trait]
impl SearchProvider for Wikipedia {
    fn label(&self) -> &'static str {
        "English Wikipedia"
    }
    async fn search(&self, query: &str) -> Result<Value, StageError> {
        let mut url = Url::parse("https://en.wikipedia.org/w/api.php")
            .map_err(|_| StageError::Stop(failed("invalid search provider configuration")))?;
        url.query_pairs_mut().extend_pairs([
            ("action", "query"),
            ("list", "search"),
            ("srsearch", query),
            ("srlimit", "5"),
            ("format", "json"),
        ]);
        let page = fetch(url.as_str()).await.map_err(|error| {
            let failure = match error {
                ExecutionError::Denied(_) | ExecutionError::Cancelled => {
                    WebFailure::Terminal(error)
                }
                _ => WebFailure::Recoverable(error),
            };
            classify(failure, self.label())
        })?;
        wikipedia_results(page)
            .map_err(|error| classify(WebFailure::Recoverable(error), self.label()))
    }
}

fn wikipedia_results(page: Value) -> Result<Value, ExecutionError> {
    if page["truncated"] == true {
        return Err(failed("search provider response exceeded parse budget"));
    }
    let data: Value = serde_json::from_str(page["text"].as_str().unwrap_or(""))
        .map_err(|_| failed("invalid search provider JSON"))?;
    let entries = data["query"]["search"]
        .as_array()
        .ok_or_else(|| failed("search provider returned no search result envelope"))?;
    let mut results = Vec::new();
    for entry in entries.iter().take(MAX_RESULTS) {
        let title = entry["title"]
            .as_str()
            .filter(|title| title.len() <= MAX_TITLE)
            .ok_or_else(|| failed("invalid search result title"))?;
        let mut url = Url::parse("https://en.wikipedia.org/wiki/")
            .map_err(|_| failed("invalid search source base"))?;
        url.path_segments_mut()
            .map_err(|_| failed("invalid search source path"))?
            .pop_if_empty()
            .push(title);
        results.push(json!({
            "title":title,
            "source_url":url.as_str(),
            "snippet":entry["snippet"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(MAX_ENTRY_TEXT)
                .collect::<String>()
        }));
    }
    Ok(json!({
        "provider":"English Wikipedia",
        "source_url":page["source_url"],
        "untrusted_remote_data":true,
        "results":results
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use spore_policy::ExecutionError;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> (String, String) {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4_096];
        loop {
            let read = stream.read(&mut chunk).await.unwrap();
            assert!(read > 0, "client closed before sending a request");
            buffer.extend_from_slice(&chunk[..read]);
            let Some(head_end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") else {
                assert!(
                    buffer.len() < 32_768,
                    "request headers exceed the fixture limit"
                );
                continue;
            };
            let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            let body_start = head_end + 4;
            while buffer.len() < body_start + length {
                let read = stream.read(&mut chunk).await.unwrap();
                assert!(read > 0, "client closed before sending the request body");
                buffer.extend_from_slice(&chunk[..read]);
            }
            return (
                head,
                String::from_utf8_lossy(&buffer[body_start..body_start + length]).to_string(),
            );
        }
    }

    async fn respond_http(
        stream: &mut tokio::net::TcpStream,
        status: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) {
        let mut response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        for (name, value) in headers {
            response.push_str(&format!("{name}: {value}\r\n"));
        }
        response.push_str("\r\n");
        response.push_str(body);
        stream.write_all(response.as_bytes()).await.unwrap();
    }

    fn local_client() -> Client {
        Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    struct Fixture {
        label: &'static str,
        outcome: Result<Value, &'static str>,
        calls: Arc<AtomicUsize>,
        stop: bool,
    }
    fn fixture(
        label: &'static str,
        outcome: Result<Value, &'static str>,
        calls: &Arc<AtomicUsize>,
        stop: bool,
    ) -> Fixture {
        Fixture {
            label,
            outcome,
            calls: calls.clone(),
            stop,
        }
    }
    #[async_trait]
    impl SearchProvider for Fixture {
        fn label(&self) -> &'static str {
            self.label
        }
        async fn search(&self, _query: &str) -> Result<Value, StageError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match &self.outcome {
                Ok(value) => Ok(value.clone()),
                Err(reason) if self.stop => {
                    Err(StageError::Stop(ExecutionError::Denied((*reason).into())))
                }
                Err(reason) => Err(StageError::Fallback((*reason).into())),
            }
        }
    }

    #[tokio::test]
    async fn first_success_stops_the_chain_and_keeps_failed_attempts() {
        let calls = Arc::new(AtomicUsize::new(0));
        let failed = Fixture {
            label: "first",
            outcome: Err("unavailable"),
            calls: calls.clone(),
            stop: false,
        };
        let success = Fixture {
            label: "second",
            outcome: Ok(json!({"provider":"second","untrusted_remote_data":true})),
            calls: calls.clone(),
            stop: false,
        };
        let unused = Fixture {
            label: "third",
            outcome: Ok(json!({"provider":"third"})),
            calls: calls.clone(),
            stop: false,
        };
        let providers: [&dyn SearchProvider; 3] = [&failed, &success, &unused];
        let result = run_chain(&providers, "query", &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(result["provider"], "second");
        assert_eq!(result["attempts"].as_array().unwrap().len(), 1);
        assert_eq!(result["attempts"][0]["provider"], "first");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn cancellation_stops_without_trying_the_next_provider() {
        let calls = Arc::new(AtomicUsize::new(0));
        let first = Fixture {
            label: "first",
            outcome: Err("unavailable"),
            calls: calls.clone(),
            stop: false,
        };
        let second = Fixture {
            label: "second",
            outcome: Ok(json!({})),
            calls: calls.clone(),
            stop: false,
        };
        let providers: [&dyn SearchProvider; 2] = [&first, &second];
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(matches!(
            run_chain(&providers, "query", &cancel).await,
            Err(ExecutionError::Cancelled)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn policy_denial_is_terminal_even_after_provider_failure() {
        let calls = Arc::new(AtomicUsize::new(0));
        let failed = Fixture {
            label: "first",
            outcome: Err("unavailable"),
            calls: calls.clone(),
            stop: false,
        };
        let denied = Fixture {
            label: "second",
            outcome: Err("approval required"),
            calls: calls.clone(),
            stop: true,
        };
        let unused = Fixture {
            label: "third",
            outcome: Ok(json!({})),
            calls: calls.clone(),
            stop: false,
        };
        let providers: [&dyn SearchProvider; 3] = [&failed, &denied, &unused];
        assert!(matches!(
            run_chain(&providers, "query", &CancellationToken::new()).await,
            Err(ExecutionError::Denied(_))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn recoverable_content_type_failure_falls_through_but_policy_and_cancel_stop() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut stream).await;
            respond_http(
                &mut stream,
                "200 OK",
                &[("Content-Type", "text/html")],
                "<html>hosted provider page</html>",
            )
            .await;
        });
        let endpoint = Url::parse(&format!("http://{address}/mcp")).unwrap();
        let error = post_mcp(
            &local_client(),
            &endpoint,
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
            &HeaderMap::new(),
            None,
            None,
            true,
            "fixture",
        )
        .await
        .unwrap_err();
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(&error, WebFailure::Recoverable(_)));
        assert!(matches!(
            classify(error, "fixture"),
            StageError::Fallback(reason) if reason.contains("unsupported remote content type")
        ));
        assert!(matches!(
            classify(
                WebFailure::Terminal(ExecutionError::Denied("policy".into())),
                "fixture"
            ),
            StageError::Stop(ExecutionError::Denied(_))
        ));
        assert!(matches!(
            classify(WebFailure::Terminal(ExecutionError::Cancelled), "fixture"),
            StageError::Stop(ExecutionError::Cancelled)
        ));
    }

    #[tokio::test]
    async fn all_failures_are_reported_in_order() {
        let calls = Arc::new(AtomicUsize::new(0));
        let first = Fixture {
            label: "first",
            outcome: Err("one"),
            calls: calls.clone(),
            stop: false,
        };
        let second = Fixture {
            label: "second",
            outcome: Err("two"),
            calls: calls.clone(),
            stop: false,
        };
        let providers: [&dyn SearchProvider; 2] = [&first, &second];
        let error = run_chain(&providers, "query", &CancellationToken::new())
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("first: one"));
        assert!(error.contains("second: two"));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn anonymous_hosted_providers_are_tried_in_order_and_can_fall_through() {
        let parallel_calls = Arc::new(AtomicUsize::new(0));
        let native_calls = Arc::new(AtomicUsize::new(0));
        let exa_calls = Arc::new(AtomicUsize::new(0));
        let wikipedia_calls = Arc::new(AtomicUsize::new(0));
        let parallel = fixture(
            "Parallel hosted MCP",
            Err("anonymous request unavailable"),
            &parallel_calls,
            false,
        );
        let native = fixture(
            "provider-native search",
            Err("provider-native search is unavailable"),
            &native_calls,
            false,
        );
        let exa = fixture(
            "Exa hosted MCP",
            Err("anonymous request unavailable"),
            &exa_calls,
            false,
        );
        let wikipedia = fixture(
            "English Wikipedia",
            Ok(json!({"provider":"English Wikipedia"})),
            &wikipedia_calls,
            false,
        );
        // No credentials are involved: every stage is present without a key.
        let providers = configured_chain(&parallel, &native, &exa, &wikipedia);
        assert_eq!(
            providers
                .iter()
                .map(|provider| provider.label())
                .collect::<Vec<_>>(),
            [
                "Parallel hosted MCP",
                "provider-native search",
                "Exa hosted MCP",
                "English Wikipedia"
            ]
        );
        let result = run_chain(&providers, "query", &CancellationToken::new())
            .await
            .unwrap();
        // Falling through to Wikipedia still calls Parallel first, then native,
        // then Exa, in the fixed order.
        assert_eq!(result["provider"], "English Wikipedia");
        assert_eq!(
            result["attempts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|attempt| attempt["provider"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "Parallel hosted MCP",
                "provider-native search",
                "Exa hosted MCP"
            ]
        );
        assert_eq!(parallel_calls.load(Ordering::SeqCst), 1);
        assert_eq!(native_calls.load(Ordering::SeqCst), 1);
        assert_eq!(exa_calls.load(Ordering::SeqCst), 1);
        assert_eq!(wikipedia_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn configured_hosted_providers_keep_the_fixed_order() {
        let calls = Arc::new(AtomicUsize::new(0));
        let parallel = fixture("Parallel hosted MCP", Err("unused"), &calls, false);
        let native = fixture("provider-native search", Err("unused"), &calls, false);
        let exa = fixture("Exa hosted MCP", Err("unused"), &calls, false);
        let wikipedia = fixture("English Wikipedia", Err("unused"), &calls, false);
        let providers = configured_chain(&parallel, &native, &exa, &wikipedia);
        assert_eq!(
            providers
                .iter()
                .map(|provider| provider.label())
                .collect::<Vec<_>>(),
            [
                "Parallel hosted MCP",
                "provider-native search",
                "Exa hosted MCP",
                "English Wikipedia"
            ]
        );
    }

    #[test]
    fn hosted_arguments_match_the_required_provider_schemas() {
        let exa = Hosted::Exa.arguments("rust");
        assert_eq!(exa["query"], "rust");
        assert_eq!(exa["objective"], "rust");
        let parallel = Hosted::Parallel.arguments("rust");
        assert_eq!(parallel["objective"], "rust");
        assert_eq!(parallel["search_queries"][0], "rust");
    }

    #[test]
    fn json_and_sse_fixtures_share_one_bounded_parser() {
        let result = parse_mcp_response(
            "application/json; charset=utf-8",
            r#"{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"ok"}]}}"#,
            2,
            "fixture",
        )
        .unwrap();
        assert_eq!(result["content"][0]["text"], "ok");
        let result = parse_mcp_response(
            "text/event-stream",
            "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-03-26\"}}\r\n\r\n",
            1,
            "fixture",
        )
        .unwrap();
        assert_eq!(result["protocolVersion"], "2025-03-26");
        assert!(
            parse_mcp_response(
                "application/json",
                r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"secret"}}"#,
                2,
                "fixture"
            )
            .unwrap_err()
            .to_string()
            .contains("-32000")
        );
    }

    #[test]
    fn jsonrpc_version_must_be_exactly_two_point_zero() {
        for body in [
            r#"{"id":2,"result":{"content":[]}}"#,
            r#"{"jsonrpc":"1.0","id":2,"result":{"content":[]}}"#,
            r#"{"jsonrpc":2.0,"id":2,"result":{"content":[]}}"#,
            r#"{"jsonrpc":"2.0.0","id":2,"result":{"content":[]}}"#,
        ] {
            assert!(
                parse_mcp_response("application/json", body, 2, "fixture").is_err(),
                "{body}"
            );
        }
    }

    #[test]
    fn non_boolean_is_error_is_rejected_instead_of_failing_open() {
        for is_error in [json!("false"), json!(0), json!(1), json!(null), json!([])] {
            let error = normalize_result(
                Hosted::Exa,
                json!({
                    "isError":is_error,
                    "content":[{"type":"text","text":"would otherwise pass"}]
                }),
                None,
            )
            .unwrap_err()
            .to_string();
            assert!(error.contains("non-boolean isError"), "{error}");
        }
        assert!(
            normalize_result(
                Hosted::Exa,
                json!({"isError":true,"content":[{"type":"text","text":"failed"}]}),
                None
            )
            .unwrap_err()
            .to_string()
            .contains("reported a search error")
        );
        assert!(
            normalize_result(
                Hosted::Exa,
                json!({"isError":false,"content":[{"type":"text","text":"ok"}]}),
                None
            )
            .is_ok()
        );
    }

    #[test]
    fn hosted_results_are_bounded_source_linked_and_untrusted() {
        let result = normalize_result(
            Hosted::Parallel,
            json!({
                "content":[{"type":"text","text":"summary ".repeat(2_000)}],
                "structuredContent":{"results":[
                    {"title":"Rust","url":"https://rust-lang.org/","excerpt":"language"},
                    {"title":"unsafe","url":"javascript:alert(1)","text":"never a link"}
                ]}
            }),
            None,
        )
        .unwrap();
        assert_eq!(result["provider"], "Parallel hosted MCP");
        assert_eq!(result["source_url"], PARALLEL_ENDPOINT);
        assert_eq!(result["untrusted_remote_data"], true);
        assert_eq!(result["truncated"], true);
        assert_eq!(result["results"][0]["source_url"], "https://rust-lang.org/");
        assert_eq!(result["results"][1]["source_url"], PARALLEL_ENDPOINT);
        assert!(result["text"].as_str().unwrap().chars().count() <= MAX_TEXT);
    }

    #[test]
    fn hosted_output_redacts_configured_credentials() {
        let secret = Secret::new("fixture-secret");
        let result = normalize_result(
            Hosted::Exa,
            json!({
                "content":[{"type":"text","text":"answer fixture-secret"}],
                "structuredContent":{"results":[{
                    "title":"fixture-secret",
                    "url":"https://example.com/?key=fixture-secret",
                    "snippet":"fixture-secret"
                }]}
            }),
            Some(&secret),
        )
        .unwrap();
        let rendered = result.to_string();
        assert!(!rendered.contains("fixture-secret"));
        assert_eq!(result["text"], "answer [REDACTED]");
        assert_eq!(result["results"][0]["title"], "[REDACTED]");
        assert_eq!(result["results"][0]["snippet"], "[REDACTED]");
        assert_eq!(result["results"][0]["source_url"], EXA_ENDPOINT);
    }

    #[test]
    fn empty_search_credentials_are_treated_as_absent() {
        for provider in ["Parallel", "Exa"] {
            for value in ["", " ", "\t", "\n", " \t\r\n "] {
                assert!(
                    parse_environment_key(provider, value).unwrap().is_none(),
                    "{provider} {value:?}"
                );
            }
        }
        // A non-empty invalid key still fails closed.
        assert!(parse_environment_key("Exa", " fixture-secret\n").is_err());
    }

    #[test]
    fn invalid_and_oversized_credentials_fail_closed_without_echoing_the_value() {
        let error = parse_environment_key("Parallel", " fixture-secret\n")
            .unwrap_err()
            .to_string();
        assert!(error.contains("Parallel search credential is invalid"));
        assert!(!error.contains("fixture-secret"));
        let secret = Secret::new("x".repeat(5_000));
        let error = Hosted::Parallel
            .authorization(&secret)
            .unwrap_err()
            .to_string();
        assert!(error.contains("search credential is too long"));
        assert!(!error.contains(secret.expose()));
    }

    #[tokio::test]
    async fn hosted_mcp_honors_initialize_session_notification_call_and_cleanup() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for step in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (head, body) = read_http_request(&mut stream).await;
                let lower = head.to_ascii_lowercase();
                assert!(lower.contains("authorization: bearer fixture-secret"));
                match step {
                    0 => {
                        let request: Value = serde_json::from_str(&body).unwrap();
                        assert_eq!(request["method"], "initialize");
                        assert!(lower.contains("accept: application/json, text/event-stream"));
                        assert!(!lower.contains("mcp-session-id:"));
                        let body = json!({
                            "jsonrpc":"2.0",
                            "id":1,
                            "result":{
                                "protocolVersion":"2025-03-26",
                                "capabilities":{},
                                "serverInfo":{"name":"fixture","version":"1"}
                            }
                        })
                        .to_string();
                        respond_http(
                            &mut stream,
                            "200 OK",
                            &[
                                ("Content-Type", "application/json"),
                                ("Mcp-Session-Id", "fixture-session"),
                            ],
                            &body,
                        )
                        .await;
                    }
                    1 => {
                        let request: Value = serde_json::from_str(&body).unwrap();
                        assert_eq!(request["method"], "notifications/initialized");
                        assert!(lower.contains("mcp-session-id: fixture-session"));
                        assert!(lower.contains("mcp-protocol-version: 2025-03-26"));
                        respond_http(&mut stream, "202 Accepted", &[], "").await;
                    }
                    2 => {
                        let request: Value = serde_json::from_str(&body).unwrap();
                        assert_eq!(request["method"], "tools/call");
                        assert_eq!(request["params"]["name"], "web_search");
                        assert_eq!(request["params"]["arguments"]["objective"], "rust");
                        assert_eq!(request["params"]["arguments"]["search_queries"][0], "rust");
                        assert!(lower.contains("mcp-session-id: fixture-session"));
                        assert!(lower.contains("mcp-protocol-version: 2025-03-26"));
                        respond_http(
                            &mut stream,
                            "200 OK",
                            &[
                                ("Content-Type", "text/event-stream"),
                                ("Mcp-Session-Id", "fixture-session"),
                            ],
                            "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"fixture result\"}]}}\r\n\r\n",
                        )
                        .await;
                    }
                    3 => {
                        assert!(head.starts_with("DELETE /mcp "), "{head}");
                        assert!(body.is_empty());
                        assert!(lower.contains("mcp-session-id: fixture-session"));
                        assert!(lower.contains("mcp-protocol-version: 2025-03-26"));
                        // Cleanup failure is ignored and cannot replace the search result.
                        respond_http(&mut stream, "500 Error", &[], "").await;
                    }
                    _ => unreachable!(),
                }
            }
        });
        let endpoint = Url::parse(&format!("http://{address}/mcp")).unwrap();
        let hosted = HostedMcp::new(Hosted::Parallel, Some(Secret::new("fixture-secret")));
        let result = hosted
            .mcp_search_with_client(&local_client(), &endpoint, "rust")
            .await
            .unwrap();
        assert_eq!(result["provider"], "Parallel hosted MCP");
        assert_eq!(result["text"], "fixture result");
        assert_eq!(result["results"][0]["snippet"], "fixture result");
        assert_eq!(result["results"][0]["source_url"], PARALLEL_ENDPOINT);
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn hosted_redirect_is_not_followed_and_does_not_echo_secret_or_location() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (head, _) = read_http_request(&mut stream).await;
            assert!(
                head.to_ascii_lowercase()
                    .contains("authorization: bearer fixture-secret")
            );
            respond_http(
                &mut stream,
                "302 Found",
                &[
                    ("Location", "https://redirect-target.invalid/leak"),
                    ("Content-Type", "text/plain"),
                ],
                "redirect body fixture-secret",
            )
            .await;
        });
        let endpoint = Url::parse(&format!("http://{address}/mcp")).unwrap();
        let mut headers = HeaderMap::new();
        let (name, value) = Hosted::Parallel
            .authorization(&Secret::new("fixture-secret"))
            .unwrap();
        headers.insert(name, value);
        let error = match post_mcp(
            &local_client(),
            &endpoint,
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            &headers,
            None,
            None,
            true,
            "fixture",
        )
        .await
        {
            Err(error) => error.to_string(),
            Ok(_) => panic!("a redirect response must not be accepted"),
        };
        assert!(error.contains("HTTP 302"));
        assert!(!error.contains("fixture-secret"));
        assert!(!error.contains("redirect-target.invalid"));
        assert!(!error.contains("redirect body"));
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn wikipedia_fixture_returns_article_sources_and_rejects_unknown_envelopes() {
        let result = wikipedia_results(json!({
            "source_url":"https://en.wikipedia.org/w/api.php",
            "truncated":false,
            "text":json!({"query":{"search":[{"title":"Rust language","snippet":"remote HTML"}]}}).to_string()
        }))
        .unwrap();
        assert_eq!(
            result["results"][0]["source_url"],
            "https://en.wikipedia.org/wiki/Rust%20language"
        );
        assert_eq!(result["untrusted_remote_data"], true);
        assert!(wikipedia_results(json!({"text":"{}"})).is_err());
    }

    #[test]
    fn credentials_use_service_specific_headers_without_debug_exposure() {
        let secret = Secret::new("fixture-secret");
        let (name, value) = Hosted::Parallel.authorization(&secret).unwrap();
        assert_eq!(name.as_str(), "authorization");
        assert_eq!(value.to_str().unwrap(), "Bearer fixture-secret");
        let (name, value) = Hosted::Exa.authorization(&secret).unwrap();
        assert_eq!(name.as_str(), "x-api-key");
        assert_eq!(value.to_str().unwrap(), "fixture-secret");
        assert!(!format!("{secret:?}").contains("fixture-secret"));
    }

    #[test]
    fn hosted_endpoints_pass_the_public_https_admission_check() {
        assert!(validate(PARALLEL_ENDPOINT).is_ok());
        assert!(validate(EXA_ENDPOINT).is_ok());
    }
}
