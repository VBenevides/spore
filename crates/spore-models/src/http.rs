//! Streaming adapters. Claude subscription compatibility follows the pinned Pi source.
mod errors;
#[cfg(test)]
mod idle_tests;
mod retry;

use crate::{
    ModelError, ModelEvent, ModelInfo, Provider, ReasoningEffort, ReasoningPlan, ReasoningStyle,
    Reply, Request, SPORE_REASONING_KEY, ToolArgumentDiagnostic, ToolCall, auth::Secret,
};
use async_trait::async_trait;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
    time::Duration,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const MAX_REASONING_BYTES: usize = 1_048_576;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(2 * 60);

/// Bound waits for headers and each body chunk, not the duration of active output.
async fn stream_read<T>(
    read: impl std::future::Future<Output = Result<T, ModelError>>,
    cancel: &CancellationToken,
) -> Result<T, ModelError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(ModelError::Cancelled),
        result = tokio::time::timeout(STREAM_IDLE_TIMEOUT, read) => {
            result.map_err(|_| ModelError::StreamIdleTimeout)?
        }
    }
}
/// Only response headers that help diagnose provider latency, retries, or
/// rate limiting. Authentication and cookie headers are never captured.
const DIAGNOSTIC_HEADERS: [&str; 14] = [
    "retry-after",
    "x-request-id",
    "request-id",
    "x-amzn-requestid",
    "cf-ray",
    "server-timing",
    "openai-processing-ms",
    "x-ratelimit-limit-requests",
    "x-ratelimit-remaining-requests",
    "x-ratelimit-reset-requests",
    "x-ratelimit-limit-tokens",
    "x-ratelimit-remaining-tokens",
    "x-ratelimit-reset-tokens",
    "date",
];

fn diagnostic_headers(headers: &reqwest::header::HeaderMap) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for name in DIAGNOSTIC_HEADERS {
        let Some(value) = headers.get(name).and_then(|value| value.to_str().ok()) else {
            continue;
        };
        out.insert(name.to_owned(), value.chars().take(512).collect());
    }
    out
}

/// One process-wide client so every provider request reuses the same connection
/// pool. Providers are reconstructed on each attempt; building a new client per
/// request would force a fresh TCP/TLS handshake and inflate provider latency.
fn http_client() -> Result<Client, ModelError> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| ModelError::Provider("HTTP client initialization failed".into()))?;
    let _ = CLIENT.set(client.clone());
    Ok(client)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[serde(rename = "open_ai", alias = "openai")]
    OpenAi,
    #[serde(rename = "openai-compatible")]
    OpenAiCompatible,
    Anthropic,
    Codex,
    Claude,
    #[serde(rename = "opencode")]
    OpenCode,
    #[serde(rename = "opencode-go", alias = "opencode_go")]
    OpenCodeGo,
    #[serde(rename = "commandcode", alias = "command_code")]
    CommandCode,
    /// The Command Code subscription route. It has its own credentials and billing.
    #[serde(rename = "commandcode-sub", alias = "commandcode_sub")]
    CommandCodeSub,
}
impl Kind {
    pub fn api_key_variable(self) -> &'static str {
        match self {
            Self::OpenCode => "OPENCODE_API_KEY",
            Self::OpenCodeGo => "OPENCODE_GO_API_KEY",
            Self::CommandCode => "COMMAND_CODE_API_KEY",
            Self::CommandCodeSub => "COMMAND_CODE_SUB_API_KEY",
            Self::OpenAiCompatible => "OPENAI_COMPATIBLE_API_KEY",
            Self::OpenAi | Self::Codex => "OPENAI_API_KEY",
            Self::Anthropic | Self::Claude => "ANTHROPIC_API_KEY",
        }
    }
    pub fn billing_label(self) -> &'static str {
        match self {
            Self::OpenCodeGo => "Go subscription (API key)",
            Self::Codex | Self::Claude | Self::CommandCodeSub => "subscription",
            _ => "API billing",
        }
    }
    pub fn credential_id(self) -> &'static str {
        match self {
            Self::OpenAi => "openai-api",
            Self::OpenAiCompatible => "openai-compatible",
            Self::Anthropic => "anthropic-api",
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::OpenCode => "opencode",
            Self::OpenCodeGo => "opencode-go",
            Self::CommandCode => "commandcode",
            Self::CommandCodeSub => "commandcode-sub",
        }
    }
    pub fn subscription(self) -> bool {
        matches!(self, Self::Codex | Self::Claude)
    }
    /// Wire and catalog name for this kind.
    pub fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::OpenAiCompatible => "openai-compatible",
            Self::Anthropic => "anthropic",
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::OpenCode => "opencode",
            Self::OpenCodeGo => "opencode-go",
            Self::CommandCode => "commandcode",
            Self::CommandCodeSub => "commandcode-sub",
        }
    }
    /// Both Command Code routes share one wire format and one endpoint.
    pub fn is_commandcode(self) -> bool {
        matches!(self, Self::CommandCode | Self::CommandCodeSub)
    }
    /// Only OpenCode Go has an OpenCode Console device-code login core.
    pub fn supports_device_login(self) -> bool {
        matches!(self, Self::OpenCodeGo)
    }
}

pub struct HttpProvider {
    kind: Kind,
    model: ModelInfo,
    token: Secret,
    endpoint: Url,
    account_id: Option<String>,
    org_id: Option<String>,
    client: Client,
    responses: bool,
    retries: usize,
    reasoning: Option<crate::ReasoningEffort>,
    plan: Option<ReasoningPlan>,
    replay_reasoning: bool,
    pi_compatibility: bool,
    cache_routing: std::sync::Arc<std::sync::OnceLock<String>>,
}
/// Provider endpoints are HTTPS, except loopback. Credentials and query parameters are refused.
pub(crate) fn check_endpoint(endpoint: &reqwest::Url) -> Result<(), ModelError> {
    let local = endpoint.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if endpoint.scheme() != "https" && !(endpoint.scheme() == "http" && local) {
        return Err(ModelError::Invalid(
            "provider endpoint requires HTTPS; HTTP is permitted only for explicit loopback endpoints"
                .into(),
        ));
    }
    if !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
    {
        return Err(ModelError::Invalid(
            "endpoint credentials and query parameters are not allowed".into(),
        ));
    }
    Ok(())
}
/// Whether this kind, model, and optional endpoint select the OpenAI Responses
/// wire format. Kept in one place so capability wrappers match the real route.
pub(crate) fn uses_responses(kind: Kind, model: &str, endpoint: Option<&str>) -> bool {
    let metadata = crate::catalog::limits(kind, model);
    let explicit_path = endpoint
        .and_then(|url| Url::parse(url).ok())
        .map(|url| url.path().trim_end_matches('/').to_owned());
    let explicit_chat = explicit_path
        .as_deref()
        .is_some_and(|path| path.ends_with("/chat/completions"));
    let explicit_responses = explicit_path
        .as_deref()
        .is_some_and(|path| path.ends_with("/responses"));
    kind == Kind::Codex
        || (kind == Kind::OpenAi
            && !explicit_chat
            && (explicit_responses
                || metadata.is_some_and(|model| model.api == "openai-responses")))
}
/// Image capability for one computed route.
pub(crate) fn route_supports_images(kind: Kind, responses: bool) -> bool {
    match kind {
        Kind::OpenAi | Kind::OpenAiCompatible | Kind::OpenCode | Kind::OpenCodeGo => !responses,
        Kind::Anthropic | Kind::Claude => true,
        Kind::Codex => true,
        Kind::CommandCode | Kind::CommandCodeSub => true,
    }
}
impl HttpProvider {
    pub fn new(
        kind: Kind,
        model: &str,
        token: Secret,
        endpoint: Option<&str>,
        account_id: Option<String>,
    ) -> Result<Self, ModelError> {
        let catalog_model = crate::catalog::find(kind, model);
        let metadata = crate::catalog::limits(kind, model);
        let explicit_responses = endpoint
            .and_then(|url| Url::parse(url).ok())
            .is_some_and(|url| url.path().trim_end_matches('/').ends_with("/responses"));
        let responses = uses_responses(kind, model, endpoint);
        let default = match kind {
            Kind::OpenAi if responses => "https://api.openai.com/v1/responses",
            Kind::OpenAi => "https://api.openai.com/v1/chat/completions",
            Kind::OpenAiCompatible => endpoint.ok_or_else(|| {
                ModelError::Invalid("OpenAI-compatible endpoint is required".into())
            })?,
            Kind::Anthropic | Kind::Claude => "https://api.anthropic.com/v1/messages",
            Kind::Codex => "https://chatgpt.com/backend-api/codex/responses",
            Kind::OpenCode => "https://opencode.ai/inference/openai/v1/chat/completions",
            Kind::OpenCodeGo => "https://opencode.ai/inference/go/openai/v1/chat/completions",
            Kind::CommandCode => "https://api.commandcode.ai/provider/v1/chat/completions",
            Kind::CommandCodeSub => "https://api.commandcode.ai/v1/generate",
        };
        let mut endpoint = Url::parse(endpoint.unwrap_or(default))
            .map_err(|_| ModelError::Invalid("invalid provider endpoint".into()))?;
        if kind == Kind::OpenAiCompatible {
            let path = endpoint.path().trim_end_matches('/');
            if !path.ends_with("/chat/completions") {
                let prefix = if path.is_empty() { "/v1" } else { path };
                endpoint.set_path(&format!("{prefix}/chat/completions"));
            }
        }
        let local = endpoint.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
        if endpoint.scheme() != "https" && !(endpoint.scheme() == "http" && local) {
            return Err(ModelError::Invalid("provider endpoint requires HTTPS; HTTP is permitted only for explicit loopback endpoints".into()));
        }
        check_endpoint(&endpoint)?;
        if matches!(kind, Kind::OpenCode | Kind::OpenCodeGo)
            && (explicit_responses || endpoint.path().ends_with("/messages"))
        {
            return Err(ModelError::Invalid(
                "OpenCode routes use Chat Completions, not Responses or Messages".into(),
            ));
        }
        if !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
        {
            return Err(ModelError::Invalid(
                "endpoint credentials and query parameters are not allowed".into(),
            ));
        }
        let client = http_client()?;
        Ok(Self {
            kind,
            model: ModelInfo {
                id: model.into(),
                context_tokens: metadata.map_or(128_000, |model| model.context_tokens),
                output_tokens: metadata.map_or(4096, |model| model.output_tokens),
                tools: true,
            },
            token,
            endpoint,
            account_id,
            org_id: None,
            client,
            responses,
            retries: 0,
            reasoning: None,
            plan: catalog_model
                .and_then(|model| ReasoningPlan::from_catalog(kind, model, responses)),
            replay_reasoning: true,
            pi_compatibility: false,
            cache_routing: Default::default(),
        })
    }
    pub fn reasoning_levels(&self) -> &[crate::ReasoningEffort] {
        self.plan
            .as_ref()
            .map_or(&[][..], |plan| plan.supported.as_slice())
    }
    /// Select Pi Chat Completions formatting without changing the provider route.
    /// Messages, Responses and Generate retain their required protocol adapters.
    /// All routes share endpoint checks, SSE validation and cancellation.
    pub fn with_pi_compatibility(mut self) -> Result<Self, ModelError> {
        self.pi_compatibility = true;
        Ok(self)
    }
    /// Replace the catalog plan with a live discovery plan.
    pub fn with_reasoning_plan(mut self, plan: Option<ReasoningPlan>) -> Self {
        self.plan = plan;
        self
    }
    /// Replay prior assistant reasoning to routes that expose it on the wire.
    pub fn with_reasoning_replay(mut self, enabled: bool) -> Self {
        self.replay_reasoning = enabled;
        self
    }
    pub fn with_reasoning(
        mut self,
        reasoning: Option<crate::ReasoningEffort>,
    ) -> Result<Self, ModelError> {
        match reasoning {
            None => self.reasoning = None,
            Some(effort) => {
                let supported = self
                    .plan
                    .as_ref()
                    .is_some_and(|plan| plan.supported.contains(&effort));
                if !supported {
                    let supported = self
                        .plan
                        .as_ref()
                        .map_or_else(String::new, ReasoningPlan::supported_text);
                    return Err(ModelError::Invalid(format!(
                        "reasoning effort {} is unsupported for this model; supported: {supported}",
                        crate::reasoning::name(effort)
                    )));
                }
                self.reasoning = Some(effort);
            }
        }
        Ok(self)
    }
    /// Run this provider without model reasoning, whatever level the route was
    /// configured with. Compaction summaries use it: a thinking budget can
    /// consume the summary output and return no text. The user-selectable
    /// level stays unchanged.
    pub fn without_reasoning(mut self) -> Self {
        self.reasoning = Some(crate::ReasoningEffort::None);
        self
    }
    pub fn with_retries(mut self, retries: usize) -> Result<Self, ModelError> {
        if retries > 2 {
            return Err(ModelError::Invalid(
                "provider retries must be between 0 and 2".into(),
            ));
        }
        self.retries = retries;
        Ok(self)
    }
    /// Organization identity for providers that route by organization.
    pub fn with_org_id(mut self, org_id: Option<String>) -> Self {
        self.org_id = org_id;
        self
    }
    pub fn with_limits(
        mut self,
        context_tokens: usize,
        output_tokens: usize,
    ) -> Result<Self, ModelError> {
        if output_tokens == 0 || context_tokens <= output_tokens {
            return Err(ModelError::Invalid("invalid model limits".into()));
        }
        self.model.context_tokens = context_tokens;
        self.model.output_tokens = output_tokens;
        Ok(self)
    }
    /// Routes that carry image parts. Codex Responses supports `input_image`
    /// items, and the catalog source lists image input for codex models. The
    /// other responses routes do not.
    pub fn supports_images(&self) -> bool {
        route_supports_images(self.kind, self.responses)
    }
    /// Apply one SSE data payload to the accumulator and forward its events.
    async fn handle_data(
        &self,
        data: &str,
        request: &Request,
        state: &mut Accumulator,
        events: &mpsc::Sender<ModelEvent>,
        cancel: &CancellationToken,
    ) -> Result<(), ModelError> {
        if data == "[DONE]" {
            // OpenAI-compatible streams terminate with this sentinel. Some
            // gateways omit the final chunk that carries `finish_reason`, so
            // the sentinel is the terminal event, not decoration.
            state.finished = true;
            return Ok(());
        }
        let value: Value = serde_json::from_str(data)
            .map_err(|_| ModelError::Provider("malformed SSE JSON".into()))?;
        let kind = if self.responses {
            Kind::Codex
        } else {
            self.kind
        };
        let update = state.accept(kind, &value, request)?;
        if !update.reasoning.is_empty() && state.reply.reasoning.len() < MAX_REASONING_BYTES {
            let remaining = MAX_REASONING_BYTES - state.reply.reasoning.len();
            let mut text = update.reasoning;
            truncate_utf8(&mut text, remaining);
            state.reply.reasoning.push_str(&text);
            emit(events, cancel, ModelEvent::ReasoningDelta(text)).await?;
        }
        if !update.text.is_empty() {
            state.reply.text.push_str(&update.text);
            emit(events, cancel, ModelEvent::TextDelta(update.text)).await?;
        }
        for tool in update.tools {
            emit(events, cancel, ModelEvent::ToolCallReady(tool)).await?;
        }
        Ok(())
    }
    /// API-key routes use Chat Completions by default; explicit native endpoints
    /// and the separate subscription identity keep the Generate protocol.
    fn uses_commandcode_generate(&self) -> bool {
        self.kind.is_commandcode()
            && (self.kind == Kind::CommandCodeSub
                || !self
                    .endpoint
                    .path()
                    .trim_end_matches('/')
                    .ends_with("/chat/completions"))
    }
    pub fn payload(&self, request: &Request) -> Result<Value, ModelError> {
        request.check_images()?;
        if request.has_images() && !self.supports_images() {
            return Err(ModelError::Invalid(
                "the selected route does not accept image input; select a route that supports images"
                    .into(),
            ));
        }
        if request
            .messages
            .iter()
            .any(|message| !message.images.is_empty() && message.tool_call_id.is_some())
        {
            return Err(ModelError::Invalid(
                "images are not permitted on tool-result messages".into(),
            ));
        }
        if self.pi_compatibility
            && !self.responses
            && !matches!(self.kind, Kind::Anthropic | Kind::Claude)
            && !self.uses_commandcode_generate()
        {
            if request.messages.iter().any(|m| {
                m.provider_data.as_ref().is_some_and(|d| {
                    !d.is_null()
                        && !d.as_object().is_some_and(|o| {
                            o.iter()
                                .all(|(k, v)| k == SPORE_REASONING_KEY && v.is_string())
                        })
                })
            }) {
                return Err(ModelError::Invalid(
                    "spore-slim Chat Completions cannot replay opaque provider metadata.".into(),
                ));
            }
            return Ok(self.pi_chat_payload(request));
        }
        match self.kind {
            Kind::CommandCode if !self.uses_commandcode_generate() => {
                Ok(self.chat_payload(request))
            }
            Kind::CommandCode | Kind::CommandCodeSub => Ok(self.commandcode_payload(request)),
            Kind::OpenAi | Kind::OpenAiCompatible | Kind::OpenCode | Kind::OpenCodeGo
                if !self.responses =>
            {
                Ok(self.chat_payload(request))
            }
            Kind::Anthropic | Kind::Claude => Ok(self.anthropic_payload(request)),
            Kind::Codex
            | Kind::OpenAi
            | Kind::OpenAiCompatible
            | Kind::OpenCode
            | Kind::OpenCodeGo => self.responses_payload(request),
        }
    }
    fn chat_message(&self, message: &crate::Message) -> Value {
        let mut item = json!({"role":message.role,"content":message.text});
        if !message.images.is_empty() {
            let mut parts = vec![];
            if !message.text.is_empty() {
                parts.push(json!({"type":"text","text":message.text}));
            }
            for image in &message.images {
                parts.push(json!({"type":"image_url","image_url":{"url":format!("data:{};base64,{}", image.media_type, image.data)}}));
            }
            item["content"] = json!(parts);
        }
        if let Some(id) = &message.tool_call_id {
            item["tool_call_id"] = json!(id);
        }
        if !message.tool_calls.is_empty() {
            item["tool_calls"] = json!(message.tool_calls.iter().map(|call| json!({"id":call.id,"type":"function","function":{"name":call.name,"arguments":call.arguments.to_string()}})).collect::<Vec<_>>());
        }
        if let Some(reasoning) = self.replayed_reasoning(message) {
            item["reasoning_content"] = json!(reasoning);
        }
        item
    }
    fn replayed_reasoning<'a>(&self, message: &'a crate::Message) -> Option<&'a str> {
        let deepseek = self
            .plan
            .as_ref()
            .is_some_and(|plan| plan.style == ReasoningStyle::DeepSeek);
        let commandcode_chat = self.kind == Kind::CommandCode && !self.uses_commandcode_generate();
        if message.role != "assistant" || !self.replay_reasoning || !(deepseek || commandcode_chat)
        {
            return None;
        }
        message.provider_data.as_ref()?[SPORE_REASONING_KEY].as_str()
    }
    fn chat_payload(&self, request: &Request) -> Value {
        let mut messages = vec![json!({"role":"system","content":request.system})];
        messages.extend(
            request
                .messages
                .iter()
                .map(|message| self.chat_message(message)),
        );
        let tools = request
            .tools
            .iter()
            .map(|tool| {
                json!({"type":"function","function":{"name":tool.name,"description":tool.description,"parameters":tool.parameters}})
            })
            .collect::<Vec<_>>();
        let mut body = json!({
            "model": self.model.id,
            "messages": messages,
            "stream": true
        });
        if self.kind == Kind::OpenAi {
            body["prompt_cache_key"] = json!(self.cache_routing_key(request));
            body["max_completion_tokens"] = json!(request.max_output_tokens);
            body["stream_options"] = json!({"include_usage": true});
            body["tools"] = json!(tools);
        } else {
            // OpenCode routes are pinned Pi-compatible Chat Completions.
            body["max_tokens"] = json!(request.max_output_tokens);
            if !tools.is_empty() {
                body["tools"] = json!(tools);
            }
        }
        if self.kind == Kind::CommandCode {
            body["stream_options"] = json!({"include_usage": true});
        }
        self.chat_reasoning(&mut body);
        body
    }
    fn pi_chat_payload(&self, request: &Request) -> Value {
        let mut body = self.chat_payload(request);
        let map = body.as_object_mut().expect("chat payload");
        map.remove("prompt_cache_key");
        // Keep OpenCode's accepted max_tokens spelling. Existing Pi-compatible
        // API-key routes retain the pinned max_completion_tokens contract.
        if !matches!(self.kind, Kind::OpenCode | Kind::OpenCodeGo) {
            map.remove("max_tokens");
            map.insert(
                "max_completion_tokens".into(),
                json!(request.max_output_tokens),
            );
        }
        map.insert("stream_options".into(), json!({"include_usage":true}));
        map.insert("store".into(), json!(false));
        if request.tools.is_empty() {
            map.remove("tools");
        }
        let messages = map
            .get_mut("messages")
            .and_then(Value::as_array_mut)
            .expect("chat messages");
        if self.kind == Kind::OpenAi {
            messages[0]["role"] = json!("developer");
        }
        for (item, message) in messages.iter_mut().skip(1).zip(&request.messages) {
            if message.role == "user" && message.images.is_empty() {
                item["content"] = json!([{"type":"text","text":message.text}]);
            }
            if message.role == "assistant" {
                if message.text.is_empty() {
                    item["content"] = Value::Null;
                }
                if self.replay_reasoning
                    && let Some(reasoning) = message
                        .provider_data
                        .as_ref()
                        .and_then(|d| d[SPORE_REASONING_KEY].as_str())
                {
                    item["reasoning_content"] = json!(reasoning);
                }
            }
        }
        body
    }
    fn chat_reasoning(&self, body: &mut Value) {
        let (Some(plan), Some(effort)) = (self.plan.as_ref(), self.reasoning) else {
            return;
        };
        match plan.style {
            ReasoningStyle::Chat => {
                if plan.supports_reasoning_effort
                    && let Some(value) = plan.wire(effort)
                {
                    body["reasoning_effort"] = json!(value);
                }
            }
            ReasoningStyle::DeepSeek if effort == ReasoningEffort::None => {
                if !plan.off_omitted() {
                    body["thinking"] = json!({"type":"disabled"});
                }
            }
            ReasoningStyle::DeepSeek => {
                body["thinking"] = json!({"type":"enabled"});
                if plan.supports_reasoning_effort
                    && let Some(value) = plan.wire(effort)
                {
                    body["reasoning_effort"] = json!(value);
                }
            }
            _ => {}
        }
    }
    fn commandcode_messages(&self, request: &Request) -> Vec<Value> {
        let mut tool_names: BTreeMap<String, String> = BTreeMap::new();
        let mut messages = Vec::new();
        for message in &request.messages {
            match message.role.as_str() {
                "assistant" => {
                    let mut content = Vec::new();
                    if let Some(reasoning) = message
                        .provider_data
                        .as_ref()
                        .and_then(|data| data[crate::SPORE_REASONING_KEY].as_str())
                        .filter(|reasoning| !reasoning.is_empty())
                    {
                        content.push(json!({"type":"reasoning","text":reasoning}));
                    }
                    if !message.text.is_empty() {
                        content.push(json!({"type":"text","text":message.text}));
                    }
                    for call in &message.tool_calls {
                        tool_names.insert(call.id.clone(), call.name.clone());
                        content.push(json!({
                            "type":"tool-call",
                            "toolCallId":call.id,
                            "toolName":call.name,
                            "input":call.arguments
                        }));
                    }
                    messages.push(json!({"role":"assistant","content":content}));
                }
                "tool" => {
                    let id = message.tool_call_id.clone().unwrap_or_default();
                    let name = tool_names
                        .get(&id)
                        .cloned()
                        .unwrap_or_else(|| "unknown".into());
                    messages.push(json!({
                        "role":"tool",
                        "content":[{
                            "type":"tool-result",
                            "toolCallId":id,
                            "toolName":name,
                            "output":{"type":"text","value":message.text}
                        }]
                    }));
                }
                _ => {
                    let mut content = Vec::new();
                    if !message.text.is_empty() || message.images.is_empty() {
                        content.push(json!({"type":"text","text":message.text}));
                    }
                    for image in &message.images {
                        content.push(json!({
                            "type":"image",
                            "image":format!("data:{};base64,{}", image.media_type, image.data),
                            "mimeType":image.media_type
                        }));
                    }
                    messages.push(json!({"role":"user","content":content}));
                }
            }
        }
        messages
    }
    fn commandcode_payload(&self, request: &Request) -> Value {
        let tools = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "name":tool.name,
                    "description":tool.description,
                    "input_schema":tool.parameters
                })
            })
            .collect::<Vec<_>>();
        let mut params = json!({
            "model":self.model.id,
            "messages":self.commandcode_messages(request),
            "tools":tools,
            "system":request.system,
            "max_tokens":request.max_output_tokens,
            "stream":true
        });
        if let (Some(plan), Some(effort)) = (self.plan.as_ref(), self.reasoning)
            && let Some(value) = plan.wire(effort)
        {
            params["reasoning_effort"] = json!(value);
        }
        json!({
            "config":{
                "workingDir":"",
                "date":"",
                "environment":std::env::consts::OS,
                "structure":[],
                "isGitRepo":false,
                "currentBranch":"",
                "mainBranch":"",
                "gitStatus":"",
                "recentCommits":[]
            },
            "memory":null,
            "taste":null,
            "skills":null,
            "permissionMode":"standard",
            "params":params
        })
    }
    async fn commandcode_stream(
        &self,
        mut response: reqwest::Response,
        events: &mpsc::Sender<ModelEvent>,
        cancel: &CancellationToken,
    ) -> Result<Reply, ModelError> {
        let mut buffer = Vec::new();
        let mut line_start = 0usize;
        let mut scanned = 0usize;
        let mut reply = Reply::default();
        let mut finished = false;
        let mut malformed_tool = false;
        let mut saw_output = false;
        let mut total = 0usize;
        let mut first_response = true;
        loop {
            let chunk = stream_read(
                async {
                    response
                        .chunk()
                        .await
                        .map_err(|source| ModelError::Transport {
                            message: if source.is_timeout() {
                                "request deadline exceeded"
                            } else {
                                "stream transport failed"
                            },
                            source,
                        })
                },
                cancel,
            )
            .await?;
            let chunk = match chunk {
                Some(chunk) => chunk,
                None if buffer.len() == line_start => break,
                None => {
                    buffer.push(b'\n');
                    tokio_util::bytes::Bytes::new()
                }
            };
            if first_response {
                first_response = false;
                emit(events, cancel, ModelEvent::FirstResponse).await?;
            }
            total = total.saturating_add(chunk.len());
            if total > 16 * 1024 * 1024 {
                return Err(ModelError::Provider("stream exceeds 16 MiB".into()));
            }
            buffer.extend_from_slice(&chunk);
            while let Some(relative) = buffer[scanned..].iter().position(|byte| *byte == b'\n') {
                let offset = scanned + relative;
                let started = line_start;
                line_start = offset + 1;
                scanned = line_start;
                let line = std::str::from_utf8(&buffer[started..=offset])
                    .map_err(|_| ModelError::Provider("invalid UTF-8 stream".into()))?
                    .trim();
                if line.is_empty() {
                    continue;
                }
                if line.len() > 1_048_576 {
                    return Err(ModelError::Provider("stream event exceeds 1 MiB".into()));
                }
                let Ok(value) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                match value["type"].as_str().unwrap_or_default() {
                    "text-delta" => {
                        let text = value["text"].as_str().unwrap_or_default();
                        if !text.is_empty() {
                            saw_output = true;
                            reply.text.push_str(text);
                            emit(events, cancel, ModelEvent::TextDelta(text.to_owned())).await?;
                        }
                    }
                    "reasoning-delta" => {
                        let text = value["text"].as_str().unwrap_or_default();
                        if !text.is_empty() {
                            saw_output = true;
                            if reply.reasoning.len() < MAX_REASONING_BYTES {
                                let remaining = MAX_REASONING_BYTES - reply.reasoning.len();
                                let mut text = text.to_owned();
                                truncate_utf8(&mut text, remaining);
                                reply.reasoning.push_str(&text);
                                emit(events, cancel, ModelEvent::ReasoningDelta(text)).await?;
                            }
                        }
                    }
                    "tool-call" => {
                        let id = value["toolCallId"].as_str().unwrap_or_default();
                        let name = value["toolName"].as_str().unwrap_or_default();
                        if id.is_empty() || name.is_empty() {
                            continue;
                        }
                        let raw = value
                            .get("input")
                            .or_else(|| value.get("args"))
                            .cloned()
                            .unwrap_or(Value::Null);
                        let arguments = match raw {
                            Value::Null => json!({}),
                            Value::String(text) if text.trim().is_empty() => json!({}),
                            Value::String(text) => match serde_json::from_str(&text) {
                                Ok(arguments) => arguments,
                                Err(_) => {
                                    // Read the terminal reason before classifying a cut-off call.
                                    malformed_tool = true;
                                    saw_output = true;
                                    continue;
                                }
                            },
                            other => other,
                        };
                        let call = ToolCall {
                            id: id.into(),
                            name: name.into(),
                            arguments,
                        };
                        saw_output = true;
                        emit(events, cancel, ModelEvent::ToolCallReady(call.clone())).await?;
                        reply.tool_calls.push(call);
                    }
                    "finish" => {
                        finished = true;
                        let usage = &value["totalUsage"];
                        let input = usage["inputTokens"].as_u64().unwrap_or(0);
                        let cache_read = usage["inputTokenDetails"]["cacheReadTokens"]
                            .as_u64()
                            .unwrap_or(0);
                        let cache_write = usage["inputTokenDetails"]["cacheWriteTokens"]
                            .as_u64()
                            .unwrap_or(0);
                        reply.usage.input_tokens =
                            input.saturating_sub(cache_read).saturating_sub(cache_write);
                        reply.usage.output_tokens = usage["outputTokens"].as_u64().unwrap_or(0);
                        reply.usage.cache_read_tokens = cache_read;
                        reply.usage.cache_write_tokens = cache_write;
                        let reason = value["rawFinishReason"]
                            .as_str()
                            .or_else(|| value["finishReason"].as_str())
                            .unwrap_or("end_turn");
                        reply.truncated = matches!(
                            reason.to_ascii_lowercase().as_str(),
                            "length" | "max_tokens"
                        );
                        reply.stop_reason = match reason.to_ascii_lowercase().as_str() {
                            "tool-calls" | "tool_calls" | "tool_use" => "tool_calls".into(),
                            "length" | "max_tokens" => "max_tokens".into(),
                            "refusal" => "refusal".into(),
                            _ => "stop".into(),
                        };
                    }
                    "error" => return Err(commandcode_stream_error(&value, saw_output)),
                    "abort" => return Err(ModelError::Cancelled),
                    _ => {}
                }
            }
            if line_start > 0 {
                buffer.drain(..line_start);
                scanned -= line_start;
                line_start = 0;
            }
        }
        if !finished {
            return Err(ModelError::Provider(
                "stream ended without a terminal event".into(),
            ));
        }
        if malformed_tool {
            return Err(truncated_tool_call_error(
                ModelError::IncompleteToolCall(None),
                reply.truncated,
            ));
        }
        Ok(reply)
    }
    fn anthropic_message(&self, message: &crate::Message) -> Value {
        let mut content = vec![];
        if let Some(id) = &message.tool_call_id {
            content.push(json!({"type":"tool_result","tool_use_id":id,"content":message.text,"is_error":message.is_error}));
        } else {
            for image in &message.images {
                content.push(json!({"type":"image","source":{"type":"base64","media_type":image.media_type,"data":image.data}}));
            }
            if !message.text.is_empty() {
                content.push(json!({"type":"text","text":message.text}));
            }
            for call in &message.tool_calls {
                content.push(json!({"type":"tool_use","id":call.id,"name":self.tool_name(&call.name),"input":call.arguments}));
            }
        }
        let role = if message.role == "assistant" {
            "assistant"
        } else {
            "user"
        };
        json!({"role":role,"content":content})
    }
    fn anthropic_payload(&self, request: &Request) -> Value {
        let mut system = vec![];
        if self.kind == Kind::Claude {
            system.push(json!({"type":"text","text":"You are Claude Code, Anthropic's official CLI for Claude."}));
        }
        system.push(json!({"type":"text","text":request.system}));
        // Explicit breakpoints work on both API-key and subscription
        // routes. The system breakpoint also covers the preceding tools.
        if !request.system.is_empty() {
            system.last_mut().expect("system block")["cache_control"] = json!({"type":"ephemeral"});
        }
        let mut messages = request
            .messages
            .iter()
            .map(|message| self.anthropic_message(message))
            .collect::<Vec<_>>();
        if let Some(block) = messages
            .last_mut()
            .and_then(|message| message["content"].as_array_mut())
            .and_then(|content| content.last_mut())
        {
            block["cache_control"] = json!({"type":"ephemeral"});
        }
        let mut body = json!({"model":self.model.id,"system":system,"messages":messages,"max_tokens":request.max_output_tokens,"stream":true,"tools":request.tools.iter().map(|tool| json!({"name":self.tool_name(&tool.name),"description":tool.description,"input_schema":tool.parameters})).collect::<Vec<_>>()});
        self.anthropic_reasoning(&mut body, request);
        body
    }
    fn anthropic_reasoning(&self, body: &mut Value, request: &Request) {
        let (Some(plan), Some(effort)) = (self.plan.as_ref(), self.reasoning) else {
            return;
        };
        let style = plan.style;
        if !matches!(
            style,
            ReasoningStyle::AnthropicAdaptive | ReasoningStyle::AnthropicBudget
        ) {
            return;
        }
        if effort == ReasoningEffort::None {
            if !plan.off_omitted() {
                body["thinking"] = json!({"type":"disabled"});
            }
        } else if style == ReasoningStyle::AnthropicAdaptive {
            body["thinking"] = json!({"type":"adaptive","display":"summarized"});
            if let Some(value) = plan.wire(effort) {
                body["output_config"] = json!({"effort":value});
            }
        } else {
            let (budget, adjusted) = self.thinking_budget(effort, request.max_output_tokens);
            body["thinking"] =
                json!({"type":"enabled","budget_tokens":budget,"display":"summarized"});
            body["max_tokens"] = json!(adjusted);
        }
    }
    /// Thinking budget and the output limit that must cover it.
    fn thinking_budget(&self, effort: ReasoningEffort, max_output: usize) -> (usize, usize) {
        let mut budget = match effort {
            ReasoningEffort::Minimal | ReasoningEffort::None => 1024,
            ReasoningEffort::Low => 2048,
            ReasoningEffort::Medium => 8192,
            ReasoningEffort::High | ReasoningEffort::XHigh | ReasoningEffort::Max => 16384,
        };
        let adjusted = max_output
            .saturating_add(budget)
            .min(self.model.output_tokens);
        if adjusted <= budget {
            budget = budget.min(adjusted.saturating_sub(1024));
        }
        if budget == 0 {
            budget = 1024;
        }
        (budget, adjusted)
    }
    /// Provider items replayed for an assistant message, when they match this route.
    fn replay_items<'a>(&self, message: &'a crate::Message) -> Option<&'a Vec<Value>> {
        if message.role != "assistant" {
            return None;
        }
        match message.provider_data.as_ref()? {
            Value::Array(items) if self.kind == Kind::Codex => Some(items),
            data if data["provider"] == json!(self.kind) && data["model"] == self.model.id => {
                data["items"].as_array()
            }
            _ => None,
        }
    }
    fn responses_message(
        message: &crate::Message,
        input: &mut Vec<Value>,
    ) -> Result<(), ModelError> {
        if let Some(id) = &message.tool_call_id {
            input.push(json!({"type":"function_call_output","call_id":id,"output":message.text}));
            return Ok(());
        }
        if !message.images.is_empty() {
            if message.role != "user" {
                return Err(ModelError::Invalid(
                    "images are only permitted on user messages".into(),
                ));
            }
            let mut content = vec![];
            if !message.text.is_empty() {
                content.push(json!({"type":"input_text","text":message.text}));
            }
            for image in &message.images {
                content.push(json!({"type":"input_image","image_url":format!("data:{};base64,{}", image.media_type, image.data)}));
            }
            input.push(json!({"role":message.role,"content":content}));
        } else if !message.text.is_empty() {
            let kind = if message.role == "assistant" {
                "output_text"
            } else {
                "input_text"
            };
            input.push(json!({"role":message.role,"content":[{"type":kind,"text":message.text}]}));
        }
        for call in &message.tool_calls {
            input.push(json!({"type":"function_call","call_id":call.id,"name":call.name,"arguments":call.arguments.to_string()}));
        }
        Ok(())
    }
    fn responses_payload(&self, request: &Request) -> Result<Value, ModelError> {
        let mut input = vec![];
        for message in &request.messages {
            if let Some(items) = self.replay_items(message) {
                input.extend(items.clone());
                continue;
            }
            Self::responses_message(message, &mut input)?;
        }
        let mut body = json!({"model":self.model.id,"instructions":request.system,"input":input,"store":false,"stream":true,"include":["reasoning.encrypted_content"],"tools":request.tools.iter().map(|tool|json!({"type":"function","name":tool.name,"description":tool.description,"parameters":tool.parameters,"strict":false})).collect::<Vec<_>>()});
        if matches!(self.kind, Kind::OpenAi | Kind::Codex) {
            body["prompt_cache_key"] = json!(self.cache_routing_key(request));
        }
        if self.kind == Kind::OpenAi {
            body["max_output_tokens"] = json!(request.max_output_tokens);
        }
        if let (Some(plan), Some(effort)) = (self.plan.as_ref(), self.reasoning)
            && let Some(value) = plan.wire(effort)
        {
            body["reasoning"] = json!({"effort":value});
        }
        Ok(body)
    }
    /// Subscription headers for one codex request. The backend caches prompt
    /// prefixes per `session_id`, so a stable value keeps later turns of the same
    /// conversation from paying for the whole prompt again.
    fn codex_headers(&self, account: &str, request: &Request) -> [(&'static str, String); 4] {
        [
            ("chatgpt-account-id", account.to_owned()),
            ("OpenAI-Beta", "responses=experimental".into()),
            ("originator", "pi".into()),
            ("session_id", self.cache_routing_key(request).to_owned()),
        ]
    }
    /// Pin GPT cache routing before context pruning or checkpoints can change
    /// the leading messages. Subscription requests share this cell even though
    /// their authenticated HTTP provider is rebuilt for each request.
    pub(crate) fn with_cache_routing(
        mut self,
        routing: std::sync::Arc<std::sync::OnceLock<String>>,
    ) -> Self {
        self.cache_routing = routing;
        self
    }
    fn cache_routing_key(&self, request: &Request) -> &str {
        self.cache_routing.get_or_init(|| self.session_id(request))
    }
    /// Initial routing identity for one conversation. Never secret-derived.
    fn session_id(&self, request: &Request) -> String {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut update = |bytes: &[u8]| {
            for byte in bytes {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            hash ^= 0;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        };
        update(self.model.id.as_bytes());
        for message in request.messages.iter().take(2) {
            update(message.text.as_bytes());
        }
        format!("spore-{hash:016x}")
    }
    /// Add the credential and the headers that each route needs.
    fn authorize(
        &self,
        outgoing: reqwest::RequestBuilder,
        request: &Request,
    ) -> Result<reqwest::RequestBuilder, ModelError> {
        Ok(match self.kind {
            Kind::CommandCode | Kind::CommandCodeSub => outgoing
                .bearer_auth(self.token.expose())
                .header("user-agent", "spore")
                .header("x-command-code-version", COMMANDCODE_CLIENT_VERSION),
            Kind::OpenAiCompatible if self.token.expose().is_empty() => outgoing,
            Kind::OpenAi | Kind::OpenAiCompatible | Kind::OpenCode => {
                outgoing.bearer_auth(self.token.expose())
            }
            Kind::OpenCodeGo => {
                let mut outgoing = outgoing
                    .bearer_auth(self.token.expose())
                    .header("x-opencode-client", "spore")
                    .header("x-opencode-session", self.session_id(request));
                if let Some(org_id) = self.org_id.as_deref().filter(|id| safe_header_value(id)) {
                    outgoing = outgoing.header("x-org-id", org_id);
                }
                outgoing
            }
            Kind::Codex => {
                let id = self.account_id.as_ref().ok_or_else(|| {
                    ModelError::Invalid("Codex subscription needs an account id".into())
                })?;
                let mut outgoing = outgoing.bearer_auth(self.token.expose());
                for (name, value) in self.codex_headers(id, request) {
                    outgoing = outgoing.header(name, value);
                }
                outgoing
            }
            Kind::Anthropic => outgoing
                .header("x-api-key", self.token.expose())
                .header("anthropic-version", "2023-06-01"),
            Kind::Claude => outgoing
                .bearer_auth(self.token.expose())
                .header("anthropic-version", "2023-06-01")
                .header("anthropic-beta", "claude-code-20250219,oauth-2025-04-20")
                .header("user-agent", "claude-cli/2.1.322 (external, cli)")
                .header("x-app", "cli")
                .header("anthropic-dangerous-direct-browser-access", "true"),
        })
    }
    fn tool_name(&self, name: &str) -> String {
        if self.kind == Kind::Claude {
            match name {
                "read" => "Read",
                "write" => "Write",
                "edit" => "Edit",
                "bash" => "Bash",
                _ => name,
            }
            .into()
        } else {
            name.into()
        }
    }
}

#[async_trait]
impl Provider for HttpProvider {
    fn model(&self) -> ModelInfo {
        self.model.clone()
    }
    fn supports_images(&self) -> bool {
        HttpProvider::supports_images(self)
    }
    async fn stream(
        &self,
        request: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        request.check_budget(&self.model)?;
        let payload = self.payload(&request)?;
        let outgoing = self
            .client
            .post(self.endpoint.clone())
            .header(
                "accept",
                if self.uses_commandcode_generate() {
                    "application/json, text/event-stream"
                } else {
                    "text/event-stream"
                },
            )
            .json(&payload);
        let outgoing = self.authorize(outgoing, &request)?;
        let outgoing = outgoing.build().map_err(|source| ModelError::Transport {
            message: "request construction failed",
            source,
        })?;
        tokio::select! { _ = cancel.cancelled() => return Err(ModelError::Cancelled), result = events.send(ModelEvent::RequestSent) => result.map_err(|_| ModelError::Cancelled)? }
        let (response, retries) = stream_read(
            retry::send(&self.client, outgoing, self.retries, &cancel, &events),
            &cancel,
        )
        .await?;
        let status = response.status().as_u16();
        let headers = diagnostic_headers(response.headers());
        tokio::select! { _ = cancel.cancelled() => return Err(ModelError::Cancelled), result = events.send(ModelEvent::ResponseHeaders { status, retries, headers }) => result.map_err(|_| ModelError::Cancelled)? }
        if !response.status().is_success() {
            return Err(retry::rejection(
                errors::rejection(self.kind, response, cancel).await,
                retries,
            ));
        }
        let mut response = response;
        if self.uses_commandcode_generate() {
            return self.commandcode_stream(response, &events, &cancel).await;
        }
        let mut decoder = Decoder::default();
        let mut state = Accumulator::default();
        let mut total = 0usize;
        let mut first_response = true;
        loop {
            let chunk = stream_read(
                async {
                    response
                        .chunk()
                        .await
                        .map_err(|source| ModelError::Transport {
                            message: if source.is_timeout() {
                                "request deadline exceeded"
                            } else {
                                "stream transport failed"
                            },
                            source,
                        })
                },
                &cancel,
            )
            .await?;
            let Some(chunk) = chunk else {
                break;
            };
            if first_response {
                first_response = false;
                emit(&events, &cancel, ModelEvent::FirstResponse).await?;
            }
            total = total.saturating_add(chunk.len());
            if total > 16 * 1024 * 1024 {
                return Err(ModelError::Provider("stream exceeds 16 MiB".into()));
            }
            for data in decoder.push(&chunk)? {
                self.handle_data(&data, &request, &mut state, &events, &cancel)
                    .await?;
            }
        }
        if !state.finished {
            return Err(ModelError::Provider(
                "stream ended without a terminal event".into(),
            ));
        }
        for (_, partial) in state.tools {
            state.reply.tool_calls.push(tool_call(&partial, &request)?);
        }
        if self.kind == Kind::OpenAi
            && self.responses
            && let Some(items) = state.reply.provider_data.take()
        {
            state.reply.provider_data =
                Some(json!({"provider":self.kind,"model":self.model.id,"items":items}));
        }
        Ok(state.reply)
    }
}

/// Send one event unless the request is cancelled or the receiver is gone.
async fn emit(
    events: &mpsc::Sender<ModelEvent>,
    cancel: &CancellationToken,
    event: ModelEvent,
) -> Result<(), ModelError> {
    tokio::select! {
        _ = cancel.cancelled() => Err(ModelError::Cancelled),
        result = events.send(event) => result.map_err(|_| ModelError::Cancelled),
    }
}

fn truncate_utf8(text: &mut String, max_bytes: usize) {
    if text.len() > max_bytes {
        let mut end = max_bytes;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

#[derive(Default)]
struct Decoder {
    buffer: Vec<u8>,
    /// Bytes of the unfinished line already checked for a newline.
    scanned: usize,
    data: Vec<String>,
    data_bytes: usize,
}
impl Decoder {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>, ModelError> {
        self.buffer.extend_from_slice(bytes);
        let mut events = vec![];
        let mut consumed = 0;
        let mut scan = self.scanned;
        while let Some(offset) = self.buffer[scan..].iter().position(|b| *b == b'\n') {
            let end = scan + offset;
            let line = std::str::from_utf8(&self.buffer[consumed..end])
                .map_err(|_| ModelError::Provider("invalid UTF-8 stream".into()))?
                .trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push(self.data.join("\n"));
                    self.data.clear();
                    self.data_bytes = 0;
                }
            } else if let Some(data) = line.strip_prefix("data:") {
                self.data_bytes = self.data_bytes.saturating_add(data.len()).saturating_add(1);
                if self.data_bytes > 1_048_576 {
                    return Err(ModelError::Provider("SSE event exceeds 1 MiB".into()));
                }
                self.data
                    .push(data.strip_prefix(' ').unwrap_or(data).to_owned());
            }
            consumed = end + 1;
            scan = consumed;
        }
        // Compact once per chunk, not once per line. The remaining bytes have
        // already been scanned, including a partial UTF-8 character.
        self.buffer.drain(..consumed);
        self.scanned = self.buffer.len();
        if self.buffer.len().saturating_add(self.data_bytes) > 1_048_576 {
            return Err(ModelError::Provider("SSE event exceeds 1 MiB".into()));
        }
        Ok(events)
    }
}
#[cfg(test)]
mod stream_tests {
    use super::*;

    #[test]
    fn reasoning_truncation_preserves_utf8_at_every_byte_boundary() {
        for input in ["ASCII", "éé", "界界", "🦀🦀", "aé界🦀z"] {
            for limit in 0..=input.len() + 1 {
                let mut text = input.to_owned();
                truncate_utf8(&mut text, limit);
                assert!(text.len() <= limit);
                assert!(input.starts_with(&text));
                let expected_end = (0..=limit.min(input.len()))
                    .rev()
                    .find(|&end| input.is_char_boundary(end))
                    .unwrap();
                assert_eq!(text, input[..expected_end]);
            }
        }
        let mut text = "a".repeat(MAX_REASONING_BYTES - 1) + "é";
        truncate_utf8(&mut text, MAX_REASONING_BYTES);
        assert_eq!(text.len(), MAX_REASONING_BYTES - 1);
    }

    #[test]
    fn decoder_is_independent_of_chunk_boundaries() {
        let input = "data: é界🦀\r\ndata: second\r\n\r\n: comment\ndata: next\n\ndata: [DONE]\n\n";
        for size in [1, 2, 3, 16, 1024, 65536] {
            let mut decoder = Decoder::default();
            let mut events = Vec::new();
            for chunk in input.as_bytes().chunks(size) {
                events.extend(decoder.push(chunk).unwrap());
            }
            assert_eq!(events, ["é界🦀\nsecond", "next", "[DONE]"]);
            assert!(decoder.buffer.is_empty());
        }
    }

    #[test]
    fn decoder_handles_fragmented_long_lines_and_many_short_lines() {
        let payload = "x".repeat(65536);
        let input = format!("data: {payload}\n\n");
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        for byte in input.as_bytes() {
            events.extend(decoder.push(std::slice::from_ref(byte)).unwrap());
        }
        assert_eq!(events, [payload]);
        let events = decoder
            .push("data: short\n\n".repeat(4096).as_bytes())
            .unwrap();
        assert_eq!(events.len(), 4096);
        assert!(events.iter().all(|event| event == "short"));
    }

    #[test]
    fn decoder_keeps_utf8_and_size_rejections() {
        assert!(Decoder::default().push(b"data: \xff\n\n").is_err());
        let mut decoder = Decoder::default();
        assert!(decoder.push(&vec![b'x'; 1_048_576]).is_ok());
        assert!(decoder.push(b"x").is_err());
        let mut decoder = Decoder::default();
        let line = format!("data: {}\n", "x".repeat(600_000));
        assert!(decoder.push(line.as_bytes()).is_ok());
        assert!(decoder.push(line.as_bytes()).is_err());
    }
}

#[derive(Clone, Default)]
struct PartialTool {
    id: String,
    name: String,
    arguments: String,
    diagnostic: ToolArgumentDiagnostic,
}
#[derive(Debug, Default)]
struct Update {
    text: String,
    reasoning: String,
    tools: Vec<ToolCall>,
}
#[derive(Default)]
struct Accumulator {
    reply: Reply,
    tools: BTreeMap<usize, PartialTool>,
    /// Responses can mark a function call complete before the terminal
    /// response. Keep those streamed partials separate so the final Reply is
    /// still built exactly from the terminal output.
    response_tools: BTreeMap<usize, PartialTool>,
    emitted: BTreeSet<(String, String, String)>,
    finished: bool,
}
impl Accumulator {
    fn accept(
        &mut self,
        kind: Kind,
        value: &Value,
        request: &Request,
    ) -> Result<Update, ModelError> {
        if value.get("error").is_some() || value["type"] == "error" {
            return Err(errors::payload_rejection(value));
        }
        let mut update = Update::default();
        match kind {
            Kind::OpenAi
            | Kind::OpenAiCompatible
            | Kind::OpenCode
            | Kind::OpenCodeGo
            | Kind::CommandCode
            | Kind::CommandCodeSub => self.accept_chat(value, request, &mut update)?,
            Kind::Anthropic | Kind::Claude => self.accept_anthropic(value, request, &mut update)?,
            Kind::Codex => self.accept_responses(value, request, &mut update)?,
        }
        Ok(update)
    }
    fn accept_chat(
        &mut self,
        value: &Value,
        request: &Request,
        update: &mut Update,
    ) -> Result<(), ModelError> {
        let choice = &value["choices"][0];
        if let Some(delta) = choice["delta"]["content"].as_str() {
            update.text.push_str(delta);
        }
        if let Some(reasoning) = choice["delta"]["reasoning_content"]
            .as_str()
            .or_else(|| choice["delta"]["reasoning"].as_str())
            .or_else(|| choice["delta"]["thinking"].as_str())
        {
            update.reasoning.push_str(reasoning);
        }
        for call in choice["delta"]["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let index = call["index"].as_u64();
            let tool = self.tools.entry(index.unwrap_or(0) as usize).or_default();
            tool.diagnostic.chat_fragments += 1;
            tool.diagnostic.unindexed_fragments += usize::from(index.is_none());
            if let Some(id) = call["id"].as_str() {
                tool.diagnostic.id_fields += 1;
                tool.id.push_str(id);
            }
            if let Some(name) = call["function"]["name"].as_str() {
                tool.diagnostic.name_fields += 1;
                tool.name.push_str(name);
            }
            if let Some(arguments) = call["function"]["arguments"].as_str() {
                tool.diagnostic.argument_fragments += 1;
                tool.arguments.push_str(arguments);
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finished = true;
            self.reply.truncated = matches!(reason, "length" | "max_tokens");
            self.reply.stop_reason = reason.into();
            self.finish_tools(request, update)?;
        }
        if let Some(usage) = value.get("usage") {
            // OpenAI counts cached prompt tokens inside `prompt_tokens`, while
            // Anthropic reports them beside the uncached input. Store only the
            // uncached remainder so one convention holds across providers: the
            // prompt total is input + cache read + cache write.
            let cached = usage["prompt_tokens_details"]["cached_tokens"]
                .as_u64()
                .unwrap_or_else(|| number(usage, "prompt_cache_hit_tokens"));
            self.reply.usage.input_tokens = number(usage, "prompt_tokens").saturating_sub(cached);
            self.reply.usage.output_tokens = number(usage, "completion_tokens");
            self.reply.usage.cache_read_tokens = cached;
        }
        Ok(())
    }
    /// Emit every streamed tool call at the end of a message.
    fn finish_tools(&mut self, request: &Request, update: &mut Update) -> Result<(), ModelError> {
        let truncated = self.reply.truncated;
        let indices = self.tools.keys().copied().collect::<Vec<_>>();
        for index in indices {
            let ready = self
                .ready_tool(index, request, false, true)
                .map_err(|error| truncated_tool_call_error(error, truncated))?;
            update.tools.extend(ready);
        }
        Ok(())
    }
    fn accept_anthropic(
        &mut self,
        value: &Value,
        request: &Request,
        update: &mut Update,
    ) -> Result<(), ModelError> {
        let index = value["index"].as_u64().unwrap_or(0) as usize;
        match value["type"].as_str().unwrap_or("") {
            "message_start" => {
                let usage = &value["message"]["usage"];
                self.reply.usage.input_tokens = number(usage, "input_tokens");
                self.reply.usage.cache_read_tokens = number(usage, "cache_read_input_tokens");
                self.reply.usage.cache_write_tokens = number(usage, "cache_creation_input_tokens");
            }
            "content_block_start" => {
                self.anthropic_block_start(index, &value["content_block"], update)
            }
            "content_block_delta" => self.anthropic_block_delta(index, &value["delta"], update),
            "content_block_stop" => {
                let ready = self.ready_tool(index, request, false, true)?;
                update.tools.extend(ready);
            }
            "message_delta" => {
                self.reply.usage.output_tokens = number(&value["usage"], "output_tokens");
                let reason = value["delta"]["stop_reason"].as_str().unwrap_or_default();
                self.reply.truncated = reason == "max_tokens";
                self.reply.stop_reason = reason.into();
            }
            "message_stop" => {
                self.finished = true;
                self.finish_tools(request, update)?;
            }
            _ => {}
        }
        Ok(())
    }
    fn anthropic_block_start(&mut self, index: usize, block: &Value, update: &mut Update) {
        if block["type"] == "tool_use" {
            let has_input = block["input"]
                .as_object()
                .is_some_and(|map| !map.is_empty());
            let initial = if has_input {
                block["input"].to_string()
            } else {
                String::new()
            };
            self.tools.insert(
                index,
                PartialTool {
                    id: block["id"].as_str().unwrap_or_default().into(),
                    name: block["name"].as_str().unwrap_or_default().into(),
                    arguments: initial,
                    ..Default::default()
                },
            );
        }
        if let Some(initial) = block["text"].as_str() {
            update.text.push_str(initial);
        }
    }
    fn anthropic_block_delta(&mut self, index: usize, delta: &Value, update: &mut Update) {
        if let Some(text) = delta["text"].as_str() {
            update.text.push_str(text);
        }
        if delta["type"].as_str() == Some("thinking_delta")
            && let Some(thinking) = delta["thinking"].as_str()
        {
            update.reasoning.push_str(thinking);
        }
        if let Some(args) = delta["partial_json"].as_str() {
            self.tools
                .entry(index)
                .or_default()
                .arguments
                .push_str(args);
        }
    }
    fn accept_responses(
        &mut self,
        value: &Value,
        request: &Request,
        update: &mut Update,
    ) -> Result<(), ModelError> {
        let index = value["output_index"].as_u64().unwrap_or(0) as usize;
        match value["type"].as_str().unwrap_or("") {
            "response.output_text.delta" => update
                .text
                .push_str(value["delta"].as_str().unwrap_or_default()),
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => update
                .reasoning
                .push_str(value["delta"].as_str().unwrap_or_default()),
            "response.output_item.added" => {
                self.merge_function_item(index, &value["item"], false);
            }
            "response.function_call_arguments.delta" => self
                .response_tools
                .entry(index)
                .or_default()
                .arguments
                .push_str(value["delta"].as_str().unwrap_or_default()),
            "response.function_call_arguments.done" => {
                let tool = self.response_tools.entry(index).or_default();
                if let Some(arguments) = value["arguments"].as_str() {
                    tool.arguments = arguments.into();
                }
                let ready = self.ready_tool(index, request, true, false)?;
                update.tools.extend(ready);
            }
            "response.output_item.done" => {
                if self.merge_function_item(index, &value["item"], true) {
                    let ready = self.ready_tool(index, request, true, false)?;
                    update.tools.extend(ready);
                }
            }
            "response.completed" | "response.done" | "response.incomplete" => {
                self.responses_terminal(value, request, update)?;
            }
            "response.failed" => {
                return Err(ModelError::Provider(
                    "Responses request failed or is incomplete".into(),
                ));
            }
            _ => {}
        }
        Ok(())
    }
    /// Merge a streamed `function_call` item into its partial tool. `done` items
    /// keep earlier arguments when the final item carries none. Returns whether
    /// the item was a function call.
    fn merge_function_item(&mut self, index: usize, item: &Value, done: bool) -> bool {
        if item["type"] != "function_call" {
            return false;
        }
        let tool = self.response_tools.entry(index).or_default();
        let id = [&item["call_id"], &item["id"]]
            .into_iter()
            .filter_map(|id| id.as_str())
            .find(|id| !id.is_empty());
        if let Some(id) = id {
            tool.id = id.into();
        }
        if let Some(name) = item["name"].as_str().filter(|name| !name.is_empty()) {
            tool.name = name.into();
        }
        if let Some(arguments) = item["arguments"].as_str()
            && (!done || !arguments.is_empty() || tool.arguments.is_empty())
        {
            tool.arguments = arguments.into();
        }
        true
    }
    fn responses_terminal(
        &mut self,
        value: &Value,
        request: &Request,
        update: &mut Update,
    ) -> Result<(), ModelError> {
        let event = value["type"].as_str().unwrap_or_default();
        let response = &value["response"];
        let default_status = if event == "response.incomplete" {
            "incomplete"
        } else {
            "completed"
        };
        let status = response["status"].as_str().unwrap_or(default_status);
        let incomplete = status == "incomplete" || event == "response.incomplete";
        let incomplete_reason = response["incomplete_details"]["reason"].as_str();
        if !incomplete && status != "completed" {
            return Err(ModelError::Provider(
                "Responses terminal response is not complete".into(),
            ));
        }
        // Only an output-token stop is safe to continue. Other incomplete
        // reasons, such as content filtering, remain terminal errors.
        if incomplete && !matches!(incomplete_reason, None | Some("max_output_tokens")) {
            return Err(ModelError::Provider(
                "Responses request failed or is incomplete".into(),
            ));
        }
        self.finished = true;
        self.reply.truncated = incomplete;
        self.reply.stop_reason = if incomplete {
            incomplete_reason.unwrap_or("incomplete").into()
        } else {
            "stop".into()
        };
        // Cached tokens arrive inside `input_tokens` here as well.
        let cached = number(&response["usage"]["input_tokens_details"], "cached_tokens");
        self.reply.usage.input_tokens =
            number(&response["usage"], "input_tokens").saturating_sub(cached);
        self.reply.usage.output_tokens = number(&response["usage"], "output_tokens");
        self.reply.usage.cache_read_tokens = cached;
        self.reply.provider_data = response.get("output").cloned();
        if let Some(items) = response["output"].as_array() {
            self.responses_output(items, request, update)?;
        }
        Ok(())
    }
    fn responses_output(
        &mut self,
        items: &[Value],
        request: &Request,
        update: &mut Update,
    ) -> Result<(), ModelError> {
        let final_text: Vec<_> = items
            .iter()
            .filter(|item| item["type"] == "message")
            .flat_map(|item| item["content"].as_array().into_iter().flatten())
            .filter(|block| block["type"] == "output_text")
            .filter_map(|block| block["text"].as_str())
            .collect();
        if !final_text.is_empty() {
            self.reply.text = final_text.join("");
        }
        let mut completed = vec![];
        for (index, item) in items.iter().enumerate() {
            if item["type"] != "function_call" {
                continue;
            }
            let text = |key: &str| item[key].as_str().unwrap_or_default().to_owned();
            self.tools.insert(
                index,
                PartialTool {
                    id: text("call_id"),
                    name: text("name"),
                    arguments: text("arguments"),
                    ..Default::default()
                },
            );
            completed.push(index);
        }
        for index in completed {
            let ready = self.ready_tool(index, request, false, false)?;
            update.tools.extend(ready);
        }
        Ok(())
    }

    /// Build a ready tool call at most once. Responses events are opportunistic:
    /// malformed early data is ignored until the terminal response either
    /// supplies valid arguments or reports the same error.
    fn ready_tool(
        &mut self,
        index: usize,
        request: &Request,
        responses: bool,
        strict: bool,
    ) -> Result<Option<ToolCall>, ModelError> {
        let partial = if responses {
            self.response_tools.get(&index)
        } else {
            self.tools.get(&index)
        };
        let Some(partial) = partial else {
            return Ok(None);
        };
        if partial.id.is_empty() || partial.name.is_empty() {
            return Ok(None);
        }
        let call = match tool_call(partial, request) {
            Ok(call) => call,
            Err(_) if !strict => return Ok(None),
            Err(error) => return Err(error),
        };
        let key = (
            call.id.clone(),
            call.name.clone(),
            call.arguments.to_string(),
        );
        Ok(self.emitted.insert(key).then_some(call))
    }
}
const TRUNCATED_TOOL_CALL: &str = concat!(
    "model output was truncated while generating a tool call; the tool was not executed. ",
    "Retry with smaller content or split the write/edit into smaller calls."
);
fn truncated_tool_call_error(error: ModelError, truncated: bool) -> ModelError {
    if truncated {
        ModelError::Provider(TRUNCATED_TOOL_CALL.into())
    } else {
        error
    }
}
fn tool_call(partial: &PartialTool, request: &Request) -> Result<ToolCall, ModelError> {
    let arguments = if partial.arguments.is_empty() {
        json!({})
    } else {
        serde_json::from_str(&partial.arguments).map_err(|error| {
            let mut diagnostic = partial.diagnostic.clone();
            diagnostic.argument_bytes = partial.arguments.len();
            diagnostic.json_line = error.line();
            diagnostic.json_column = error.column();
            diagnostic.json_eof = error.is_eof();
            diagnostic.json_syntax = error.is_syntax();
            // Count complete leading JSON values only on failure. This can
            // distinguish concatenated calls from an unfinished single value,
            // without storing their contents or changing strict validation.
            diagnostic.complete_json_values =
                serde_json::Deserializer::from_str(&partial.arguments)
                    .into_iter::<serde::de::IgnoredAny>()
                    .map_while(Result::ok)
                    .count();
            ModelError::IncompleteToolCall(Some(diagnostic))
        })?
    };
    let name = request
        .tools
        .iter()
        .find(|tool| tool.name.eq_ignore_ascii_case(&partial.name))
        .map_or(partial.name.clone(), |tool| tool.name.clone());
    Ok(ToolCall {
        id: partial.id.clone(),
        name,
        arguments,
    })
}
fn number(value: &Value, key: &str) -> u64 {
    value[key].as_u64().unwrap_or(0)
}

fn commandcode_stream_error(value: &Value, saw_output: bool) -> ModelError {
    let error = &value["error"];
    let (status, message) = if let Some(text) = error.as_str() {
        let parsed: Option<Value> = serde_json::from_str(text).ok();
        let status = parsed
            .as_ref()
            .and_then(|parsed| {
                parsed["status"]
                    .as_u64()
                    .or_else(|| parsed["error"]["status"].as_u64())
            })
            .and_then(|status| u16::try_from(status).ok());
        (status, text.to_owned())
    } else {
        let status = error["statusCode"]
            .as_u64()
            .or_else(|| error["status"].as_u64())
            .and_then(|status| u16::try_from(status).ok());
        (
            status,
            error["message"].as_str().unwrap_or_default().to_owned(),
        )
    };
    let lower = message.to_ascii_lowercase();
    let context = status == Some(413)
        || (lower.contains("context")
            && (lower.contains("limit")
                || lower.contains("too large")
                || lower.contains("exceeded")));
    if context {
        return ModelError::ContextLimit;
    }
    let quota = matches!(status, Some(402 | 429))
        || [
            "premium_credits_exhausted",
            "model_not_in_plan",
            "insufficient credits",
            "insufficient_quota",
            "quota_exceeded",
            "usage_limit_reached",
            "billing_hard_limit",
        ]
        .iter()
        .any(|marker| lower.contains(marker));
    if quota && !saw_output {
        return ModelError::Quota;
    }
    if let Some(status) = status {
        return ModelError::ProviderRejected {
            status,
            message: "Command Code emitted an error event; payload not logged".into(),
            retry_after: None,
        };
    }
    ModelError::Provider("Command Code emitted an error event; payload not logged".into())
}

/// Client version that Command Code requires. The API answers 403
/// `upgrade_required` to a request without it, with a minimum of 0.18.10.
const COMMANDCODE_CLIENT_VERSION: &str = "1.96.2";

fn safe_header_value(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && value.bytes().all(|byte| byte.is_ascii_graphic())
}

#[cfg(test)]
mod tests;
