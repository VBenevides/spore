//! Provider-neutral model contracts and adapters.

pub mod auth;
pub mod catalog;
pub mod discovery;
pub mod http;
pub mod oauth;
pub mod quota;
pub mod reasoning;
pub mod remote;
pub mod render;
pub mod scripted;

pub use quota::{AccountQuota, QuotaClient, QuotaError, QuotaWindow};
pub use reasoning::{ReasoningPlan, ReasoningStyle};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Admission failure raised when the route has no API key for the request.
pub const NO_API_KEY: &str = "API key is not configured";
/// Admission failure raised when the route holds credentials of the wrong kind.
pub const SUBSCRIPTION_ROUTE: &str =
    "route holds subscription credentials; select the intended route";
/// Admission failure raised when a route cannot list the models it serves.
pub const NO_MODEL_LIST: &str = "subscription route does not publish a model list";

/// Longest single cause text kept in a diagnostic record.
const DIAGNOSTIC_TEXT_CHARS: usize = 240;
/// Deepest error source chain kept in a diagnostic record.
const DIAGNOSTIC_CHAIN_DEPTH: usize = 6;

fn bounded(text: &str) -> String {
    text.chars().take(DIAGNOSTIC_TEXT_CHARS).collect()
}

impl ModelError {
    /// Structured, secret-free description for the session journal. It keeps the
    /// error class, HTTP status, retry hint, and transport cause chain. Request
    /// URLs, credentials, and provider response bodies never appear here.
    pub fn diagnostic(&self) -> Value {
        use serde_json::json;
        match self {
            Self::ProviderRejected {
                status,
                message,
                retry_after,
            } => json!({
                "kind":"provider_rejected",
                "http_status":status,
                "message":bounded(message),
                "retry_after_ms":retry_after.map(|delay| delay.as_millis() as u64),
            }),
            Self::Transport { message, source } => {
                let url = source.url().map(|url| url.as_str().to_owned());
                let scrub = |text: String| match &url {
                    Some(url) => bounded(&text.replace(url.as_str(), "[url]")),
                    None => bounded(&text),
                };
                let mut chain = Vec::new();
                let mut next = std::error::Error::source(source);
                while let Some(cause) = next {
                    if chain.len() == DIAGNOSTIC_CHAIN_DEPTH {
                        break;
                    }
                    chain.push(scrub(cause.to_string()));
                    next = cause.source();
                }
                json!({
                    "kind":"transport",
                    "message":message,
                    "detail":scrub(source.to_string()),
                    "causes":chain,
                    "is_timeout":source.is_timeout(),
                    "is_connect":source.is_connect(),
                    "is_request":source.is_request(),
                    "is_body":source.is_body(),
                    "is_decode":source.is_decode(),
                    "is_builder":source.is_builder(),
                    "http_status":source.status().map(|status| status.as_u16()),
                })
            }
            Self::RetryExhausted { attempts, source } => json!({
                "kind":"retry_exhausted",
                "attempts":attempts,
                "source":source.diagnostic(),
            }),
            Self::Invalid(message) => json!({"kind":"invalid","message":bounded(message)}),
            Self::Provider(message) => json!({"kind":"provider","message":bounded(message)}),
            Self::IncompleteToolCall(details) => {
                let mut diagnostic = json!({"kind":"incomplete_tool_call"});
                if let Some(details) = details {
                    diagnostic["tool_arguments"] = json!(details);
                }
                diagnostic
            }
            Self::StreamIdleTimeout => json!({"kind":"stream_idle_timeout"}),
            Self::CredentialStoreBusy => json!({"kind":"credential_store_busy"}),
            Self::EmptyReply => json!({"kind":"empty_reply"}),
            Self::Cancelled => json!({"kind":"cancelled"}),
            Self::Quota => json!({"kind":"quota"}),
            Self::ContextLimit => json!({"kind":"context_limit"}),
            Self::Io(error) => json!({"kind":"io","io_kind":format!("{:?}", error.kind())}),
        }
    }
}

/// Numeric-only tool-argument framing evidence. Never retains argument text,
/// tool names, call IDs, or serde's provider-controlled error message.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ToolArgumentDiagnostic {
    pub argument_bytes: usize,
    pub json_line: usize,
    pub json_column: usize,
    pub json_eof: bool,
    pub json_syntax: bool,
    pub complete_json_values: usize,
    pub chat_fragments: usize,
    pub unindexed_fragments: usize,
    pub id_fields: usize,
    pub name_fields: usize,
    pub argument_fragments: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("invalid model request: {0}")]
    Invalid(String),
    #[error("provider failed: {0}")]
    Provider(String),
    /// Malformed tool arguments require explicit correction feedback, not an
    /// unchanged replay. Never include provider-controlled arguments here.
    #[error(
        "provider sent invalid or incomplete JSON tool arguments. No tools from this response were executed"
    )]
    IncompleteToolCall(Option<ToolArgumentDiagnostic>),
    /// Safe classification retained separately from the display diagnostic.
    #[error("provider failed: {message}")]
    ProviderRejected {
        status: u16,
        message: String,
        retry_after: Option<std::time::Duration>,
    },
    #[error("provider failed: transport error: {message}")]
    Transport {
        message: &'static str,
        #[source]
        source: reqwest::Error,
    },
    /// No response headers or body chunk arrived within the streaming idle limit.
    #[error("provider stream idle timeout: no response data for 2 minutes")]
    StreamIdleTimeout,
    #[error("provider recovery stopped after {attempts} attempts: {source}")]
    RetryExhausted {
        attempts: usize,
        #[source]
        source: Box<ModelError>,
    },
    #[error("credential store is busy; retry the request")]
    CredentialStoreBusy,
    #[error("provider returned no final answer or tool calls")]
    EmptyReply,
    #[error("operation cancelled")]
    Cancelled,
    /// A typed pre-stream condition. Only this error permits an account rotation.
    #[error("provider quota is exhausted for this account route")]
    Quota,
    /// The provider rejected the request because the model context window is full.
    /// This carries no provider-controlled text.
    #[error("model context limit exceeded")]
    ContextLimit,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl ModelError {
    /// Only failed provider work is replayed. Local validation, cancellation,
    /// authentication, quota, and context recovery are not generic retries.
    /// Credential lock contention and empty final replies are transient failures.
    /// An exhausted transport budget must not acquire another nested budget.
    pub fn can_retry(&self) -> bool {
        match self {
            Self::Provider(_)
            | Self::Transport { .. }
            | Self::Io(_)
            | Self::StreamIdleTimeout
            | Self::CredentialStoreBusy
            | Self::EmptyReply
            | Self::IncompleteToolCall(_) => true,
            Self::ProviderRejected {
                status,
                retry_after,
                ..
            } => {
                matches!(status, 408 | 409 | 425 | 500..=599)
                    && retry_after.is_none_or(|delay| delay <= std::time::Duration::from_secs(2))
            }
            _ => false,
        }
    }
    pub fn retry_delay(&self, retry: usize) -> std::time::Duration {
        if let Self::ProviderRejected {
            retry_after: Some(delay),
            ..
        } = self
        {
            *delay
        } else {
            std::time::Duration::from_millis(100 << retry.min(3))
        }
    }
    /// Whether this is a context-limit rejection, including a wrapped retry.
    pub fn is_context_limit(&self) -> bool {
        match self {
            Self::ContextLimit => true,
            Self::RetryExhausted { source, .. } => source.is_context_limit(),
            _ => false,
        }
    }
    /// Whether this is a quota rejection, including a quota wrapped by retries.
    pub fn is_quota(&self) -> bool {
        match self {
            Self::Quota => true,
            Self::RetryExhausted { source, .. } => source.is_quota(),
            _ => false,
        }
    }
    /// Whether the selected route could not serve the request at admission.
    /// These rejections happen before any model output, so replaying the same
    /// request on another route is safe.
    pub fn is_route_unavailable(&self) -> bool {
        match self {
            Self::ProviderRejected { status, .. } => matches!(status, 401 | 403 | 404),
            Self::Invalid(message) => matches!(
                message.as_str(),
                NO_API_KEY | SUBSCRIPTION_ROUTE | NO_MODEL_LIST
            ),
            Self::RetryExhausted { source, .. } => source.is_route_unavailable(),
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Message {
    pub role: String,
    pub text: String,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImagePart>,
    #[serde(default)]
    pub provider_data: Option<Value>,
}

pub const MAX_IMAGES_PER_MESSAGE: usize = 8;
pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_TOTAL_IMAGE_BYTES: usize = 32 * 1024 * 1024;
pub const IMAGE_MEDIA_TYPES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];
/// Reserved `Message.provider_data` key for provider-exposed reasoning replay.
pub const SPORE_REASONING_KEY: &str = "spore_reasoning";

/// The decoded length and first bytes of standard base64. Decoding uses a fixed
/// buffer, so checking an image for each request allocates nothing.
fn decoded_summary(data: &str) -> Result<(usize, [u8; 16]), ModelError> {
    const CHUNK: usize = 4096;
    let invalid = || ModelError::Invalid("image data is not valid base64".into());
    let mut buffer = [0u8; CHUNK / 4 * 3];
    let mut header = [0u8; 16];
    let mut length = 0;
    let mut chunks = data.as_bytes().chunks(CHUNK).peekable();
    while let Some(chunk) = chunks.next() {
        // Padding is valid only at the end of the whole value.
        if chunks.peek().is_some() && chunk.contains(&b'=') {
            return Err(invalid());
        }
        let decoded = base64::Engine::decode_slice(
            &base64::engine::general_purpose::STANDARD,
            chunk,
            &mut buffer,
        )
        .map_err(|_| invalid())?;
        if length == 0 {
            let start = decoded.min(header.len());
            header[..start].copy_from_slice(&buffer[..start]);
        }
        length += decoded;
    }
    Ok((length, header))
}

/// One typed image attachment. The payload is base64 so a journal keeps it intact.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ImagePart {
    pub media_type: String,
    pub data: String,
    /// Optional workspace label. It never contains a host absolute path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl ImagePart {
    /// Build a part from raw bytes after checking the declared type against the payload.
    pub fn new(media_type: &str, bytes: &[u8], source: Option<&str>) -> Result<Self, ModelError> {
        if !IMAGE_MEDIA_TYPES.contains(&media_type) {
            return Err(ModelError::Invalid(
                "image media type must be png, jpeg, or webp".into(),
            ));
        }
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(ModelError::Invalid("image exceeds the size limit".into()));
        }
        if !matches_magic(media_type, bytes) {
            return Err(ModelError::Invalid(
                "image bytes do not match the declared media type".into(),
            ));
        }
        let part = Self {
            media_type: media_type.into(),
            data: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes),
            source: source.map(str::to_owned),
        };
        part.validate()?;
        Ok(part)
    }
    pub fn bytes(&self) -> Result<Vec<u8>, ModelError> {
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &self.data)
            .map_err(|_| ModelError::Invalid("image data is not valid base64".into()))
    }
    pub fn validate(&self) -> Result<(), ModelError> {
        self.validated_len().map(|_| ())
    }
    fn validated_len(&self) -> Result<usize, ModelError> {
        if !IMAGE_MEDIA_TYPES.contains(&self.media_type.as_str()) {
            return Err(ModelError::Invalid(
                "image media type must be png, jpeg, or webp".into(),
            ));
        }
        if self.data.len() > MAX_IMAGE_BYTES / 3 * 4 + 8 {
            return Err(ModelError::Invalid("image exceeds the size limit".into()));
        }
        let (length, header) = decoded_summary(&self.data)?;
        if length > MAX_IMAGE_BYTES {
            return Err(ModelError::Invalid("image exceeds the size limit".into()));
        }
        if !matches_magic(&self.media_type, &header[..length.min(header.len())]) {
            return Err(ModelError::Invalid(
                "image bytes do not match the declared media type".into(),
            ));
        }
        if self.source.as_ref().is_some_and(|source| {
            source.is_empty()
                || source.len() > 256
                || source.starts_with('/')
                || source.contains('\\')
        }) {
            return Err(ModelError::Invalid(
                "image source label must be a relative path of at most 256 characters".into(),
            ));
        }
        Ok(length)
    }
    /// Non-secret identity used to detect a changed attachment.
    pub fn digest(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        digest.update(self.media_type.as_bytes());
        digest.update(b":");
        digest.update(self.data.as_bytes());
        format!("{:x}", digest.finalize())
    }
}

fn matches_magic(media_type: &str, bytes: &[u8]) -> bool {
    match media_type {
        "image/png" => bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/webp" => bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            text: text.into(),
            tool_calls: vec![],
            tool_call_id: None,
            is_error: false,
            images: vec![],
            provider_data: None,
        }
    }
    /// Attach one image. The caller enforces the request-level bounds.
    pub fn with_image(mut self, image: ImagePart) -> Self {
        self.images.push(image);
        self
    }
    /// The JSON length of this message without provider replay data.
    pub fn content_len(&self) -> Option<usize> {
        json_len(&ContentMessage::from(self))
    }
    pub fn images_bytes(&self) -> Result<usize, ModelError> {
        self.images.iter().try_fold(0usize, |total, image| {
            Ok::<usize, ModelError>(total.saturating_add(image.validated_len()?))
        })
    }
    pub fn assistant(reply: &Reply) -> Self {
        Self::assistant_with_reasoning(reply, true)
    }
    /// Build an assistant message, optionally retaining provider reasoning for
    /// replay. Opaque provider data is never overwritten.
    pub fn assistant_with_reasoning(reply: &Reply, include: bool) -> Self {
        let mut provider_data = reply.provider_data.clone();
        if include && provider_data.is_none() && !reply.reasoning.is_empty() {
            provider_data = Some(serde_json::json!({"spore_reasoning": reply.reasoning}));
        }
        Self {
            role: "assistant".into(),
            text: reply.text.clone(),
            tool_calls: reply.tool_calls.clone(),
            tool_call_id: None,
            is_error: false,
            images: vec![],
            provider_data,
        }
    }
    /// A plain assistant message used to replay an accepted continuation segment.
    pub fn assistant_text(text: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            text: text.into(),
            tool_calls: vec![],
            tool_call_id: None,
            is_error: false,
            images: vec![],
            provider_data: None,
        }
    }
    pub fn tool(id: impl Into<String>, text: impl Into<String>, is_error: bool) -> Self {
        Self {
            role: "tool".into(),
            text: text.into(),
            tool_calls: vec![],
            tool_call_id: Some(id.into()),
            is_error,
            images: vec![],
            provider_data: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    #[serde(rename = "xhigh")]
    XHigh,
    Max,
}
impl ReasoningEffort {
    /// Wire and footer spelling, matching the serialized name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub context_tokens: usize,
    pub output_tokens: usize,
    pub tools: bool,
}
impl Default for ModelInfo {
    fn default() -> Self {
        Self {
            id: "scripted".into(),
            context_tokens: 32_000,
            output_tokens: 4096,
            tools: true,
        }
    }
}

/// The messages of one request. A clone shares them, so a request can be kept
/// for a retry or a second view without a copy. The first write to a shared
/// list copies it, so code that may change nothing must read first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Messages(std::sync::Arc<Vec<Message>>);

impl Messages {
    pub fn into_vec(self) -> Vec<Message> {
        std::sync::Arc::unwrap_or_clone(self.0)
    }
}

impl std::ops::Deref for Messages {
    type Target = Vec<Message>;
    fn deref(&self) -> &Vec<Message> {
        &self.0
    }
}

impl std::ops::DerefMut for Messages {
    fn deref_mut(&mut self) -> &mut Vec<Message> {
        std::sync::Arc::make_mut(&mut self.0)
    }
}

impl From<Vec<Message>> for Messages {
    fn from(messages: Vec<Message>) -> Self {
        Self(std::sync::Arc::new(messages))
    }
}

impl FromIterator<Message> for Messages {
    fn from_iter<I: IntoIterator<Item = Message>>(messages: I) -> Self {
        Vec::from_iter(messages).into()
    }
}

impl PartialEq<Vec<Message>> for Messages {
    fn eq(&self, other: &Vec<Message>) -> bool {
        *self.0 == *other
    }
}

impl PartialEq<Messages> for Vec<Message> {
    fn eq(&self, other: &Messages) -> bool {
        *self == *other.0
    }
}

impl<'a> IntoIterator for &'a Messages {
    type Item = &'a Message;
    type IntoIter = std::slice::Iter<'a, Message>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a> IntoIterator for &'a mut Messages {
    type Item = &'a mut Message;
    type IntoIter = std::slice::IterMut<'a, Message>;
    fn into_iter(self) -> Self::IntoIter {
        std::sync::Arc::make_mut(&mut self.0).iter_mut()
    }
}

impl IntoIterator for Messages {
    type Item = Message;
    type IntoIter = std::vec::IntoIter<Message>;
    fn into_iter(self) -> Self::IntoIter {
        self.into_vec().into_iter()
    }
}

impl Serialize for Messages {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

/// A message's serialized content, without provider replay data, borrowed so
/// that size estimates copy no strings or images.
#[derive(Serialize)]
struct ContentMessage<'a> {
    role: &'a str,
    text: &'a str,
    tool_calls: &'a [ToolCall],
    tool_call_id: &'a Option<String>,
    is_error: bool,
    #[serde(skip_serializing_if = "<[ImagePart]>::is_empty")]
    images: &'a [ImagePart],
    provider_data: Option<()>,
}

impl<'a> From<&'a Message> for ContentMessage<'a> {
    fn from(message: &'a Message) -> Self {
        Self {
            role: &message.role,
            text: &message.text,
            tool_calls: &message.tool_calls,
            tool_call_id: &message.tool_call_id,
            is_error: message.is_error,
            images: &message.images,
            provider_data: None,
        }
    }
}

struct ContentMessages<'a>(&'a [Message]);

impl Serialize for ContentMessages<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(ContentMessage::from))
    }
}

/// The length of a value's JSON form, without keeping the JSON.
fn json_len(value: &impl Serialize) -> Option<usize> {
    struct ByteCount(usize);
    impl std::io::Write for ByteCount {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_add(bytes.len())
                .ok_or_else(|| std::io::Error::other("serialized size overflow"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut bytes = ByteCount(0);
    serde_json::to_writer(&mut bytes, value).ok()?;
    Some(bytes.0)
}

#[derive(Clone, Debug, Serialize)]
pub struct Request {
    pub system: String,
    pub messages: Messages,
    pub tools: Vec<ToolDefinition>,
    pub max_output_tokens: usize,
}

impl Request {
    /// Source character counts, not provider wire sizes or tokenizer output.
    /// JSON counting streams into a counter without retaining another raw copy.
    pub fn composition_chars(&self) -> Option<std::collections::BTreeMap<String, u64>> {
        struct Characters(u64);
        impl std::io::Write for Characters {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0 = self
                    .0
                    .checked_add(bytes.iter().filter(|byte| **byte & 0xc0 != 0x80).count() as u64)
                    .ok_or_else(|| std::io::Error::other("source size overflow"))?;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut definitions = Characters(0);
        for tool in &self.tools {
            serde_json::to_writer(&mut definitions, tool).ok()?;
        }
        let mut results = Characters(0);
        let mut other = Characters(0);
        for message in &self.messages {
            let counter = if message.role == "tool" {
                &mut results
            } else {
                &mut other
            };
            serde_json::to_writer(counter, message).ok()?;
        }
        Some(std::collections::BTreeMap::from([
            (
                "system_prompt_chars".into(),
                self.system.chars().count() as u64,
            ),
            ("tool_definition_chars".into(), definitions.0),
            ("tool_result_chars".into(), results.0),
            ("other_context_chars".into(), other.0),
        ]))
    }

    /// A conservative estimate of content tokens, not billing usage. Provider
    /// replay metadata (including encrypted reasoning) is not prompt text.
    pub fn estimated_tokens(&self) -> usize {
        #[derive(Serialize)]
        struct Content<'a> {
            system: &'a str,
            messages: ContentMessages<'a>,
            tools: &'a [ToolDefinition],
            max_output_tokens: usize,
        }
        let content = Content {
            system: &self.system,
            messages: ContentMessages(&self.messages),
            tools: &self.tools,
            max_output_tokens: self.max_output_tokens,
        };
        json_len(&content).map_or(usize::MAX, |bytes| {
            bytes
                .div_ceil(4)
                .saturating_add(self.messages.len().saturating_mul(16))
        })
    }
    pub fn check_images(&self) -> Result<(), ModelError> {
        let mut total = 0usize;
        for message in &self.messages {
            if message.images.len() > MAX_IMAGES_PER_MESSAGE {
                return Err(ModelError::Invalid(
                    "a message exceeds the image count limit".into(),
                ));
            }
            total = total.saturating_add(message.images_bytes()?);
        }
        if total > MAX_TOTAL_IMAGE_BYTES {
            return Err(ModelError::Invalid(
                "request exceeds the total image size limit".into(),
            ));
        }
        Ok(())
    }
    pub fn has_images(&self) -> bool {
        self.messages.iter().any(|m| !m.images.is_empty())
    }
    /// Remove every image attachment without touching text, tool calls, or
    /// provider replay data. Returns the number of attachments removed.
    pub fn strip_images(&mut self) -> usize {
        if !self.has_images() {
            return 0;
        }
        self.messages
            .iter_mut()
            .map(|message| std::mem::take(&mut message.images).len())
            .sum()
    }
    /// Validate request-local hard limits. Context overflow is the provider's
    /// decision; the agent compacts once after a typed context-limit rejection.
    pub fn check_budget(&self, model: &ModelInfo) -> Result<(), ModelError> {
        self.check_images()?;
        if self.max_output_tokens == 0 {
            return Err(ModelError::Invalid(
                "request output budget must be positive".into(),
            ));
        }
        if self.max_output_tokens > model.output_tokens {
            return Err(ModelError::Invalid(
                "request output budget exceeds the model output limit".into(),
            ));
        }
        Ok(())
    }
}

/// One provider request's billed tokens. Providers disagree on whether cached
/// prompt tokens are included in the input count, so this struct always uses one
/// convention: the prompt total is `input_tokens + cache_read_tokens +
/// cache_write_tokens`, and `input_tokens` holds only the uncached remainder.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

impl Usage {
    /// The prompt total under this struct's single convention.
    pub fn prompt_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Reply {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Usage,
    pub stop_reason: String,
    /// The provider stopped at its output limit. The harness may continue once,
    /// but only for a text-only turn.
    #[serde(default)]
    pub truncated: bool,
    /// Provider-exposed reasoning text. It is never visible answer text, and
    /// the harness may replay it only to the same provider route.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning: String,
    #[serde(default)]
    pub provider_data: Option<Value>,
}

/// Observable request lifecycle transitions. Never includes account identities
/// or provider payloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestActivity {
    WaitingForModel,
    Thinking,
    Retrying,
    SwitchingAccount,
    SwitchingModel,
}

#[derive(Clone, Debug)]
pub enum ModelEvent {
    Activity(RequestActivity),
    /// The route that will serve this request. A quota fallback sends it as
    /// soon as it switches, so callers can name the model that is answering
    /// instead of the one configured before the turn.
    Route {
        provider: Option<String>,
        model: String,
        /// Configured slot name (primary, secondary, ...), when known.
        role: Option<String>,
        /// Thinking level the new route runs with, so the footer follows it.
        thinking: Option<ReasoningEffort>,
        /// Context window of the route that now serves the request.
        context_tokens: usize,
    },
    /// The provider is about to send the HTTP request. The agent uses this to
    /// separate local request preparation from provider time-to-first-response.
    RequestSent,
    /// Allowlisted response headers from the final attempt and the retry count.
    /// Headers are diagnostic only; authentication headers are never included.
    ResponseHeaders {
        status: u16,
        retries: usize,
        headers: std::collections::BTreeMap<String, String>,
    },
    /// The provider accepted the request and produced its first response bytes.
    /// Emitted at most once per request, before the first text delta.
    FirstResponse,
    TextDelta(String),
    /// Provider-exposed reasoning or thinking text. Providers that keep
    /// reasoning private never emit this. It is display/trace data, never
    /// answer text.
    ReasoningDelta(String),
    /// One provider-declared tool call whose streamed arguments are complete and
    /// valid JSON. Emitted at most once per call, before the provider returns its
    /// final [`Reply`]. Receiving this event is not authorization to execute the
    /// call; the caller must still validate and authorize it.
    ToolCallReady(ToolCall),
}

#[async_trait]
pub trait Provider: Send + Sync {
    fn model(&self) -> ModelInfo;
    /// Whether the currently selected route can carry image parts. The default
    /// keeps scripted and mock providers working without an implementation.
    fn supports_images(&self) -> bool {
        true
    }
    /// A provider that must not spend model reasoning on the next stream.
    /// Compaction summaries use it, because a thinking budget can consume the
    /// whole summary output and return no text. `None` keeps this provider as
    /// it is, for routes with no reasoning control.
    fn without_reasoning(&self) -> Option<Arc<dyn Provider>> {
        None
    }
    async fn stream(
        &self,
        request: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn transport_diagnostic_keeps_the_cause_chain_without_the_request_url() {
        let source = reqwest::Client::new()
            .get("http://127.0.0.1:9/secret-path?token=abc123")
            .send()
            .await
            .unwrap_err();
        let diagnostic = ModelError::RetryExhausted {
            attempts: 3,
            source: Box::new(ModelError::Transport {
                message: "connection failed",
                source,
            }),
        }
        .diagnostic();
        let text = diagnostic.to_string();
        assert!(!text.contains("abc123"), "{text}");
        assert!(!text.contains("secret-path"), "{text}");
        assert_eq!(diagnostic["kind"], "retry_exhausted");
        let inner = &diagnostic["source"];
        assert_eq!(inner["kind"], "transport");
        assert_eq!(inner["is_connect"], true);
        assert!(!inner["causes"].as_array().unwrap().is_empty(), "{text}");
    }

    fn reply(reasoning: &str, provider_data: Option<Value>) -> Reply {
        Reply {
            text: "answer".into(),
            reasoning: reasoning.into(),
            provider_data,
            ..Default::default()
        }
    }

    #[test]
    fn route_unavailable_covers_admission_rejections_only() {
        for error in [
            ModelError::ProviderRejected {
                status: 401,
                message: "request rejected".into(),
                retry_after: None,
            },
            ModelError::ProviderRejected {
                status: 403,
                message: "request rejected".into(),
                retry_after: None,
            },
            ModelError::Invalid(NO_API_KEY.into()),
            ModelError::Invalid(SUBSCRIPTION_ROUTE.into()),
            ModelError::Invalid(NO_MODEL_LIST.into()),
            ModelError::RetryExhausted {
                attempts: 3,
                source: Box::new(ModelError::Invalid(NO_API_KEY.into())),
            },
        ] {
            assert!(error.is_route_unavailable(), "{error}");
        }
        for error in [
            ModelError::Quota,
            ModelError::ContextLimit,
            ModelError::Provider("ordinary failure".into()),
            ModelError::Invalid("request rejected (tools)".into()),
            ModelError::ProviderRejected {
                status: 500,
                message: "server error".into(),
                retry_after: None,
            },
        ] {
            assert!(!error.is_route_unavailable(), "{error}");
        }
    }

    #[test]
    fn assistant_reasoning_replay_is_opt_out_and_never_overwrites_provider_data() {
        let message = Message::assistant(&reply("plan", None));
        assert_eq!(
            message.provider_data,
            Some(json!({"spore_reasoning": "plan"}))
        );

        let plain = Message::assistant_with_reasoning(&reply("plan", None), false);
        assert!(plain.provider_data.is_none());

        let opaque = json!({"provider": "openai", "items": []});
        let preserved = Message::assistant(&reply("plan", Some(opaque.clone())));
        assert_eq!(preserved.provider_data, Some(opaque));

        let empty = Message::assistant(&reply("", None));
        assert!(empty.provider_data.is_none());
    }

    #[test]
    fn quota_detection_unwraps_retry_exhaustion() {
        let wrapped = ModelError::RetryExhausted {
            attempts: 3,
            source: Box::new(ModelError::Quota),
        };
        assert!(wrapped.is_quota());
        assert!(!ModelError::Provider("ordinary failure".into()).is_quota());
    }

    #[test]
    fn image_validation_matches_the_decoder_language_and_rejects_corruption() {
        use base64::Engine;
        let decoder = base64::engine::general_purpose::STANDARD;
        let mut payload = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        for size in [1, 2, 3, 4, 5, 6, 64, 1000] {
            payload.resize(8 + size, 7);
            let encoded = decoder.encode(&payload);
            let part = ImagePart::new("image/png", &payload, None).unwrap();
            assert_eq!(part.data, encoded);
            assert_eq!(part.bytes().unwrap(), payload);
            assert_eq!(
                Message::user("x").with_image(part).images_bytes().unwrap(),
                payload.len()
            );
        }
        for candidate in [
            "A",
            "AAA",
            "AAAA=",
            "AA=A",
            "AB==",
            "AAB=",
            "****",
            "AA==AA==",
            "AAA===",
            "AA\u{7f}==",
        ] {
            assert!(decoder.decode(candidate).is_err(), "{candidate}");
            let part = ImagePart {
                media_type: "image/png".into(),
                data: candidate.into(),
                source: None,
            };
            assert!(part.validate().is_err(), "{candidate}");
        }
        // An empty payload decodes to nothing and has no magic bytes.
        assert!(
            ImagePart {
                media_type: "image/png".into(),
                data: String::new(),
                source: None,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn a_corrupt_middle_payload_still_fails_image_validation() {
        let mut payload = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        payload.resize(4096, 7);
        let part = ImagePart::new("image/png", &payload, None).unwrap();
        let mut corrupt = part.clone();
        let middle = corrupt.data.len() / 2;
        corrupt.data.replace_range(middle..middle + 1, "*");
        assert!(corrupt.validate().is_err());
        let mut mismatch = part;
        mismatch.media_type = "image/jpeg".into();
        assert!(mismatch.validate().is_err());
    }
}

#[cfg(test)]
mod shared_message_tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn the_fixed_buffer_check_agrees_with_a_whole_decode() {
        let standard = base64::engine::general_purpose::STANDARD;
        let long = standard.encode((0..10_000u32).map(|n| n as u8).collect::<Vec<_>>());
        let mut inner_padding = long.clone();
        inner_padding.replace_range(4092..4096, "AA==");
        let mut bad_late = long.clone();
        bad_late.replace_range(9000..9001, "*");
        for data in [
            "",
            "AAAA",
            "AA==",
            "AB==",
            "A",
            "AAAAA",
            &long,
            &inner_padding,
            &bad_late,
        ] {
            match (standard.decode(data), decoded_summary(data)) {
                (Ok(bytes), Ok((length, header))) => {
                    assert_eq!(length, bytes.len(), "{data:.20}");
                    let start = length.min(header.len());
                    assert_eq!(header[..start], bytes[..start]);
                }
                (Err(_), Err(_)) => {}
                (whole, fixed) => panic!("{data:.20}: {} {}", whole.is_ok(), fixed.is_ok()),
            }
        }
    }

    #[test]
    fn shared_messages_serialize_to_the_same_bytes_as_a_list() {
        let request = Request {
            system: "s".into(),
            messages: vec![Message::user("one"), Message::tool("id", "two", true)].into(),
            tools: vec![],
            max_output_tokens: 1,
        };
        assert_eq!(
            serde_json::to_string(&request).unwrap(),
            concat!(
                r#"{"system":"s","messages":["#,
                r#"{"role":"user","text":"one","tool_calls":[],"tool_call_id":null,"is_error":false,"provider_data":null},"#,
                r#"{"role":"tool","text":"two","tool_calls":[],"tool_call_id":"id","is_error":true,"provider_data":null}"#,
                r#"],"tools":[],"max_output_tokens":1}"#
            )
        );
    }

    #[test]
    fn a_clone_shares_messages_until_one_is_changed() {
        let mut request = Request {
            system: String::new(),
            messages: vec![Message::user("one")].into(),
            tools: vec![],
            max_output_tokens: 1,
        };
        let stored = request.clone();
        assert!(std::ptr::eq(
            stored.messages.as_ptr(),
            request.messages.as_ptr()
        ));
        // Removing images from a request without images copies nothing.
        assert_eq!(request.strip_images(), 0);
        assert!(std::ptr::eq(
            stored.messages.as_ptr(),
            request.messages.as_ptr()
        ));
        request.messages[0].text = "two".into();
        assert_eq!(stored.messages[0].text, "one");
    }
}
