use crate::{ExecutionError, ExecutionOutput, ExecutionProfile, McpAction, Operation};
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::AsyncWriteExt,
    process::{ChildStdin, ChildStdout, Command},
};
use tokio_util::sync::CancellationToken;

const REQUEST_LIMIT: usize = 32_768;
const TOOL_FRAME_LIMIT: usize = 65_536;
const TOOL_RESPONSE_LIMIT: usize = 262_144;
const LARGE_FRAME_LIMIT: usize = 524_288;
const LARGE_RESPONSE_LIMIT: usize = 786_432;
const MESSAGE_LIMIT: usize = 64;
const TOOL_LIMIT: usize = 32;
const RESOURCE_LIMIT: usize = 200;
const RESOURCE_CONTENT_LIMIT: usize = 32;
const PROMPT_LIMIT: usize = 200;
const PROMPT_ARGUMENT_LIMIT: usize = 64;
const PROMPT_MESSAGE_LIMIT: usize = 16;
const RESOURCE_TEXT_LIMIT: usize = 262_144;
const RESOURCE_VISIBLE_LIMIT: usize = 300_000;
const PROMPT_MESSAGE_BYTES: usize = 32_768;
const PROMPT_TEXT_LIMIT: usize = 65_536;
const PROMPT_VISIBLE_LIMIT: usize = 80_000;
const LIST_VISIBLE_LIMIT: usize = 262_144;
const URI_LIMIT: usize = 2_048;
const ARGUMENT_BYTES: usize = 16_000;
const NAME_LIMIT: usize = 256;
const DESCRIPTION_LIMIT: usize = 1_024;

fn failed(message: impl Into<String>) -> ExecutionError {
    ExecutionError::Failed(message.into())
}

fn denied(message: impl Into<String>) -> ExecutionError {
    ExecutionError::Denied(message.into())
}

async fn send(input: &mut ChildStdin, value: Value) -> Result<(), ExecutionError> {
    let mut bytes = serde_json::to_vec(&value).map_err(|error| failed(error.to_string()))?;
    if bytes.len() > REQUEST_LIMIT {
        return Err(failed("MCP request exceeds budget"));
    }
    bytes.push(b'\n');
    input.write_all(&bytes).await?;
    input.flush().await?;
    Ok(())
}

struct Wire {
    output: tokio::io::BufReader<ChildStdout>,
    remaining: usize,
    frame_limit: usize,
    messages: usize,
}

impl Wire {
    /// Send one request and wait for the response with the same id.
    async fn request(
        &mut self,
        input: &mut ChildStdin,
        id: u64,
        method: &str,
        params: Value,
    ) -> Result<Value, ExecutionError> {
        send(
            input,
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )
        .await?;
        self.response(input, id).await
    }

    /// Read one newline-terminated frame within the byte budgets. The reader is
    /// buffered, so a large frame costs a few reads and not one read per byte.
    /// A frame holds at most `frame_limit - 1` bytes before its newline, and the
    /// newline counts against `remaining`.
    async fn read_frame(&mut self) -> Result<Vec<u8>, ExecutionError> {
        use tokio::io::AsyncBufReadExt;
        let mut bytes = Vec::new();
        loop {
            if bytes.len() >= self.frame_limit || self.remaining == 0 {
                return Err(failed("MCP response budget exceeded"));
            }
            let available = self.output.fill_buf().await?;
            if available.is_empty() {
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
            }
            let take = available
                .len()
                .min(self.remaining)
                .min(self.frame_limit - bytes.len());
            match available[..take].iter().position(|byte| *byte == b'\n') {
                Some(index) => {
                    bytes.extend_from_slice(&available[..index]);
                    self.output.consume(index + 1);
                    self.remaining -= index + 1;
                    return Ok(bytes);
                }
                None => {
                    bytes.extend_from_slice(&available[..take]);
                    self.output.consume(take);
                    self.remaining -= take;
                }
            }
        }
    }

    async fn response(&mut self, input: &mut ChildStdin, id: u64) -> Result<Value, ExecutionError> {
        loop {
            self.messages += 1;
            if self.messages > MESSAGE_LIMIT {
                return Err(failed("MCP message limit exceeded"));
            }
            let bytes = self.read_frame().await?;
            let value: Value = serde_json::from_slice(&bytes)
                .map_err(|error| failed(format!("invalid MCP JSON: {error}")))?;
            if value["jsonrpc"] != "2.0" || !value.is_object() {
                return Err(failed("invalid MCP envelope"));
            }
            if value.get("method").is_some() {
                reject_server_message(input, &value).await?;
                continue;
            }
            if value["id"] != id {
                return Err(failed("unexpected MCP response identity"));
            }
            if value.get("error").is_some() {
                return Err(failed("MCP server rejected request; no automatic replay"));
            }
            return value
                .get("result")
                .cloned()
                .ok_or_else(|| failed("MCP response lacks result"));
        }
    }
}

/// Answer a server request with a refusal. A list change during a call is an
/// error. Other notifications are ignored.
async fn reject_server_message(
    input: &mut ChildStdin,
    value: &Value,
) -> Result<(), ExecutionError> {
    if let Some(request) = value.get("id") {
        send(input,json!({"jsonrpc":"2.0","id":request,"error":{"code":-32601,"message":"client capability is not supported"}})).await?;
        return Ok(());
    }
    if matches!(
        value["method"].as_str(),
        Some(
            "notifications/tools/list_changed"
                | "notifications/resources/list_changed"
                | "notifications/prompts/list_changed"
        )
    ) {
        return Err(failed("MCP catalog changed during request"));
    }
    Ok(())
}

fn limits(action: McpAction) -> (usize, usize, usize) {
    match action {
        McpAction::Tools | McpAction::Call => (TOOL_FRAME_LIMIT, TOOL_RESPONSE_LIMIT, 24_000),
        McpAction::Resources | McpAction::Prompts => {
            (LARGE_FRAME_LIMIT, LARGE_RESPONSE_LIMIT, LIST_VISIBLE_LIMIT)
        }
        McpAction::ReadResource => (
            LARGE_FRAME_LIMIT,
            LARGE_RESPONSE_LIMIT,
            RESOURCE_VISIBLE_LIMIT,
        ),
        McpAction::GetPrompt => (LARGE_FRAME_LIMIT, TOOL_RESPONSE_LIMIT, PROMPT_VISIBLE_LIMIT),
    }
}

/// Strip terminal control sequences and non-printing control characters.
/// Newlines and tabs remain; carriage returns normalize to newlines.
/// Skip the escape sequence that follows an ESC character.
fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.peek().copied() {
        Some('[') => {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        }
        Some(']') => {
            chars.next();
            while let Some(next) = chars.next() {
                if next == '\u{7}' {
                    break;
                }
                if next == '\u{1b}' && chars.peek() == Some(&'\\') {
                    chars.next();
                    break;
                }
            }
        }
        Some('(') | Some(')') => {
            chars.next();
            chars.next();
        }
        Some(_) => {
            chars.next();
        }
        None => {}
    }
}

fn sanitize_text(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\u{1b}' => skip_escape(&mut chars),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                output.push('\n');
            }
            '\n' | '\t' => output.push(ch),
            ch if ch.is_control() => output.push('\u{FFFD}'),
            ch => output.push(ch),
        }
    }
    output
}

fn bounded_string(
    value: &Value,
    label: &str,
    limit: usize,
    required: bool,
) -> Result<Option<String>, ExecutionError> {
    match value {
        Value::String(text) => {
            if text.len() > limit || text.chars().any(char::is_control) {
                return Err(failed(format!("invalid MCP {label}")));
            }
            Ok(Some(sanitize_text(text)))
        }
        Value::Null if !required => Ok(None),
        _ if !required => Err(failed(format!("invalid MCP {label}"))),
        _ => Err(failed(format!("invalid MCP {label}"))),
    }
}

fn valid_uri(uri: &str) -> Result<(), ExecutionError> {
    if uri.is_empty()
        || uri.len() > URI_LIMIT
        || uri.chars().any(char::is_control)
        || uri.contains('#')
    {
        return Err(denied("invalid bounded MCP resource URI"));
    }
    let Some((scheme, rest)) = uri.split_once(':') else {
        return Err(denied("MCP resource URI must be absolute"));
    };
    let mut scheme_chars = scheme.chars();
    if !scheme_chars
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic())
        || !scheme_chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
    {
        return Err(denied("invalid MCP resource URI scheme"));
    }
    if let Some(rest) = rest.strip_prefix("//") {
        let authority = rest.split(['/', '?']).next().unwrap_or_default();
        if (authority.is_empty() && scheme != "file") || authority.contains('@') {
            return Err(denied(
                "MCP resource URI cannot contain credentials or an empty authority",
            ));
        }
    }
    Ok(())
}

fn valid_prompt(name: &str) -> Result<(), ExecutionError> {
    if name.is_empty()
        || name.trim() != name
        || name.len() > 128
        || name.chars().any(char::is_control)
    {
        return Err(denied(
            "MCP prompt requires a trimmed name of 1-128 bytes without control characters",
        ));
    }
    Ok(())
}

fn validate_tool(name: &str) -> Result<(), ExecutionError> {
    if name.is_empty()
        || name.len() > 64
        || name.contains("__")
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
    {
        return Err(denied("invalid MCP tool identity"));
    }
    Ok(())
}

fn validate_call_arguments(value: &Value) -> Result<(), ExecutionError> {
    if !value.is_object()
        || serde_json::to_vec(value)
            .map_err(|error| failed(error.to_string()))?
            .len()
            > ARGUMENT_BYTES
    {
        return Err(denied("invalid MCP tool arguments"));
    }
    Ok(())
}

fn validate_prompt_arguments(value: &Value) -> Result<(), ExecutionError> {
    let arguments = value
        .as_object()
        .ok_or_else(|| denied("MCP prompt arguments must be an object"))?;
    if arguments.len() > PROMPT_ARGUMENT_LIMIT {
        return Err(denied("MCP prompt argument limit exceeded"));
    }
    for (name, value) in arguments {
        if name.is_empty()
            || name.len() > 128
            || name.chars().any(char::is_control)
            || !value.is_string()
        {
            return Err(denied("invalid MCP prompt argument"));
        }
        if value.as_str().is_some_and(|text| text.len() > 4_096) {
            return Err(denied("MCP prompt argument value exceeds budget"));
        }
    }
    if serde_json::to_vec(value)
        .map_err(|error| failed(error.to_string()))?
        .len()
        > ARGUMENT_BYTES
    {
        return Err(denied("MCP prompt arguments exceed budget"));
    }
    Ok(())
}

fn validate_tool_catalog(catalog: &Value) -> Result<&[Value], ExecutionError> {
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

fn resource_list(result: &Value) -> Result<Value, ExecutionError> {
    if result
        .get("nextCursor")
        .is_some_and(|cursor| !cursor.is_null())
    {
        return Err(failed("paginated MCP resource catalogs are not supported"));
    }
    let resources = result["resources"]
        .as_array()
        .ok_or_else(|| failed("invalid MCP resource catalog"))?;
    if resources.len() > RESOURCE_LIMIT {
        return Err(failed("MCP resource catalog exceeds 200 entries"));
    }
    let mut output = Vec::with_capacity(resources.len());
    for resource in resources {
        let uri = resource["uri"]
            .as_str()
            .ok_or_else(|| failed("invalid MCP resource URI"))?;
        valid_uri(uri).map_err(|_| failed("invalid MCP resource URI"))?;
        let mut entry = json!({"uri": uri});
        for (field, limit) in [
            ("name", NAME_LIMIT),
            ("description", DESCRIPTION_LIMIT),
            ("mimeType", NAME_LIMIT),
        ] {
            if let Some(value) = resource.get(field)
                && let Some(text) = bounded_string(value, field, limit, false)?
            {
                entry[field] = json!(text);
            }
        }
        output.push(entry);
    }
    Ok(json!({"resources": output}))
}

/// Validate standard base64 without allocating a decoded blob. Padding is
/// optional. ASCII whitespace is ignored, and unused trailing bits must be zero.
fn base64_size(encoded: &str) -> Result<usize, ExecutionError> {
    // Match the largest resource frame budget, including whitespace.
    if encoded.len() > 524_288 {
        return Err(failed("MCP resource blob exceeds 512 KiB encoded"));
    }
    let mut bytes = 0usize;
    let mut padding = 0usize;
    let mut last = 0u8;
    for byte in encoded.bytes().filter(|byte| !byte.is_ascii_whitespace()) {
        if byte == b'=' {
            padding += 1;
            if padding > 2 {
                return Err(failed("invalid MCP resource base64"));
            }
            continue;
        }
        if padding != 0 {
            return Err(failed("invalid MCP resource base64"));
        }
        last = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(failed("invalid MCP resource base64")),
        };
        bytes += 1;
    }
    let remainder = bytes % 4;
    if remainder == 1
        || (padding != 0 && (bytes == 0 || !(bytes + padding).is_multiple_of(4)))
        || (remainder == 2 && last & 15 != 0)
        || (remainder == 3 && last & 3 != 0)
    {
        return Err(failed("invalid MCP resource base64"));
    }
    Ok(bytes * 3 / 4)
}

fn resource_contents(result: &Value) -> Result<Value, ExecutionError> {
    let contents = result["contents"]
        .as_array()
        .ok_or_else(|| failed("invalid MCP resource content"))?;
    if contents.is_empty() || contents.len() > RESOURCE_CONTENT_LIMIT {
        return Err(failed("invalid MCP resource content count"));
    }
    let mut total = 0usize;
    let mut output = Vec::with_capacity(contents.len());
    for content in contents {
        let uri = content["uri"]
            .as_str()
            .ok_or_else(|| failed("invalid MCP resource content URI"))?;
        valid_uri(uri).map_err(|_| failed("invalid MCP resource content URI"))?;
        let mut entry = json!({"uri": uri});
        if let Some(mime) = content.get("mimeType")
            && let Some(mime) = bounded_string(mime, "resource mimeType", NAME_LIMIT, false)?
        {
            entry["mimeType"] = json!(mime);
        }
        match (content.get("text"), content.get("blob")) {
            (Some(Value::String(text)), None) => {
                if text.len() > RESOURCE_TEXT_LIMIT {
                    return Err(failed("MCP resource text exceeds 256 KiB"));
                }
                total += text.len();
                if total > RESOURCE_TEXT_LIMIT {
                    return Err(failed("MCP resource text exceeds 256 KiB"));
                }
                entry["text"] = json!(sanitize_text(text));
            }
            (None, Some(Value::String(blob))) => {
                entry["blob"] = json!(format!("<blob omitted: {} bytes>", base64_size(blob)?));
            }
            (None, None) => return Err(failed("MCP resource content lacks text or blob")),
            _ => return Err(failed("invalid MCP resource content payload")),
        }
        output.push(entry);
    }
    Ok(json!({"contents": output}))
}

/// One prompt argument with its bounded name, description, and flag.
fn prompt_argument(argument: &Value) -> Result<Value, ExecutionError> {
    let name = argument["name"]
        .as_str()
        .ok_or_else(|| failed("invalid MCP prompt argument name"))?;
    if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
        return Err(failed("invalid MCP prompt argument name"));
    }
    let mut item = json!({"name": name});
    if let Some(description) = argument.get("description")
        && let Some(description) = bounded_string(
            description,
            "prompt argument description",
            DESCRIPTION_LIMIT,
            false,
        )?
    {
        item["description"] = json!(description);
    }
    if let Some(required) = argument.get("required") {
        let required = required
            .as_bool()
            .ok_or_else(|| failed("invalid MCP prompt argument flag"))?;
        item["required"] = json!(required);
    }
    Ok(item)
}

fn prompt_arguments(arguments: &Value) -> Result<Value, ExecutionError> {
    let arguments = arguments
        .as_array()
        .ok_or_else(|| failed("invalid MCP prompt arguments"))?;
    if arguments.len() > PROMPT_ARGUMENT_LIMIT {
        return Err(failed("MCP prompt argument limit exceeded"));
    }
    arguments
        .iter()
        .map(prompt_argument)
        .collect::<Result<Vec<_>, _>>()
        .map(Value::Array)
}

fn prompt_list(result: &Value) -> Result<Value, ExecutionError> {
    if result
        .get("nextCursor")
        .is_some_and(|cursor| !cursor.is_null())
    {
        return Err(failed("paginated MCP prompt catalogs are not supported"));
    }
    let prompts = result["prompts"]
        .as_array()
        .ok_or_else(|| failed("invalid MCP prompt catalog"))?;
    if prompts.len() > PROMPT_LIMIT {
        return Err(failed("MCP prompt catalog exceeds 200 entries"));
    }
    let mut output = Vec::with_capacity(prompts.len());
    for prompt in prompts {
        let name = prompt["name"]
            .as_str()
            .ok_or_else(|| failed("invalid MCP prompt name"))?;
        valid_prompt(name).map_err(|_| failed("invalid MCP prompt name"))?;
        let mut entry = json!({"name": name});
        if let Some(description) = prompt.get("description")
            && let Some(description) =
                bounded_string(description, "prompt description", DESCRIPTION_LIMIT, false)?
        {
            entry["description"] = json!(description);
        }
        if let Some(arguments) = prompt.get("arguments") {
            entry["arguments"] = prompt_arguments(arguments)?;
        }
        output.push(entry);
    }
    Ok(json!({"prompts": output}))
}

fn prompt_result(result: &Value) -> Result<Value, ExecutionError> {
    let mut output = json!({});
    if let Some(description) = result.get("description")
        && let Some(description) =
            bounded_string(description, "prompt description", DESCRIPTION_LIMIT, false)?
    {
        output["description"] = json!(description);
    }
    let messages = result["messages"]
        .as_array()
        .ok_or_else(|| failed("invalid MCP prompt messages"))?;
    if messages.len() > PROMPT_MESSAGE_LIMIT {
        return Err(failed("MCP prompt exceeds 16 messages"));
    }
    let mut total = 0usize;
    let mut bounded = Vec::with_capacity(messages.len());
    for message in messages {
        let role = message["role"]
            .as_str()
            .ok_or_else(|| failed("invalid MCP prompt role"))?;
        if !matches!(role, "user" | "assistant") {
            return Err(failed("invalid MCP prompt role"));
        }
        let content = &message["content"];
        if content["type"] != "text" {
            return Err(failed("unsupported MCP prompt content type"));
        }
        let text = content["text"]
            .as_str()
            .ok_or_else(|| failed("invalid MCP prompt text"))?;
        if text.len() > PROMPT_MESSAGE_BYTES {
            return Err(failed("MCP prompt message exceeds 32 KiB"));
        }
        total += text.len();
        if total > PROMPT_TEXT_LIMIT {
            return Err(failed("MCP prompt text exceeds 64 KiB"));
        }
        bounded.push(json!({
            "role": role,
            "content": {"type": "text", "text": sanitize_text(text)}
        }));
    }
    output["messages"] = Value::Array(bounded);
    Ok(output)
}

/// A listing takes no tool, uri, prompt, or arguments.
fn reject_call_fields(
    tool: Option<&str>,
    uri: &str,
    prompt: &str,
    tool_arguments: &Value,
    message: &str,
) -> Result<(), ExecutionError> {
    if tool.is_some() || !uri.is_empty() || !prompt.is_empty() || tool_arguments != &json!({}) {
        return Err(denied(message));
    }
    Ok(())
}

fn validate_operation(
    action: McpAction,
    tool: Option<&str>,
    uri: &str,
    prompt: &str,
    tool_arguments: &Value,
) -> Result<McpAction, ExecutionError> {
    let action = if action == McpAction::Tools && tool.is_some() {
        McpAction::Call
    } else {
        action
    };
    match action {
        McpAction::Tools => {
            reject_call_fields(
                tool,
                uri,
                prompt,
                tool_arguments,
                "MCP tools listing does not accept call fields",
            )?;
        }
        McpAction::Call => {
            let tool = tool.ok_or_else(|| denied("MCP call requires a tool"))?;
            validate_tool(tool)?;
            if !uri.is_empty() || !prompt.is_empty() {
                return Err(denied("MCP call does not accept uri or prompt"));
            }
            validate_call_arguments(tool_arguments)?;
        }
        McpAction::Resources | McpAction::Prompts => {
            reject_call_fields(
                tool,
                uri,
                prompt,
                tool_arguments,
                "MCP catalog listing does not accept call fields",
            )?;
        }
        McpAction::ReadResource => {
            if tool.is_some() || !prompt.is_empty() || tool_arguments != &json!({}) {
                return Err(denied("MCP resource read does not accept those fields"));
            }
            valid_uri(uri)?;
        }
        McpAction::GetPrompt => {
            if tool.is_some() || !uri.is_empty() {
                return Err(denied("MCP prompt get does not accept those fields"));
            }
            valid_prompt(prompt)?;
            validate_prompt_arguments(tool_arguments)?;
        }
    }
    Ok(action)
}

/// A tool result carries only text content and a boolean error flag.
fn validate_call_result(result: &Value) -> Result<(), ExecutionError> {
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

fn capability_for(action: McpAction, initialized: &Value) -> &Value {
    match action {
        McpAction::Tools | McpAction::Call => &initialized["capabilities"]["tools"],
        McpAction::Resources | McpAction::ReadResource => &initialized["capabilities"]["resources"],
        McpAction::Prompts | McpAction::GetPrompt => &initialized["capabilities"]["prompts"],
    }
}

/// List tools, or call one whose listed schema still matches the approved one.
async fn tools_action(
    wire: &mut Wire,
    input: &mut ChildStdin,
    tool: Option<&str>,
    tool_arguments: &Value,
    expected_schema: Option<&Value>,
) -> Result<Value, ExecutionError> {
    let catalog = wire.request(input, 2, "tools/list", json!({})).await?;
    let tools = validate_tool_catalog(&catalog)?;
    let Some(tool) = tool else {
        return Ok(catalog);
    };
    let schema = tools
        .iter()
        .find(|entry| entry["name"] == tool)
        .ok_or_else(|| failed("unknown MCP tool"))?;
    if expected_schema != Some(schema) {
        return Err(failed("MCP schema changed; list again before calling"));
    }
    let params = json!({"name":tool,"arguments":tool_arguments});
    let result = wire.request(input, 3, "tools/call", params).await?;
    validate_call_result(&result)?;
    Ok(result)
}

pub(crate) async fn run(
    profile: &ExecutionProfile,
    operation: Operation,
    cancel: CancellationToken,
    lifetime: CancellationToken,
) -> Result<ExecutionOutput, ExecutionError> {
    let Operation::Mcp {
        program,
        arguments,
        tool,
        tool_arguments,
        expected_schema,
        action,
        uri,
        prompt,
    } = operation
    else {
        return Err(failed("invalid MCP operation"));
    };
    if !program.is_absolute()
        || arguments.len() > 64
        || arguments
            .iter()
            .any(|argument| argument.len() > 4096 || argument.contains('\0'))
    {
        return Err(ExecutionError::Denied(
            "invalid approved MCP command or arguments".into(),
        ));
    }
    let action = validate_operation(action, tool.as_deref(), &uri, &prompt, &tool_arguments)?;
    if cancel.is_cancelled() || lifetime.is_cancelled() {
        return Err(ExecutionError::Cancelled);
    }
    let (frame_limit, response_limit, visible_limit) = limits(action);
    if tool.is_some() != expected_schema.is_some() && action == McpAction::Call {
        return Err(denied("MCP call requires the current listed schema"));
    }
    let home = crate::process::private_directory_in(profile.scratch.as_deref(), "spore-mcp-")?;
    let mut command = Command::new(program);
    command
        .args(arguments)
        .current_dir(&profile.workspace)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn()?;
    let group = crate::process::ProcessGroup(
        child
            .id()
            .ok_or_else(|| failed("MCP process has no identity"))?,
    );
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| failed("MCP stdin unavailable"))?;
    let mut wire = Wire {
        output: tokio::io::BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| failed("MCP stdout unavailable"))?,
        ),
        remaining: response_limit,
        frame_limit,
        messages: 0,
    };
    let session = async {
        send(&mut input,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"spore","version":env!("CARGO_PKG_VERSION")}}})).await?;
        let initialized = wire.response(&mut input, 1).await?;
        if initialized["protocolVersion"] != "2025-03-26" {
            return Err(failed("unsupported MCP version"));
        }
        let capability = capability_for(action, &initialized);
        if !capability.is_object() {
            return Err(failed("MCP server lacks the requested capability"));
        }
        send(
            &mut input,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        )
        .await?;
        let result = match action {
            McpAction::Tools | McpAction::Call => {
                tools_action(
                    &mut wire,
                    &mut input,
                    tool.as_deref(),
                    &tool_arguments,
                    expected_schema.as_ref(),
                )
                .await?
            }
            McpAction::Resources => {
                let result = wire
                    .request(&mut input, 2, "resources/list", json!({}))
                    .await?;
                resource_list(&result)?
            }
            McpAction::ReadResource => {
                let result = wire
                    .request(&mut input, 2, "resources/read", json!({"uri":uri}))
                    .await?;
                resource_contents(&result)?
            }
            McpAction::Prompts => {
                let result = wire
                    .request(&mut input, 2, "prompts/list", json!({}))
                    .await?;
                prompt_list(&result)?
            }
            McpAction::GetPrompt => {
                let params = json!({"name":prompt,"arguments":tool_arguments});
                let result = wire.request(&mut input, 2, "prompts/get", params).await?;
                prompt_result(&result)?
            }
        };
        let text = serde_json::to_string(&result).map_err(|error| failed(error.to_string()))?;
        if text.len() > visible_limit {
            return Err(failed(
                "MCP visible output exceeds budget; no automatic replay",
            ));
        }
        Ok(ExecutionOutput {
            stdout: text,
            stderr: String::new(),
            exit_code: if result["isError"] == true { 1 } else { 0 },
            truncated: false,
        })
    };
    let result = tokio::select! {
        biased;
        _=cancel.cancelled()=>Err(ExecutionError::Cancelled),
        _=lifetime.cancelled()=>Err(ExecutionError::Cancelled),
        result=tokio::time::timeout(Duration::from_secs(3),session)=>result.unwrap_or_else(|_|Err(failed("MCP deadline exceeded; effects may be uncertain and will not be replayed"))),
    };
    drop(input);
    if tokio::time::timeout(Duration::from_millis(100), child.wait())
        .await
        .is_err()
    {
        let _ = child.start_kill();
    }
    drop(group);
    let _ = child.wait().await;
    result
}

#[cfg(test)]
mod base64_tests {
    use super::*;

    #[test]
    fn resource_blob_validation_matches_shared_fixtures() {
        let fixtures: Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/mcp_base64.json")).unwrap();
        for row in fixtures.as_array().unwrap() {
            let blob = row["encoded"].as_str().unwrap();
            let result =
                resource_contents(&json!({"contents": [{"uri": "test://blob", "blob": blob}]}));
            if let Some(size) = row["size"].as_u64() {
                assert_eq!(base64_size(blob).unwrap(), size as usize, "{blob:?}");
                assert!(
                    result.unwrap()["contents"][0]["blob"]
                        .as_str()
                        .unwrap()
                        .contains(&format!("{size} bytes"))
                );
            } else {
                assert!(base64_size(blob).is_err(), "{blob:?}");
                assert!(result.is_err(), "{blob:?}");
            }
        }
    }

    #[test]
    fn resource_blob_size_limit_cannot_wrap_or_be_bypassed_by_whitespace() {
        let boundary = "AAAA".repeat(524_288 / 4);
        assert_eq!(base64_size(&boundary).unwrap(), 393_216);
        for blob in [format!("{boundary}AAAA"), format!("{boundary} ")] {
            assert!(base64_size(&blob).is_err());
            assert!(
                resource_contents(&json!({"contents": [{"uri": "test://blob", "blob": blob}]}))
                    .is_err()
            );
        }
    }
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    /// A child that prints `script` output, wrapped as a wire with the given budgets.
    fn spawn_wire(
        script: &str,
        remaining: usize,
        frame_limit: usize,
    ) -> (tokio::process::Child, Wire) {
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = tokio::io::BufReader::new(child.stdout.take().unwrap());
        (
            child,
            Wire {
                output,
                remaining,
                frame_limit,
                messages: 0,
            },
        )
    }

    #[tokio::test]
    async fn frames_in_one_read_stay_separate_and_leave_the_budget_exact() {
        let (_child, mut wire) = spawn_wire("printf 'ab\ncde\n'", 100, 100);
        assert_eq!(wire.read_frame().await.unwrap(), b"ab");
        assert_eq!(wire.remaining, 97);
        assert_eq!(wire.read_frame().await.unwrap(), b"cde");
        assert_eq!(wire.remaining, 93);
    }

    #[tokio::test]
    async fn a_frame_one_byte_under_the_frame_limit_is_accepted() {
        let (_child, mut wire) = spawn_wire("printf 'aaaa\n'", 100, 5);
        assert_eq!(wire.read_frame().await.unwrap(), b"aaaa");
    }

    #[tokio::test]
    async fn a_frame_at_the_frame_limit_is_refused() {
        let (_child, mut wire) = spawn_wire("printf 'aaaaa\n'", 100, 5);
        let error = wire.read_frame().await.unwrap_err().to_string();
        assert!(error.contains("budget exceeded"), "{error}");
    }

    #[tokio::test]
    async fn the_newline_counts_against_the_total_budget() {
        let (_child, mut wire) = spawn_wire("printf 'aaaa\n'", 5, 100);
        assert_eq!(wire.read_frame().await.unwrap(), b"aaaa");
        let (_child, mut wire) = spawn_wire("printf 'aaaa\n'", 4, 100);
        let error = wire.read_frame().await.unwrap_err().to_string();
        assert!(error.contains("budget exceeded"), "{error}");
    }

    #[tokio::test]
    async fn a_closed_pipe_before_the_newline_is_an_error() {
        let (_child, mut wire) = spawn_wire("printf 'abc'", 100, 100);
        assert!(wire.read_frame().await.is_err());
        let (_child, mut wire) = spawn_wire("true", 100, 100);
        assert!(wire.read_frame().await.is_err());
    }

    #[tokio::test]
    async fn an_empty_line_is_an_empty_frame() {
        let (_child, mut wire) = spawn_wire("printf '\n'", 100, 100);
        assert_eq!(wire.read_frame().await.unwrap(), b"");
    }
}
