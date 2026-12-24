//! Strict mappings for the supported text and client-tool subset.
use serde_json::Value;
use spore_models::{Message, Request, ToolCall, ToolDefinition};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Chat,
    Responses,
    Messages,
}
impl Protocol {
    /// Wire shape that renders this protocol.
    pub fn wire(self) -> spore_models::render::Wire {
        match self {
            Self::Chat => spore_models::render::Wire::Chat,
            Self::Responses => spore_models::render::Wire::Responses,
            Self::Messages => spore_models::render::Wire::Messages,
        }
    }
}
pub struct Decoded {
    pub request: Request,
    pub stream: bool,
    pub include_usage: bool,
    /// Client-requested response shape. The provider route takes no schema
    /// field, so the proxy applies it as an instruction.
    pub response_format: Option<Value>,
}
type Result<T> = std::result::Result<T, String>;
fn fields(value: &Value, allowed: &[&str]) -> Result<()> {
    let object = value.as_object().ok_or("Expected a JSON object")?;
    if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        let field: String = key
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            .take(64)
            .collect();
        return Err(if field.is_empty() {
            "Unsupported request field".into()
        } else {
            format!("Unsupported request field: {field}")
        });
    }
    Ok(())
}
fn text(value: &Value) -> Result<String> {
    value
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| "Expected text".to_string())
}
fn required(value: &Value, key: &str) -> Result<String> {
    let value = text(&value[key])?;
    if value.is_empty() {
        return Err("Required text is empty".into());
    }
    Ok(value)
}
fn content(value: &Value) -> Result<String> {
    if value.is_null() {
        return Ok(String::new());
    }
    if let Some(value) = value.as_str() {
        return Ok(value.into());
    }
    let parts = value.as_array().ok_or("Unsupported message content")?;
    let mut output = String::new();
    for part in parts {
        fields(part, &["type", "text", "annotations"])?;
        if !matches!(
            part["type"].as_str(),
            Some("text" | "input_text" | "output_text")
        ) {
            return Err("Only text content is supported".into());
        }
        if part
            .get("annotations")
            .is_some_and(|v| v.as_array().is_none_or(|v| !v.is_empty()))
        {
            return Err("Annotations are not supported".into());
        }
        output.push_str(&text(&part["text"])?);
    }
    Ok(output)
}
fn message(role: &str, text: String) -> Message {
    Message {
        role: role.into(),
        text,
        tool_calls: vec![],
        tool_call_id: None,
        is_error: false,
        images: vec![],
        provider_data: None,
    }
}
fn call(value: &Value, anthropic: bool) -> Result<ToolCall> {
    if anthropic {
        fields(value, &["type", "id", "name", "input"])?;
        if !value["input"].is_object() {
            return Err("Tool input must be an object".into());
        }
        Ok(ToolCall {
            id: required(value, "id")?,
            name: required(value, "name")?,
            arguments: value["input"].clone(),
        })
    } else {
        fields(value, &["type", "id", "function"])?;
        if value["type"] != "function" {
            return Err("Only function tools are supported".into());
        }
        fields(&value["function"], &["name", "arguments"])?;
        let arguments: Value = serde_json::from_str(&text(&value["function"]["arguments"])?)
            .map_err(|_| "Tool arguments must be JSON".to_string())?;
        if !arguments.is_object() {
            return Err("Tool arguments must be an object".into());
        }
        Ok(ToolCall {
            id: required(value, "id")?,
            name: required(&value["function"], "name")?,
            arguments,
        })
    }
}
fn chat_message(value: &Value, system: &mut String, messages: &mut Vec<Message>) -> Result<()> {
    fields(value, &["role", "content", "tool_calls", "tool_call_id"])?;
    let role = required(value, "role")?;
    if matches!(role.as_str(), "system" | "developer") {
        if value.get("tool_calls").is_some() || value.get("tool_call_id").is_some() {
            return Err("System messages cannot contain tool fields".into());
        }
        if !system.is_empty() {
            system.push('\n');
        }
        system.push_str(&content(&value["content"])?);
        return Ok(());
    }
    if !matches!(role.as_str(), "user" | "assistant" | "tool") {
        return Err("Unsupported message role".into());
    }
    let mut output = message(&role, content(&value["content"])?);
    if let Some(calls) = value.get("tool_calls") {
        if role != "assistant" {
            return Err("Only assistant messages can call tools".into());
        }
        output.tool_calls = calls
            .as_array()
            .ok_or("Expected tool calls")?
            .iter()
            .map(|v| call(v, false))
            .collect::<Result<_>>()?;
    }
    if role == "tool" {
        output.tool_call_id = Some(required(value, "tool_call_id")?);
    } else if value.get("tool_call_id").is_some() {
        return Err("Only tool messages can contain tool_call_id".into());
    }
    messages.push(output);
    Ok(())
}
fn anthropic_message(value: &Value, messages: &mut Vec<Message>) -> Result<()> {
    fields(value, &["role", "content"])?;
    let role = required(value, "role")?;
    if !matches!(role.as_str(), "user" | "assistant") {
        return Err("Unsupported message role".into());
    }
    if value["content"].is_string() {
        messages.push(message(&role, text(&value["content"])?));
        return Ok(());
    }
    let blocks = value["content"]
        .as_array()
        .ok_or("Expected message content")?;
    let mut output = message(&role, String::new());
    for block in blocks {
        match block["type"].as_str() {
            Some("text") => {
                fields(block, &["type", "text"])?;
                output.text.push_str(&text(&block["text"])?);
            }
            Some("tool_use") if role == "assistant" => output.tool_calls.push(call(block, true)?),
            Some("tool_result") if role == "user" => {
                fields(block, &["type", "tool_use_id", "content", "is_error"])?;
                if !output.text.is_empty() {
                    messages.push(output);
                    output = message(&role, String::new());
                }
                let mut result = message("tool", content(&block["content"])?);
                result.tool_call_id = Some(required(block, "tool_use_id")?);
                result.is_error = match block.get("is_error") {
                    None => false,
                    Some(v) => v.as_bool().ok_or("is_error must be boolean")?,
                };
                messages.push(result);
            }
            _ => return Err("Unsupported message block".into()),
        }
    }
    if !output.text.is_empty() || !output.tool_calls.is_empty() {
        messages.push(output);
    }
    Ok(())
}
fn response_item(value: &Value, system: &mut String, messages: &mut Vec<Message>) -> Result<()> {
    match value["type"].as_str() {
        None | Some("message") => {
            fields(value, &["type", "role", "content", "id", "status"])?;
            let mut copy = value.clone();
            let object = copy.as_object_mut().unwrap();
            object.remove("type");
            object.remove("id");
            object.remove("status");
            chat_message(&copy, system, messages)
        }
        Some("function_call") => {
            fields(
                value,
                &["type", "id", "status", "call_id", "name", "arguments"],
            )?;
            let arguments: Value = serde_json::from_str(&text(&value["arguments"])?)
                .map_err(|_| "Tool arguments must be JSON".to_string())?;
            if !arguments.is_object() {
                return Err("Tool arguments must be an object".into());
            }
            let mut output = message("assistant", String::new());
            output.tool_calls.push(ToolCall {
                id: required(value, "call_id")?,
                name: required(value, "name")?,
                arguments,
            });
            messages.push(output);
            Ok(())
        }
        Some("function_call_output") => {
            fields(value, &["type", "id", "call_id", "output"])?;
            let mut output = message("tool", text(&value["output"])?);
            output.tool_call_id = Some(required(value, "call_id")?);
            messages.push(output);
            Ok(())
        }
        _ => Err("Unsupported response input item".into()),
    }
}

/// Estimate prompt tokens for an Anthropic `count_tokens` request.
///
/// The value comes from `Request::estimated_tokens`, so it is an estimate and
/// not billing usage. No provider call is made.
pub fn count_tokens(value: &Value) -> Result<usize> {
    let mut value = value.clone();
    // `count_tokens` carries no output limit. Use the smallest valid limit so
    // the shared decoder accepts the body.
    if value.get("max_tokens").is_none() {
        value["max_tokens"] = serde_json::json!(1);
    }
    Ok(decode(Protocol::Messages, &value)?
        .request
        .estimated_tokens())
}

/// Optional client preferences that do not change the supported text and
/// client-tool subset. The proxy accepts them and does not forward them.
fn allowed_keys(protocol: Protocol) -> &'static [&'static str] {
    match protocol {
        Protocol::Chat => &[
            "model",
            "messages",
            "stream",
            "stream_options",
            "max_tokens",
            "max_completion_tokens",
            "tools",
            "tool_choice",
            "response_format",
            "temperature",
            "top_p",
            "presence_penalty",
            "frequency_penalty",
            "seed",
            "stop",
            "user",
            "parallel_tool_calls",
            "service_tier",
            "reasoning_effort",
            "prompt_cache_key",
            "prompt_cache_retention",
            "prompt_cache_options",
            "metadata",
        ],
        Protocol::Responses => &[
            "model",
            "input",
            "instructions",
            "stream",
            "max_output_tokens",
            "tools",
            "tool_choice",
            "store",
            "temperature",
            "top_p",
            "parallel_tool_calls",
            "service_tier",
            "metadata",
            "prompt_cache_key",
        ],
        Protocol::Messages => &[
            "model",
            "messages",
            "system",
            "stream",
            "max_tokens",
            "tools",
            "tool_choice",
            "temperature",
            "top_p",
            "top_k",
            "stop_sequences",
            "metadata",
            "service_tier",
        ],
    }
}

fn check_tool_choice(protocol: Protocol, value: &Value) -> Result<()> {
    let Some(choice) = value.get("tool_choice") else {
        return Ok(());
    };
    let auto = if protocol == Protocol::Messages {
        fields(choice, &["type"])?;
        choice["type"] == "auto"
    } else {
        choice == "auto"
    };
    if auto {
        Ok(())
    } else {
        Err("Only automatic tool choice is supported".into())
    }
}

/// The `include_usage` stream option. It needs a streaming request.
fn stream_usage(value: &Value, stream: bool) -> Result<bool> {
    let Some(options) = value.get("stream_options") else {
        return Ok(false);
    };
    fields(options, &["include_usage"])?;
    let include_usage = options["include_usage"]
        .as_bool()
        .ok_or("include_usage must be boolean")?;
    if !stream {
        return Err("stream_options requires streaming".into());
    }
    Ok(include_usage)
}

fn output_limit(protocol: Protocol, value: &Value) -> Result<usize> {
    let limits: Vec<_> = ["max_tokens", "max_completion_tokens", "max_output_tokens"]
        .iter()
        .filter_map(|key| value.get(key))
        .collect();
    if limits.len() > 1 {
        return Err("Use one output token limit".into());
    }
    if protocol == Protocol::Messages && limits.is_empty() {
        return Err("max_tokens is required".into());
    }
    match limits.first() {
        None => Ok(4096),
        Some(v) => {
            Ok(v.as_u64()
                .filter(|v| (1..=65536).contains(v))
                .ok_or("Output token limit must be between 1 and 65536")? as usize)
        }
    }
}

fn decode_messages(protocol: Protocol, value: &Value, system: &mut String) -> Result<Vec<Message>> {
    let mut messages = vec![];
    match protocol {
        Protocol::Responses if value["input"].is_string() => {
            messages.push(message("user", text(&value["input"])?))
        }
        Protocol::Responses => {
            for item in value["input"]
                .as_array()
                .ok_or("input must be text or an array")?
            {
                response_item(item, system, &mut messages)?;
            }
        }
        Protocol::Chat | Protocol::Messages => {
            for item in value["messages"]
                .as_array()
                .ok_or("messages must be an array")?
            {
                if protocol == Protocol::Chat {
                    chat_message(item, system, &mut messages)?;
                } else {
                    anthropic_message(item, &mut messages)?;
                }
            }
        }
    }
    if messages.is_empty() {
        return Err("At least one message is required".into());
    }
    Ok(messages)
}

/// The function definition inside one tool entry, checked for this protocol.
fn tool_definition(protocol: Protocol, tool: &Value) -> Result<&Value> {
    let definition = match protocol {
        Protocol::Messages => {
            fields(tool, &["name", "description", "input_schema"])?;
            return Ok(tool);
        }
        Protocol::Chat => {
            fields(tool, &["type", "function"])?;
            if tool["type"] != "function" {
                return Err("Only function tools are supported".into());
            }
            &tool["function"]
        }
        Protocol::Responses => tool,
    };
    fields(
        definition,
        if protocol == Protocol::Responses {
            &["type", "name", "description", "parameters", "strict"]
        } else {
            &["name", "description", "parameters", "strict"]
        },
    )?;
    if protocol == Protocol::Responses && definition["type"] != "function" {
        return Err("Only function tools are supported".into());
    }
    if definition.get("strict").is_some_and(|v| v != false) {
        return Err("Strict tools are not supported".into());
    }
    Ok(definition)
}

fn decode_tools(protocol: Protocol, value: &Value) -> Result<Vec<ToolDefinition>> {
    let mut tools = vec![];
    let Some(definitions) = value.get("tools") else {
        return Ok(tools);
    };
    for tool in definitions.as_array().ok_or("tools must be an array")? {
        let definition = tool_definition(protocol, tool)?;
        let parameters = &definition[if protocol == Protocol::Messages {
            "input_schema"
        } else {
            "parameters"
        }];
        if !parameters.is_object() {
            return Err("Tool parameters must be an object".into());
        }
        let name = required(definition, "name")?;
        if tools.iter().any(|t: &ToolDefinition| t.name == name) {
            return Err("Tool names must be unique".into());
        }
        tools.push(ToolDefinition {
            name,
            description: match definition.get("description") {
                None => String::new(),
                Some(v) => text(v)?,
            },
            parameters: parameters.clone(),
        });
    }
    Ok(tools)
}

pub fn decode(protocol: Protocol, value: &Value) -> Result<Decoded> {
    fields(value, allowed_keys(protocol))?;
    // Client model names are labels only; the resolver owns the provider route.
    if value.get("model").is_some_and(|model| !model.is_string()) {
        return Err("model must be text".into());
    }
    let stream = match value.get("stream") {
        None => false,
        Some(v) => v.as_bool().ok_or("stream must be boolean")?,
    };
    if value.get("store").is_some_and(|v| v != false) {
        return Err("Stored responses are not supported".into());
    }
    check_tool_choice(protocol, value)?;
    let response_format = response_format(value)?;
    let include_usage = stream_usage(value, stream)?;
    let max_output_tokens = output_limit(protocol, value)?;
    let mut system = match protocol {
        Protocol::Messages => content(&value["system"])?,
        Protocol::Responses => match value.get("instructions") {
            None => String::new(),
            Some(v) => text(v)?,
        },
        Protocol::Chat => String::new(),
    };
    let messages = decode_messages(protocol, value, &mut system)?;
    let tools = decode_tools(protocol, value)?;
    Ok(Decoded {
        request: Request {
            system,
            messages: messages.into(),
            tools,
            max_output_tokens,
        },
        stream,
        include_usage,
        response_format,
    })
}

/// Accept the Chat `response_format` shapes and keep the bounded schema.
fn response_format(value: &Value) -> Result<Option<Value>> {
    let Some(format) = value.get("response_format") else {
        return Ok(None);
    };
    let object = format
        .as_object()
        .ok_or("response_format must be an object")?;
    match object.get("type").and_then(Value::as_str) {
        Some("json_object") => Ok(Some(serde_json::json!({"type": "json_object"}))),
        Some("json_schema") => {
            let schema = object
                .get("json_schema")
                .and_then(Value::as_object)
                .ok_or("response_format requires json_schema")?;
            if !schema.get("schema").is_some_and(Value::is_object) {
                return Err("response_format requires a schema object".into());
            }
            let bounded = serde_json::json!({
                "name": schema.get("name").cloned().unwrap_or(Value::Null),
                "schema": schema["schema"],
            });
            if bounded.to_string().len() > 16_384 {
                return Err("response_format schema exceeds the size limit".into());
            }
            Ok(Some(bounded))
        }
        _ => Err("Unsupported response_format".into()),
    }
}
