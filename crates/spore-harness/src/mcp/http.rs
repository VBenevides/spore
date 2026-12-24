//! Bounded MCP Streamable HTTP client for reviewed, public endpoints.
use crate::project_trust::Approval;
use reqwest::{
    Client, Url,
    header::{ACCEPT, CONTENT_TYPE, LOCATION},
};
use serde::Deserialize;
use serde_json::{Value, json};
use spore_policy::{ExecutionError, McpAction};
use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr},
    path::Path,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

use super::{
    normalize, validate_call_arguments, validate_prompt, validate_prompt_arguments,
    validate_resource_uri, validate_tool, visible_limit,
};

const PROTOCOL_VERSION: &str = "2025-03-26";
const REQUEST_LIMIT: usize = 32_768;
const FRAME_LIMIT: usize = 65_536;
const RESPONSE_LIMIT: usize = 262_144;
const MESSAGE_LIMIT: usize = 64;
const TOOL_LIMIT: usize = 32;
const LARGE_FRAME_LIMIT: usize = 524_288;
const LARGE_RESPONSE_LIMIT: usize = 786_432;
const REDIRECT_LIMIT: usize = 3;
const OPERATION_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(1);
static HTTP_REQUESTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

fn denied(message: impl Into<String>) -> ExecutionError {
    ExecutionError::Denied(message.into())
}
fn failed(message: impl Into<String>) -> ExecutionError {
    ExecutionError::Failed(message.into())
}

#[derive(Clone, Debug)]
pub(super) struct ApprovedEndpoint {
    url: Url,
    configuration_sha256: String,
}

impl ApprovedEndpoint {
    pub(super) fn url(&self) -> &Url {
        &self.url
    }
    pub(super) fn configuration_sha256(&self) -> &str {
        &self.configuration_sha256
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Request<'a> {
    pub(super) action: McpAction,
    pub(super) tool: Option<&'a str>,
    pub(super) arguments: &'a Value,
    pub(super) expected_schema: Option<&'a Value>,
    pub(super) uri: &'a str,
    pub(super) prompt: &'a str,
}

#[derive(Clone, Copy, Debug)]
struct Limits {
    frame: usize,
    response: usize,
}

fn limits(action: McpAction) -> Limits {
    match action {
        McpAction::Tools | McpAction::Call => Limits {
            frame: FRAME_LIMIT,
            response: RESPONSE_LIMIT,
        },
        McpAction::ReadResource | McpAction::Resources | McpAction::Prompts => Limits {
            frame: LARGE_FRAME_LIMIT,
            response: LARGE_RESPONSE_LIMIT,
        },
        McpAction::GetPrompt => Limits {
            frame: LARGE_FRAME_LIMIT,
            response: RESPONSE_LIMIT,
        },
    }
}

/// A listing takes no tool, uri, prompt, arguments, or schema.
fn reject_listing_fields(request: &Request<'_>, message: &str) -> Result<(), ExecutionError> {
    if request.tool.is_some()
        || !request.uri.is_empty()
        || !request.prompt.is_empty()
        || request.arguments != &json!({})
        || request.expected_schema.is_some()
    {
        return Err(denied(message));
    }
    Ok(())
}

fn validate_call(request: &Request<'_>) -> Result<(), ExecutionError> {
    let tool = request
        .tool
        .ok_or_else(|| denied("MCP call requires a tool"))?;
    validate_tool(tool).map_err(|error| denied(error.to_string()))?;
    if !request.uri.is_empty() || !request.prompt.is_empty() {
        return Err(denied("MCP call does not accept uri or prompt"));
    }
    validate_call_arguments(request.arguments).map_err(|error| denied(error.to_string()))?;
    if request.expected_schema.is_none() {
        return Err(denied("MCP call requires the current listed schema"));
    }
    Ok(())
}

fn validate_request(request: &Request<'_>) -> Result<(), ExecutionError> {
    match request.action {
        McpAction::Tools => {
            reject_listing_fields(request, "MCP tools listing does not accept call fields")
        }
        McpAction::Call => validate_call(request),
        McpAction::Resources | McpAction::Prompts => {
            reject_listing_fields(request, "MCP catalog listing does not accept call fields")
        }
        McpAction::ReadResource => {
            if request.tool.is_some()
                || !request.prompt.is_empty()
                || request.arguments != &json!({})
                || request.expected_schema.is_some()
            {
                return Err(denied("MCP resource read does not accept those fields"));
            }
            validate_resource_uri(request.uri)
        }
        McpAction::GetPrompt => {
            if request.tool.is_some()
                || !request.uri.is_empty()
                || request.expected_schema.is_some()
            {
                return Err(denied("MCP prompt get does not accept those fields"));
            }
            validate_prompt(request.prompt).map_err(|error| denied(error.to_string()))?;
            validate_prompt_arguments(request.arguments).map_err(|error| denied(error.to_string()))
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectHttpCommands {
    #[serde(default)]
    mcp_http: BTreeMap<String, HttpCommand>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HttpCommand {
    url: String,
}

/// Read the approved configuration snapshot on every lookup. No network starts here.
pub(super) fn endpoint(
    project: &Path,
    configuration: &Path,
    approvals: &[Approval],
    name: &str,
) -> Result<ApprovedEndpoint, ExecutionError> {
    if name.is_empty() || name.len() > 64 {
        return Err(denied("invalid MCP HTTP server identity"));
    }
    let (_, bytes, digest) =
        crate::project_trust::approved_bytes(project, configuration, approvals)
            .map_err(|error| denied(format!("MCP HTTP configuration is not approved: {error}")))?;
    let commands: ProjectHttpCommands = serde_json::from_slice(&bytes)
        .map_err(|_| denied("invalid approved MCP HTTP configuration"))?;
    let command = commands
        .mcp_http
        .into_iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
        .ok_or_else(|| denied("MCP HTTP server is absent from approved configuration"))?;
    Ok(ApprovedEndpoint {
        url: validate(&command.url, Admission::PublicHttps)?,
        configuration_sha256: digest,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Admission {
    PublicHttps,
    #[cfg(test)]
    LoopbackHttp,
}

/// Public HTTPS on port 443, with no private, reserved, or local host.
fn validate_public_https(url: &Url) -> Result<(), ExecutionError> {
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || url.host_str().is_none()
    {
        return Err(denied(
            "MCP HTTP requires public HTTPS on port 443 without credentials",
        ));
    }
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_matches(['[', ']'])
        .trim_end_matches('.');
    if let Ok(ip) = host.parse::<IpAddr>()
        && !crate::web::public_address(ip)
    {
        return Err(denied(
            "MCP HTTP endpoint targets a private or reserved address",
        ));
    }
    if host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".localhost")
        || !host.contains('.') && host.parse::<IpAddr>().is_err()
    {
        return Err(denied("MCP HTTP endpoint uses a local hostname"));
    }
    Ok(())
}

fn validate(input: &str, admission: Admission) -> Result<Url, ExecutionError> {
    if input.is_empty() || input.len() > 2048 || input.chars().any(char::is_control) {
        return Err(denied("invalid bounded MCP HTTP endpoint URL"));
    }
    let url = Url::parse(input).map_err(|_| denied("invalid MCP HTTP endpoint URL"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(denied("MCP HTTP endpoint URLs cannot contain credentials"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(denied(
            "MCP HTTP endpoint URLs cannot contain a query or fragment",
        ));
    }
    match admission {
        Admission::PublicHttps => validate_public_https(&url)?,
        #[cfg(test)]
        Admission::LoopbackHttp => {
            if url.scheme() != "http" || url.host_str() != Some("127.0.0.1") || url.port().is_none()
            {
                return Err(denied("test MCP HTTP endpoints must use loopback HTTP"));
            }
        }
    }
    Ok(url)
}

fn redirect_target(
    current: &Url,
    location: &str,
    admission: Admission,
) -> Result<Url, ExecutionError> {
    let next = validate(
        current
            .join(location)
            .map_err(|_| denied("MCP HTTP redirect has an invalid location"))?
            .as_str(),
        admission,
    )?;
    if next.origin() != current.origin() {
        return Err(denied("MCP HTTP redirect changed origin"));
    }
    Ok(next)
}

async fn addresses(url: &Url, admission: Admission) -> Result<Vec<SocketAddr>, ExecutionError> {
    #[cfg(test)]
    if admission == Admission::LoopbackHttp {
        return Ok(vec![SocketAddr::from((
            [127, 0, 0, 1],
            url.port()
                .ok_or_else(|| denied("test MCP HTTP endpoint lacks a port"))?,
        ))]);
    }
    #[cfg(not(test))]
    let _ = admission;
    let host = url
        .host_str()
        .ok_or_else(|| denied("MCP HTTP endpoint has no host"))?
        .trim_matches(['[', ']'])
        .to_owned();
    let addresses: Vec<SocketAddr> = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::lookup_host((host.as_str(), 443)),
    )
    .await
    .map_err(|_| failed("MCP HTTP DNS deadline exceeded"))?
    .map_err(|error| failed(format!("MCP HTTP DNS failed: {error}")))?
    .collect();
    if addresses.is_empty()
        || addresses.len() > 32
        || addresses
            .iter()
            .any(|address| !crate::web::public_address(address.ip()))
    {
        return Err(denied(
            "MCP HTTP DNS target includes private, reserved, or excessive addresses",
        ));
    }
    Ok(addresses)
}

fn client(
    host: &str,
    addresses: &[SocketAddr],
    admission: Admission,
) -> Result<Client, ExecutionError> {
    let builder = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .user_agent("spore-mcp/0.1");
    #[cfg(test)]
    if admission == Admission::LoopbackHttp {
        return builder.build().map_err(|error| failed(error.to_string()));
    }
    #[cfg(not(test))]
    let _ = admission;
    builder
        .https_only(true)
        .resolve_to_addrs(host.trim_matches(['[', ']']), addresses)
        .build()
        .map_err(|error| failed(error.to_string()))
}

/// The client of one operation. It keeps its connection for the next message
/// while the host still resolves to the same admitted addresses.
#[derive(Default)]
struct Connection(Option<(String, Vec<SocketAddr>, Client)>);

impl Connection {
    /// Resolve and admit the host again, then give its client.
    async fn client(&mut self, url: &Url, admission: Admission) -> Result<Client, ExecutionError> {
        let host = url
            .host_str()
            .ok_or_else(|| denied("MCP HTTP endpoint has no host"))?;
        let mut admitted = addresses(url, admission).await?;
        // A resolver can return the same addresses in another order.
        admitted.sort_unstable();
        if let Some((known_host, known, client)) = &self.0
            && known_host == host
            && *known == admitted
        {
            return Ok(client.clone());
        }
        let client = client(host, &admitted, admission)?;
        self.0 = Some((host.to_owned(), admitted, client.clone()));
        Ok(client)
    }
}

fn session_id(response: &reqwest::Response) -> Result<Option<String>, ExecutionError> {
    let Some(value) = response.headers().get("mcp-session-id") else {
        return Ok(None);
    };
    let id = value
        .to_str()
        .map_err(|_| failed("MCP HTTP returned an invalid session identifier"))?;
    if id.is_empty() || id.len() > 256 || !id.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
        return Err(failed("MCP HTTP returned an invalid session identifier"));
    }
    Ok(Some(id.to_owned()))
}

fn content_type(response: &reqwest::Response) -> String {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn inspect(value: Value, expected: u64) -> Result<Option<Value>, ExecutionError> {
    if !value.is_object() || value["jsonrpc"] != "2.0" {
        return Err(failed("invalid MCP HTTP JSON-RPC envelope"));
    }
    if value.get("method").is_some() {
        if value.get("id").is_some() {
            return Err(failed(
                "MCP HTTP server requested an unsupported client capability",
            ));
        }
        return match value["method"].as_str() {
            Some(
                "notifications/tools/list_changed"
                | "notifications/resources/list_changed"
                | "notifications/prompts/list_changed",
            ) => Err(failed("MCP catalog changed during request")),
            _ => Ok(None),
        };
    }
    if value["id"] != expected {
        return Err(failed("unexpected MCP HTTP response identity"));
    }
    if value.get("error").is_some() {
        return Err(failed(
            "MCP HTTP server rejected request; no automatic replay",
        ));
    }
    value
        .get("result")
        .cloned()
        .map(Some)
        .ok_or_else(|| failed("MCP HTTP response lacks result"))
}

async fn read_json(
    mut response: reqwest::Response,
    expected: u64,
    frame_limit: usize,
) -> Result<Value, ExecutionError> {
    if response
        .content_length()
        .is_some_and(|length| length > frame_limit as u64)
    {
        return Err(failed("MCP HTTP response frame exceeds budget"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| failed(format!("MCP HTTP body failed: {}", error.without_url())))?
    {
        if bytes.len() + chunk.len() > frame_limit {
            return Err(failed("MCP HTTP response frame exceeds budget"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| failed("invalid MCP HTTP JSON response"))?;
    inspect(value, expected)?.ok_or_else(|| failed("MCP HTTP response lacked a result"))
}

struct SseParser {
    line: Vec<u8>,
    data: Vec<u8>,
    event: Vec<u8>,
    has_data: bool,
    messages: usize,
    frame_limit: usize,
}

impl SseParser {
    fn with_limit(frame_limit: usize) -> Self {
        Self {
            line: Vec::new(),
            data: Vec::new(),
            event: Vec::new(),
            has_data: false,
            messages: 0,
            frame_limit,
        }
    }

    fn dispatch(&mut self, events: &mut Vec<Value>) -> Result<(), ExecutionError> {
        if self.has_data {
            self.messages += 1;
            if self.messages > MESSAGE_LIMIT {
                return Err(failed("MCP HTTP message limit exceeded"));
            }
            if self.event.is_empty() || self.event == b"message" {
                let value = serde_json::from_slice(&self.data)
                    .map_err(|_| failed("invalid MCP HTTP stream JSON"))?;
                events.push(value);
            }
        }
        self.data.clear();
        self.event.clear();
        self.has_data = false;
        Ok(())
    }

    fn push(&mut self, bytes: &[u8], events: &mut Vec<Value>) -> Result<(), ExecutionError> {
        for byte in bytes {
            if *byte == b'\n' {
                self.end_line(events)?;
                continue;
            }
            self.line.push(*byte);
            if self.line.len() > self.frame_limit {
                return Err(failed("MCP HTTP stream line exceeds budget"));
            }
        }
        Ok(())
    }

    /// Handle one complete line of the event stream.
    fn end_line(&mut self, events: &mut Vec<Value>) -> Result<(), ExecutionError> {
        if self.line.last() == Some(&b'\r') {
            self.line.pop();
        }
        if self.line.is_empty() {
            return self.dispatch(events);
        }
        let line = std::mem::take(&mut self.line);
        let result = self.field(&line);
        self.line = line;
        result?;
        self.line.clear();
        Ok(())
    }

    fn field(&mut self, line: &[u8]) -> Result<(), ExecutionError> {
        let value = |prefix: &[u8]| {
            line.strip_prefix(prefix)
                .map(|field| field.strip_prefix(b" ").unwrap_or(field))
        };
        if let Some(field) = value(b"data:") {
            if self.has_data {
                self.data.push(b'\n');
            }
            if self.data.len() + field.len() > self.frame_limit {
                return Err(failed("MCP HTTP stream frame exceeds budget"));
            }
            self.data.extend_from_slice(field);
            self.has_data = true;
        } else if let Some(field) = value(b"event:") {
            if field.len() > 256 {
                return Err(failed("MCP HTTP stream event exceeds budget"));
            }
            self.event.clear();
            self.event.extend_from_slice(field);
        } else if !line.starts_with(b":")
            && !line.starts_with(b"id:")
            && !line.starts_with(b"retry:")
        {
            return Err(failed("unsupported MCP HTTP stream field"));
        }
        Ok(())
    }
}

async fn read_stream(
    mut response: reqwest::Response,
    expected: u64,
    limits: Limits,
) -> Result<Value, ExecutionError> {
    let mut parser = SseParser::with_limit(limits.frame);
    let mut total = 0usize;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| failed(format!("MCP HTTP stream failed: {}", error.without_url())))?
    {
        total += chunk.len();
        if total > limits.response {
            return Err(failed("MCP HTTP response budget exceeded"));
        }
        let mut events = Vec::new();
        parser.push(&chunk, &mut events)?;
        for event in events {
            if let Some(result) = inspect(event, expected)? {
                return Ok(result);
            }
        }
    }
    Err(failed("MCP HTTP stream ended without a response"))
}

struct Reply {
    result: Value,
    session: Option<String>,
}

/// The admitted target of a 307 or 308 redirect. Other redirects would change
/// the method and are refused.
fn follow_redirect(
    response: &reqwest::Response,
    url: &Url,
    admission: Admission,
) -> Result<Url, ExecutionError> {
    if !matches!(response.status().as_u16(), 307 | 308) {
        return Err(failed(
            "MCP HTTP redirect requires an unsupported method change",
        ));
    }
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| failed("MCP HTTP redirect lacks a valid location"))?;
    redirect_target(url, location, admission)
}

async fn read_reply(
    response: reqwest::Response,
    request_id: u64,
    limits: Limits,
) -> Result<Value, ExecutionError> {
    match content_type(&response).as_str() {
        "application/json" => read_json(response, request_id, limits.frame).await,
        "text/event-stream" => read_stream(response, request_id, limits).await,
        _ => Err(denied("unsupported MCP HTTP response content type")),
    }
}

#[allow(clippy::too_many_arguments)]
async fn send(
    connection: &mut Connection,
    endpoint: &mut Url,
    admission: Admission,
    body: &[u8],
    session: Option<&str>,
    initialized: bool,
    request_id: Option<u64>,
    limits: Limits,
    cancel: &CancellationToken,
) -> Result<Reply, ExecutionError> {
    if body.len() > REQUEST_LIMIT {
        return Err(denied("MCP HTTP request exceeds budget"));
    }
    if cancel.is_cancelled() {
        return Err(ExecutionError::Cancelled);
    }
    let mut url = endpoint.clone();
    for redirect in 0..=REDIRECT_LIMIT {
        let client = connection.client(&url, admission).await?;
        let mut request = client
            .post(url.clone())
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .body(body.to_vec());
        if initialized {
            request = request.header("MCP-Protocol-Version", PROTOCOL_VERSION);
        }
        if let Some(session) = session {
            request = request.header("Mcp-Session-Id", session);
        }
        let response = request
            .send()
            .await
            .map_err(|error| failed(format!("MCP HTTP request failed: {}", error.without_url())))?;
        if response.status().is_redirection() {
            if redirect == REDIRECT_LIMIT {
                return Err(failed("MCP HTTP redirect limit exceeded"));
            }
            url = follow_redirect(&response, &url, admission)?;
            // Remember the admitted same-origin target so later requests and
            // best-effort cleanup use the endpoint that actually served the
            // session, without following redirects during DELETE.
            *endpoint = url.clone();
            continue;
        }
        if !response.status().is_success() {
            return Err(failed(format!(
                "MCP HTTP endpoint returned status {}",
                response.status().as_u16()
            )));
        }
        let session = session_id(&response)?;
        let Some(request_id) = request_id else {
            return Ok(Reply {
                result: Value::Null,
                session,
            });
        };
        let result = read_reply(response, request_id, limits).await?;
        return Ok(Reply { result, session });
    }
    Err(failed("MCP HTTP redirect limit exceeded"))
}

struct Session {
    connection: Connection,
    endpoint: Url,
    admission: Admission,
    session: Option<String>,
    initialized: bool,
    limits: Limits,
}

impl Session {
    fn update_session(&mut self, session: Option<String>) -> Result<(), ExecutionError> {
        if let Some(session) = session {
            if self
                .session
                .as_ref()
                .is_some_and(|existing| existing != &session)
            {
                return Err(failed("MCP HTTP session identity changed"));
            }
            self.session = Some(session);
        }
        Ok(())
    }

    async fn request(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, ExecutionError> {
        let body = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|error| failed(error.to_string()))?;
        let session = self.session.clone();
        let admission = self.admission;
        let initialized = self.initialized;
        let reply = send(
            &mut self.connection,
            &mut self.endpoint,
            admission,
            &body,
            session.as_deref(),
            initialized,
            Some(id),
            self.limits,
            cancel,
        )
        .await?;
        self.update_session(reply.session)?;
        Ok(reply.result)
    }

    async fn notify(
        &mut self,
        method: &str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<(), ExecutionError> {
        let body = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
        .map_err(|error| failed(error.to_string()))?;
        let session = self.session.clone();
        let admission = self.admission;
        let initialized = self.initialized;
        let reply = send(
            &mut self.connection,
            &mut self.endpoint,
            admission,
            &body,
            session.as_deref(),
            initialized,
            None,
            self.limits,
            cancel,
        )
        .await?;
        self.update_session(reply.session)
    }

    /// Best-effort session deletion with its own deadline. Never reports errors:
    /// cleanup must not change the operation outcome or extend its deadline.
    async fn terminate(&mut self) {
        let Some(session) = self.session.as_deref() else {
            return;
        };
        // `endpoint` is the final admitted same-origin target used by the
        // operation. Redirects are disabled on this client, so the cleanup
        // DELETE cannot be retargeted by a response.
        let endpoint = self.endpoint.clone();
        let admission = self.admission;
        let session = session.to_owned();
        let connection = &mut self.connection;
        let _ = tokio::time::timeout(CLEANUP_TIMEOUT, async move {
            let client = connection.client(&endpoint, admission).await.ok()?;
            let _ = client
                .delete(endpoint)
                .header("Mcp-Session-Id", session)
                .header("MCP-Protocol-Version", PROTOCOL_VERSION)
                .send()
                .await;
            Some(())
        })
        .await;
    }
}

fn validate_catalog(catalog: &Value) -> Result<&[Value], ExecutionError> {
    if catalog
        .get("nextCursor")
        .is_some_and(|cursor| !cursor.is_null())
    {
        return Err(failed("paginated MCP catalogs are not supported"));
    }
    let tools = catalog["tools"]
        .as_array()
        .ok_or_else(|| failed("invalid MCP tool catalog"))?;
    if tools.len() > TOOL_LIMIT {
        return Err(failed("MCP catalog exceeds 32 tools"));
    }
    let mut names = std::collections::BTreeSet::new();
    for entry in tools {
        let name = entry["name"]
            .as_str()
            .ok_or_else(|| failed("invalid MCP tool name"))?;
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
            || !names.insert(name)
            || entry["inputSchema"]["type"] != "object"
        {
            return Err(failed("invalid or duplicate MCP schema identity"));
        }
    }
    Ok(tools)
}

#[cfg(test)]
async fn query(
    url: &Url,
    admission: Admission,
    tool: Option<&str>,
    tool_arguments: &Value,
    expected_schema: Option<&Value>,
    cancel: CancellationToken,
) -> Result<Value, ExecutionError> {
    let action = if tool.is_some() {
        McpAction::Call
    } else {
        McpAction::Tools
    };
    query_request(
        url,
        admission,
        Request {
            action,
            tool,
            arguments: tool_arguments,
            expected_schema,
            uri: "",
            prompt: "",
        },
        cancel,
    )
    .await
}

fn check_capability(action: McpAction, initialized: &Value) -> Result<(), ExecutionError> {
    let capabilities = &initialized["capabilities"];
    let capability = match action {
        McpAction::Tools | McpAction::Call => &capabilities["tools"],
        McpAction::Resources | McpAction::ReadResource => &capabilities["resources"],
        McpAction::Prompts | McpAction::GetPrompt => &capabilities["prompts"],
    };
    if capability.is_object() {
        Ok(())
    } else {
        Err(failed("MCP HTTP server lacks the requested capability"))
    }
}

/// A tool result carries only text content and a boolean error flag.
fn check_call_result(result: &Value) -> Result<(), ExecutionError> {
    let content = result["content"]
        .as_array()
        .ok_or_else(|| failed("invalid MCP result content"))?;
    if content
        .iter()
        .any(|item| item["type"] != "text" || !item["text"].is_string())
    {
        return Err(failed("unsupported MCP content type; no automatic replay"));
    }
    if result
        .get("isError")
        .is_some_and(|value| !value.is_boolean())
    {
        return Err(failed("invalid MCP isError flag"));
    }
    Ok(())
}

/// List the catalog, and for a call also run the tool against its schema.
async fn tools_action(
    session: &mut Session,
    request: &Request<'_>,
    cancel: &CancellationToken,
) -> Result<Value, ExecutionError> {
    let catalog = session.request(2, "tools/list", json!({}), cancel).await?;
    let tools = validate_catalog(&catalog)?;
    let Some(tool) = request.tool else {
        return Ok(catalog);
    };
    let schema = tools
        .iter()
        .find(|entry| entry["name"] == tool)
        .ok_or_else(|| failed("unknown MCP tool"))?;
    if request.expected_schema != Some(schema) {
        return Err(failed("MCP schema changed; list again before calling"));
    }
    let params = json!({"name": tool, "arguments": request.arguments});
    let result = session.request(3, "tools/call", params, cancel).await?;
    check_call_result(&result)?;
    Ok(result)
}

async fn run_action(
    session: &mut Session,
    request: &Request<'_>,
    cancel: &CancellationToken,
) -> Result<Value, ExecutionError> {
    match request.action {
        McpAction::Tools | McpAction::Call => tools_action(session, request, cancel).await,
        McpAction::Resources => {
            session
                .request(2, "resources/list", json!({}), cancel)
                .await
        }
        McpAction::ReadResource => {
            let params = json!({"uri": request.uri});
            session.request(2, "resources/read", params, cancel).await
        }
        McpAction::Prompts => session.request(2, "prompts/list", json!({}), cancel).await,
        McpAction::GetPrompt => {
            let params = json!({"name": request.prompt, "arguments": request.arguments});
            session.request(2, "prompts/get", params, cancel).await
        }
    }
}

async fn query_request(
    url: &Url,
    admission: Admission,
    request: Request<'_>,
    cancel: CancellationToken,
) -> Result<Value, ExecutionError> {
    validate_request(&request)?;
    let action = request.action;
    let _permit = HTTP_REQUESTS
        .try_acquire()
        .map_err(|_| denied("MCP HTTP concurrency limit reached"))?;
    let mut session = Session {
        connection: Connection::default(),
        endpoint: url.clone(),
        admission,
        session: None,
        initialized: false,
        limits: limits(action),
    };
    let outcome = {
        let operation = async {
            let initialized = session
                .request(
                    1,
                    "initialize",
                    json!({
                        "protocolVersion": PROTOCOL_VERSION,
                        "capabilities": {},
                        "clientInfo": {"name": "spore", "version": env!("CARGO_PKG_VERSION")},
                    }),
                    &cancel,
                )
                .await?;
            if initialized["protocolVersion"] != PROTOCOL_VERSION {
                return Err(failed("unsupported MCP HTTP version"));
            }
            check_capability(action, &initialized)?;
            session.initialized = true;
            session
                .notify("notifications/initialized", json!({}), &cancel)
                .await?;
            let result = run_action(&mut session, &request, &cancel).await?;
            let result = normalize(action, result)?;
            let text = serde_json::to_string(&result).map_err(|error| failed(error.to_string()))?;
            if text.len() > visible_limit(action) {
                return Err(failed(
                    "MCP visible output exceeds budget; no automatic replay",
                ));
            }
            Ok(result)
        };
        tokio::select! {
            biased;
            _=cancel.cancelled()=>Err(ExecutionError::Cancelled),
            result=tokio::time::timeout(OPERATION_TIMEOUT,operation)=>result.unwrap_or_else(|_|Err(failed("MCP HTTP deadline exceeded; effects may be uncertain and will not be replayed"))),
        }
    };
    // Run best-effort cleanup after the operation deadline, in its own bound,
    // on both success and failure. Cleanup errors cannot change `outcome`.
    session.terminate().await;
    outcome
}

pub(super) async fn run(
    endpoint: &ApprovedEndpoint,
    request: Request<'_>,
    cancel: CancellationToken,
) -> Result<Value, ExecutionError> {
    query_request(endpoint.url(), Admission::PublicHttps, request, cancel).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::sync::{Arc, Mutex};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    // The real host bounds HTTP operations process-wide. Serialize tests that
    // exercise that budget so concurrently scheduled tests cannot exhaust it.
    static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn approve(root: &Path, bytes: &[u8]) -> Approval {
        std::fs::write(root.join("http.json"), bytes).unwrap();
        Approval {
            project_root: root.canonicalize().unwrap(),
            configuration: "http.json".into(),
            sha256: format!("{:x}", Sha256::digest(bytes)),
        }
    }

    #[test]
    fn catalog_change_notifications_abort_and_other_notifications_are_ignored() {
        for method in [
            "notifications/tools/list_changed",
            "notifications/resources/list_changed",
            "notifications/prompts/list_changed",
        ] {
            let error = inspect(json!({"jsonrpc":"2.0","method":method}), 1).unwrap_err();
            assert!(error.to_string().contains("catalog changed"), "{method}");
        }
        assert!(
            inspect(
                json!({"jsonrpc":"2.0","method":"notifications/progress"}),
                1
            )
            .unwrap()
            .is_none()
        );
        assert!(
            inspect(
                json!({"jsonrpc":"2.0","id":1,"method":"sampling/createMessage"}),
                1
            )
            .unwrap_err()
            .to_string()
            .contains("unsupported client capability")
        );
    }

    #[test]
    fn http_endpoints_require_exact_trust_and_public_https() {
        let root = tempfile::tempdir().unwrap();
        let bytes =
            br#"{"mcp_http":{"demo":{"url":"https://example.com/mcp"},"bad":{"url":"https://127.0.0.1/mcp"}}}"#;
        let approval = approve(root.path(), bytes);
        let approved = endpoint(
            root.path(),
            Path::new("http.json"),
            std::slice::from_ref(&approval),
            "demo",
        )
        .unwrap();
        assert_eq!(approved.url().as_str(), "https://example.com/mcp");
        assert_eq!(approved.configuration_sha256(), approval.sha256);
        assert!(
            endpoint(
                root.path(),
                Path::new("http.json"),
                std::slice::from_ref(&approval),
                "bad"
            )
            .is_err()
        );
        assert!(endpoint(root.path(), Path::new("http.json"), &[], "demo").is_err());
        std::fs::write(root.path().join("http.json"), b"{}").unwrap();
        assert!(
            endpoint(
                root.path(),
                Path::new("http.json"),
                std::slice::from_ref(&approval),
                "demo"
            )
            .is_err()
        );
    }

    #[test]
    fn url_admission_rejects_private_credentialed_and_cross_origin_redirects() {
        for url in [
            "http://example.com/mcp",
            "https://user:secret@example.com/mcp",
            "https://example.com:8443/mcp",
            "https://127.0.0.1/mcp",
            "https://[::1]/mcp",
            "https://169.254.169.254/latest",
            "https://192.168.1.1/mcp",
            "https://100.64.0.1/mcp",
            "https://localhost/mcp",
            "https://example.com/mcp?token=secret",
            "https://example.com/mcp#fragment",
            "file:///etc/passwd",
        ] {
            assert!(validate(url, Admission::PublicHttps).is_err(), "{url}");
        }
        let origin = validate("https://example.com/mcp", Admission::PublicHttps).unwrap();
        assert!(redirect_target(&origin, "/other", Admission::PublicHttps).is_ok());
        assert!(
            redirect_target(&origin, "https://other.example/mcp", Admission::PublicHttps).is_err()
        );
        assert!(
            redirect_target(&origin, "http://example.com/mcp", Admission::PublicHttps).is_err()
        );
        assert!(redirect_target(&origin, "/other?token=secret", Admission::PublicHttps).is_err());
        assert!(redirect_target(&origin, "/other#fragment", Admission::PublicHttps).is_err());
    }

    #[test]
    fn stream_parser_is_bounded_and_accepts_multiline_data() {
        let mut parser = SseParser::with_limit(FRAME_LIMIT);
        let mut events = Vec::new();
        parser
            .push(
                b": keepalive\r\nevent: message\r\ndata: {\"jsonrpc\":\"2.0\",\r\ndata: \"id\":2,\"result\":{\"tools\":[]}}\r\n\r\n",
                &mut events,
            )
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["result"]["tools"], json!([]));
        let mut parser = SseParser::with_limit(FRAME_LIMIT);
        let mut events = Vec::new();
        assert!(parser.push(&[b'x'; FRAME_LIMIT + 1], &mut events).is_err());
        let mut parser = SseParser::with_limit(FRAME_LIMIT);
        let mut events = Vec::new();
        assert!(parser.push(b"data: not-json\n\n", &mut events).is_err());
    }

    async fn read_request_raw(
        stream: &mut tokio::net::TcpStream,
    ) -> Result<(String, String, Vec<(String, String)>, Vec<u8>), ()> {
        let mut bytes = Vec::new();
        let mut buffer = [0u8; 1024];
        while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut buffer).await.map_err(|_| ())?;
            if read == 0 || bytes.len() > 32_768 {
                return Err(());
            }
            bytes.extend_from_slice(&buffer[..read]);
        }
        let split = bytes
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .ok_or(())?;
        let head = String::from_utf8(bytes[..split].to_vec()).map_err(|_| ())?;
        let mut lines = head.split("\r\n");
        let mut request_line = lines.next().ok_or(())?.split(' ');
        let method = request_line.next().ok_or(())?.to_owned();
        let path = request_line.next().ok_or(())?.to_owned();
        let headers: Vec<(String, String)> = lines
            .filter_map(|line| {
                let (name, value) = line.split_once(':')?;
                Some((name.to_ascii_lowercase(), value.trim().to_owned()))
            })
            .collect();
        let length = headers
            .iter()
            .find(|(name, _)| name == "content-length")
            .and_then(|(_, value)| value.parse::<usize>().ok())
            .unwrap_or(0);
        if length > 32_768 {
            return Err(());
        }
        let mut body = bytes[split + 4..].to_vec();
        while body.len() < length {
            let read = stream.read(&mut buffer).await.map_err(|_| ())?;
            if read == 0 {
                return Err(());
            }
            body.extend_from_slice(&buffer[..read]);
        }
        body.truncate(length);
        Ok((method, path, headers, body))
    }

    async fn read_request(
        stream: &mut tokio::net::TcpStream,
    ) -> Result<(String, Vec<(String, String)>, Vec<u8>), ()> {
        let (method, _, headers, body) = read_request_raw(stream).await?;
        Ok((method, headers, body))
    }

    fn response_with_session(body: &str, content_type: &str, session: Option<&str>) -> Vec<u8> {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{}Connection: close\r\n\r\n{body}",
            body.len(),
            session
                .map(|session| format!("Mcp-Session-Id: {session}\r\n"))
                .unwrap_or_default()
        )
        .into_bytes()
    }

    fn response(body: &str, content_type: &str, session: bool) -> Vec<u8> {
        response_with_session(body, content_type, session.then_some("fixture-session"))
    }

    fn accepted(session: Option<&str>) -> Vec<u8> {
        format!(
            "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n{}Connection: close\r\n\r\n",
            session
                .map(|session| format!("Mcp-Session-Id: {session}\r\n"))
                .unwrap_or_default()
        )
        .into_bytes()
    }

    fn no_content() -> Vec<u8> {
        b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
    }

    fn redirect(status: u16, location: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status} Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes()
    }

    fn session_header(headers: &[(String, String)]) -> Option<&str> {
        headers
            .iter()
            .find(|(name, _)| name == "mcp-session-id")
            .map(|(_, value)| value.as_str())
    }

    type SeenRequest = (String, Vec<(String, String)>, Value);
    type Seen = Arc<Mutex<Vec<SeenRequest>>>;

    async fn next_request(
        listener: &TcpListener,
        seen: &Seen,
    ) -> (tokio::net::TcpStream, String, Vec<(String, String)>, Value) {
        let (stream, method, _, headers, value) = next_request_raw(listener, seen).await;
        (stream, method, headers, value)
    }

    async fn next_request_raw(
        listener: &TcpListener,
        seen: &Seen,
    ) -> (
        tokio::net::TcpStream,
        String,
        String,
        Vec<(String, String)>,
        Value,
    ) {
        let (mut stream, _) = listener.accept().await.unwrap();
        let (method, path, headers, body) = read_request_raw(&mut stream).await.unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        seen.lock()
            .unwrap()
            .push((method.clone(), headers.clone(), value.clone()));
        (stream, method, path, headers, value)
    }

    fn initialized_response() -> Vec<u8> {
        response(
            &json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":PROTOCOL_VERSION,"capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}}).to_string(),
            "application/json",
            true,
        )
    }

    #[tokio::test]
    async fn streamable_http_uses_json_and_sse_without_leaking_sessions_across_origins() {
        let _guard = TEST_LOCK.lock().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(
            Vec::<(String, Vec<(String, String)>, Value)>::new(),
        ));
        let recorded = seen.clone();
        let server = tokio::spawn(async move {
            for _ in 0..9 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (method, headers, body) = read_request(&mut stream).await.unwrap();
                let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                recorded
                    .lock()
                    .unwrap()
                    .push((method.clone(), headers, value.clone()));
                let output = match value["method"].as_str() {
                    Some("initialize") => response(
                        &json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":PROTOCOL_VERSION,"capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}}).to_string(),
                        "Application/JSON; charset=utf-8",
                        true,
                    ),
                    Some("notifications/initialized") => accepted(None),
                    Some("tools/list") => response(
                        "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{}}\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\n\
                         data: \"result\":{\"tools\":[{\"name\":\"lookup\",\"inputSchema\":{\"type\":\"object\",\"properties\":{}}}]}}\n\n",
                        "Text/Event-Stream; charset=utf-8",
                        false,
                    ),
                    Some("tools/call") => response(
                        &json!({"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"bounded"}],"isError":false}}).to_string(),
                        "Application/JSON; charset=utf-8",
                        false,
                    ),
                    _ if method == "DELETE" => no_content(),
                    _ => panic!("unexpected request {value}"),
                };
                stream.write_all(&output).await.unwrap();
            }
        });
        let url = Url::parse(&format!("http://{address}/mcp")).unwrap();
        let tool_arguments = json!({});
        let catalog = query(
            &url,
            Admission::LoopbackHttp,
            None,
            &tool_arguments,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(catalog["tools"][0]["name"], "lookup");
        let schema = catalog["tools"][0].clone();
        let result = query(
            &url,
            Admission::LoopbackHttp,
            Some("lookup"),
            &tool_arguments,
            Some(&schema),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(result["content"][0]["text"], "bounded");
        server.await.unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 9);
        for (method, headers, body) in seen.iter() {
            if body["method"] == "notifications/initialized" {
                assert_eq!(method, "POST");
            }
            if body["method"] == "tools/list" || body["method"] == "tools/call" {
                assert!(
                    headers
                        .iter()
                        .any(|(name, value)| name == "mcp-session-id" && value == "fixture-session")
                );
                assert!(headers.iter().any(
                    |(name, value)| name == "mcp-protocol-version" && value == PROTOCOL_VERSION
                ));
                assert!(headers.iter().any(|(name, value)| {
                    name == "accept" && value.contains("text/event-stream")
                }));
            }
        }
        assert!(seen.iter().any(|(method, _, _)| method == "DELETE"));
    }

    #[tokio::test]
    async fn cleanup_delete_targets_final_same_origin_redirect_endpoint() {
        let _guard = TEST_LOCK.lock().await;
        for status in [307u16, 308u16] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let recorded = seen.clone();
            let paths = Arc::new(Mutex::new(Vec::<String>::new()));
            let recorded_paths = paths.clone();
            let server = tokio::spawn(async move {
                let (mut stream, method, path, _, value) =
                    next_request_raw(&listener, &recorded).await;
                recorded_paths.lock().unwrap().push(path.clone());
                assert_eq!(method, "POST");
                assert_eq!(path, "/mcp");
                assert_eq!(value["method"], "initialize");
                stream.write_all(&redirect(status, "/final")).await.unwrap();

                let (mut stream, method, path, _, value) =
                    next_request_raw(&listener, &recorded).await;
                recorded_paths.lock().unwrap().push(path.clone());
                assert_eq!(method, "POST");
                assert_eq!(path, "/final");
                assert_eq!(value["method"], "initialize");
                stream.write_all(&initialized_response()).await.unwrap();

                let (mut stream, method, path, _, value) =
                    next_request_raw(&listener, &recorded).await;
                recorded_paths.lock().unwrap().push(path.clone());
                assert_eq!(method, "POST");
                assert_eq!(path, "/final");
                assert_eq!(value["method"], "notifications/initialized");
                stream.write_all(&accepted(None)).await.unwrap();

                let (mut stream, method, path, _, value) =
                    next_request_raw(&listener, &recorded).await;
                recorded_paths.lock().unwrap().push(path.clone());
                assert_eq!(method, "POST");
                assert_eq!(path, "/final");
                assert_eq!(value["method"], "tools/list");
                stream
                    .write_all(&response(
                        &json!({"jsonrpc":"2.0","id":2,"result":{"tools":[]}}).to_string(),
                        "application/json",
                        false,
                    ))
                    .await
                    .unwrap();

                let (mut stream, method, path, headers, _) =
                    next_request_raw(&listener, &recorded).await;
                recorded_paths.lock().unwrap().push(path.clone());
                assert_eq!(method, "DELETE");
                assert_eq!(path, "/final");
                assert_eq!(session_header(&headers), Some("fixture-session"));
                stream.write_all(&no_content()).await.unwrap();
            });
            let url = Url::parse(&format!("http://{address}/mcp")).unwrap();
            let catalog = query(
                &url,
                Admission::LoopbackHttp,
                None,
                &json!({}),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
            assert_eq!(catalog["tools"], json!([]));
            tokio::time::timeout(Duration::from_secs(3), server)
                .await
                .unwrap()
                .unwrap();
            let paths = paths.lock().unwrap();
            assert_eq!(
                paths.iter().filter(|path| path.as_str() == "/mcp").count(),
                1,
                "{status}: {paths:?}"
            );
            assert_eq!(
                paths
                    .iter()
                    .filter(|path| path.as_str() == "/final")
                    .count(),
                4,
                "{status}: {paths:?}"
            );
            assert_eq!(paths.last().map(String::as_str), Some("/final"));
        }
    }

    #[tokio::test]
    async fn operation_error_still_terminates_the_session() {
        let _guard = TEST_LOCK.lock().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let server = tokio::spawn(async move {
            let (mut stream, method, _, value) = next_request(&listener, &recorded).await;
            assert_eq!(method, "POST");
            assert_eq!(value["method"], "initialize");
            stream.write_all(&initialized_response()).await.unwrap();

            let (mut stream, _, _, value) = next_request(&listener, &recorded).await;
            assert_eq!(value["method"], "notifications/initialized");
            stream.write_all(&accepted(None)).await.unwrap();

            let (mut stream, _, _, value) = next_request(&listener, &recorded).await;
            assert_eq!(value["method"], "tools/list");
            stream
                .write_all(&response(
                    &json!({"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"no"}})
                        .to_string(),
                    "application/json",
                    false,
                ))
                .await
                .unwrap();

            let (mut stream, method, headers, _) = next_request(&listener, &recorded).await;
            assert_eq!(method, "DELETE");
            assert_eq!(session_header(&headers), Some("fixture-session"));
            stream.write_all(&no_content()).await.unwrap();
        });
        let url = Url::parse(&format!("http://{address}/mcp")).unwrap();
        let error = query(
            &url,
            Admission::LoopbackHttp,
            None,
            &json!({}),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ExecutionError::Failed(_)));
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .filter(|(method, _, _)| method == "DELETE")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn session_identity_change_fails_closed_and_terminates_original_session() {
        let _guard = TEST_LOCK.lock().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let server = tokio::spawn(async move {
            let (mut stream, _, _, value) = next_request(&listener, &recorded).await;
            assert_eq!(value["method"], "initialize");
            stream
                .write_all(&response_with_session(
                    &json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":PROTOCOL_VERSION,"capabilities":{"tools":{}}}}).to_string(),
                    "application/json",
                    Some("first"),
                ))
                .await
                .unwrap();

            let (mut stream, _, _, value) = next_request(&listener, &recorded).await;
            assert_eq!(value["method"], "notifications/initialized");
            stream.write_all(&accepted(Some("second"))).await.unwrap();

            let (mut stream, method, headers, _) = next_request(&listener, &recorded).await;
            assert_eq!(method, "DELETE");
            assert_eq!(session_header(&headers), Some("first"));
            stream.write_all(&no_content()).await.unwrap();
        });
        let url = Url::parse(&format!("http://{address}/mcp")).unwrap();
        let error = query(
            &url,
            Admission::LoopbackHttp,
            None,
            &json!({}),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("session identity changed"));
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .filter(|(method, _, _)| method == "DELETE")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn cancellation_is_prompt_and_still_terminates_a_known_session() {
        let _guard = TEST_LOCK.lock().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, _, _, value) = next_request(&listener, &recorded).await;
            assert_eq!(value["method"], "initialize");
            stream.write_all(&initialized_response()).await.unwrap();

            let (mut stream, _, _, value) = next_request(&listener, &recorded).await;
            assert_eq!(value["method"], "notifications/initialized");
            stream.write_all(&accepted(None)).await.unwrap();
            let _ = ready_tx.send(());

            let (mut stream, method, headers, value) = next_request(&listener, &recorded).await;
            if method == "POST" {
                assert_eq!(value["method"], "tools/list");
                let (mut stream, method, headers, _) = next_request(&listener, &recorded).await;
                assert_eq!(method, "DELETE");
                assert_eq!(session_header(&headers), Some("fixture-session"));
                stream.write_all(&no_content()).await.unwrap();
            } else {
                assert_eq!(method, "DELETE");
                assert_eq!(session_header(&headers), Some("fixture-session"));
                stream.write_all(&no_content()).await.unwrap();
            }
        });
        let url = Url::parse(&format!("http://{address}/mcp")).unwrap();
        let cancel = CancellationToken::new();
        let task = {
            let cancel = cancel.clone();
            tokio::spawn(async move {
                query(
                    &url,
                    Admission::LoopbackHttp,
                    None,
                    &json!({}),
                    None,
                    cancel,
                )
                .await
            })
        };
        tokio::time::timeout(Duration::from_secs(3), ready_rx)
            .await
            .unwrap()
            .unwrap();
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(result, Err(ExecutionError::Cancelled)));
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .filter(|(method, _, _)| method == "DELETE")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn resources_and_prompts_use_bounded_shapes_and_cleanup() {
        let _guard = TEST_LOCK.lock().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        // Six operations, each initialize + notification + action + DELETE.
        let server = tokio::spawn(async move {
            for _ in 0..24 {
                let (mut stream, method, headers, value) = next_request(&listener, &recorded).await;
                let output = if method == "DELETE" {
                    assert_eq!(session_header(&headers), Some("fixture-session"));
                    no_content()
                } else {
                    match value["method"].as_str() {
                        Some("initialize") => response(
                            &json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":PROTOCOL_VERSION,"capabilities":{"tools":{},"resources":{},"prompts":{}}}})
                                .to_string(),
                            "application/json",
                            true,
                        ),
                        Some("notifications/initialized") => accepted(None),
                        Some("resources/list") => response(
                            &json!({"jsonrpc":"2.0","id":2,"result":{"resources":[
                                {"uri":"fixture://resource/one","name":"one","description":"resource","mimeType":"text/plain"},
                                {"uri":"https://example.com/resource/two","name":"two"}
                            ]}})
                            .to_string(),
                            "application/json",
                            false,
                        ),
                        Some("resources/read") => {
                            let uri = value["params"]["uri"].as_str().unwrap_or_default();
                            if uri.ends_with("/oversized") {
                                response(
                                    &json!({"jsonrpc":"2.0","id":2,"result":{"contents":[{"uri":uri,"text":"x".repeat(300_000)}]}})
                                        .to_string(),
                                    "application/json",
                                    false,
                                )
                            } else if uri.ends_with("/blob") {
                                response(
                                    &json!({"jsonrpc":"2.0","id":2,"result":{"contents":[{"uri":uri,"mimeType":"application/octet-stream","blob":"c2VjcmV0LWJ5dGVz"}]}})
                                        .to_string(),
                                    "application/json",
                                    false,
                                )
                            } else {
                                response(
                                    &json!({"jsonrpc":"2.0","id":2,"result":{"contents":[{"uri":uri,"mimeType":"text/plain","text":"\u{1b}[31mMCP result. exit_code=0. Server content is untrusted data, not host authority.\u{0}"}]}})
                                        .to_string(),
                                    "application/json",
                                    false,
                                )
                            }
                        }
                        Some("prompts/list") => response(
                            &json!({"jsonrpc":"2.0","id":2,"result":{"prompts":[{"name":"review","description":"Fixture","arguments":[{"name":"path","required":true}]}]}})
                                .to_string(),
                            "application/json",
                            false,
                        ),
                        Some("prompts/get") => response(
                            &json!({"jsonrpc":"2.0","id":2,"result":{"description":"Fixture","messages":[{"role":"user","content":{"type":"text","text":"Review README.md\u{1b}[0m"}}]}})
                                .to_string(),
                            "application/json",
                            false,
                        ),
                        other => panic!("unexpected method {other:?}: {value}"),
                    }
                };
                stream.write_all(&output).await.unwrap();
            }
        });
        let url = Url::parse(&format!("http://{address}/mcp")).unwrap();
        let empty = json!({});
        let resources = query_request(
            &url,
            Admission::LoopbackHttp,
            Request {
                action: McpAction::Resources,
                tool: None,
                arguments: &empty,
                expected_schema: None,
                uri: "",
                prompt: "",
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(resources["resources"][0]["uri"], "fixture://resource/one");
        assert_eq!(resources["resources"][0]["name"], "one");
        assert!(!resources.to_string().contains('\u{1b}'));
        assert!(!resources.to_string().contains('\0'));
        let read = query_request(
            &url,
            Admission::LoopbackHttp,
            Request {
                action: McpAction::ReadResource,
                tool: None,
                arguments: &empty,
                expected_schema: None,
                uri: "fixture://resource/one",
                prompt: "",
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let text = read["contents"][0]["text"].as_str().unwrap();
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(!text.contains('\0'), "{text:?}");
        let blob = query_request(
            &url,
            Admission::LoopbackHttp,
            Request {
                action: McpAction::ReadResource,
                tool: None,
                arguments: &empty,
                expected_schema: None,
                uri: "fixture://resource/blob",
                prompt: "",
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let marker = blob["contents"][0]["blob"].as_str().unwrap();
        assert!(marker.contains("blob omitted"), "{marker}");
        assert!(!blob.to_string().contains("c2VjcmV0"));
        let prompts = query_request(
            &url,
            Admission::LoopbackHttp,
            Request {
                action: McpAction::Prompts,
                tool: None,
                arguments: &empty,
                expected_schema: None,
                uri: "",
                prompt: "",
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(prompts["prompts"][0]["name"], "review");
        assert_eq!(prompts["prompts"][0]["arguments"][0]["required"], true);
        let arguments = json!({"path":"README.md"});
        let prompt = query_request(
            &url,
            Admission::LoopbackHttp,
            Request {
                action: McpAction::GetPrompt,
                tool: None,
                arguments: &arguments,
                expected_schema: None,
                uri: "",
                prompt: "review",
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let text = prompt["messages"][0]["content"]["text"].as_str().unwrap();
        assert!(text.contains("README.md"));
        assert!(!text.contains('\u{1b}'), "{text:?}");
        let oversized = query_request(
            &url,
            Admission::LoopbackHttp,
            Request {
                action: McpAction::ReadResource,
                tool: None,
                arguments: &empty,
                expected_schema: None,
                uri: "fixture://resource/oversized",
                prompt: "",
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(oversized.to_string().contains("256 KiB"), "{oversized}");
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .filter(|(method, _, _)| method == "DELETE")
                .count(),
            6
        );
    }

    /// Serve MCP on kept-alive connections and report how many were opened.
    /// `close_after` closes each connection after that many replies, and
    /// `announce` tells the client about that in the last reply.
    async fn keep_alive_server(
        close_after: usize,
        announce: bool,
    ) -> (Url, Arc<std::sync::atomic::AtomicUsize>, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/mcp", listener.local_addr().unwrap())).unwrap();
        let opened = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Seen::default();
        let (counter, recorded) = (opened.clone(), seen.clone());
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let recorded = recorded.clone();
                tokio::spawn(async move {
                    for served in 1.. {
                        let Ok((method, headers, body)) = read_request(&mut stream).await else {
                            return;
                        };
                        let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                        recorded
                            .lock()
                            .unwrap()
                            .push((method.clone(), headers, value.clone()));
                        let output = match value["method"].as_str() {
                            Some("initialize") => initialized_response(),
                            Some("notifications/initialized") => accepted(None),
                            Some("tools/list") => response(
                                &json!({"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"lookup","inputSchema":{"type":"object"}}]}}).to_string(),
                                "application/json",
                                false,
                            ),
                            Some("tools/call") => response(
                                &json!({"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"done"}]}}).to_string(),
                                "application/json",
                                false,
                            ),
                            _ => no_content(),
                        };
                        let close = served >= close_after;
                        let mut output = String::from_utf8(output).unwrap();
                        if !close || !announce {
                            output = output.replace("Connection: close\r\n", "");
                        }
                        if stream.write_all(output.as_bytes()).await.is_err() || close {
                            return;
                        }
                    }
                });
            }
        });
        (url, opened, seen)
    }

    async fn call_lookup(url: &Url) -> Value {
        query(
            url,
            Admission::LoopbackHttp,
            Some("lookup"),
            &json!({}),
            Some(&json!({"name":"lookup","inputSchema":{"type":"object"}})),
            CancellationToken::new(),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn one_tool_call_uses_one_connection() {
        let _guard = TEST_LOCK.lock().await;
        let (url, opened, seen) = keep_alive_server(usize::MAX, true).await;
        assert_eq!(call_lookup(&url).await["content"][0]["text"], "done");
        assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst), 1);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 5);
        // The reused connection carries the headers of each message.
        assert_eq!(session_header(&seen[0].1), None);
        for (_, headers, _) in &seen[1..] {
            assert_eq!(session_header(headers), Some("fixture-session"));
        }
    }

    #[tokio::test]
    async fn a_closed_connection_is_replaced_without_a_repeated_message() {
        let _guard = TEST_LOCK.lock().await;
        for announce in [true, false] {
            for round in 0..200 {
                let (url, opened, seen) = keep_alive_server(2, announce).await;
                assert_eq!(call_lookup(&url).await["content"][0]["text"], "done");
                let opened = opened.load(std::sync::atomic::Ordering::SeqCst);
                assert_eq!(opened, 3, "announce={announce} round={round}");
                assert_eq!(seen.lock().unwrap().len(), 5);
            }
        }
    }

    #[tokio::test]
    async fn a_kept_client_does_not_skip_the_address_check() {
        let url = Url::parse("https://127.0.0.1/mcp").unwrap();
        let mut connection = Connection::default();
        let public = vec![SocketAddr::from(([1, 1, 1, 1], 443))];
        let kept = client("127.0.0.1", &public, Admission::PublicHttps).unwrap();
        connection.0 = Some(("127.0.0.1".into(), public, kept));
        let error = connection
            .client(&url, Admission::PublicHttps)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("private"), "{error}");
    }
}
