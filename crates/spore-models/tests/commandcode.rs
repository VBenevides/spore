use serde_json::{Value, json};
use spore_models::{
    Message, ModelError, ModelEvent, Provider, ReasoningEffort, Request, ToolCall, ToolDefinition,
    auth::Secret,
    http::{HttpProvider, Kind},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{mpsc, oneshot},
};
use tokio_util::sync::CancellationToken;

fn request() -> Request {
    Request {
        system: "host policy".into(),
        messages: vec![
            Message::user("hello"),
            Message {
                role: "assistant".into(),
                text: "checking".into(),
                tool_calls: vec![ToolCall {
                    id: "call-1".into(),
                    name: "read".into(),
                    arguments: json!({"path":"a"}),
                }],
                tool_call_id: None,
                is_error: false,
                images: vec![],
                provider_data: Some(json!({"spore_reasoning":"plan"})),
            },
            Message::tool("call-1", "ok", false),
        ]
        .into(),
        tools: vec![ToolDefinition {
            name: "read".into(),
            description: "read a file".into(),
            parameters: json!({"type":"object","properties":{"path":{"type":"string"}}}),
        }],
        max_output_tokens: 64,
    }
}

async fn fixture(body: &str, status: u16) -> (String, oneshot::Receiver<String>) {
    let body = body.to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let n = socket.read(&mut buffer).await.unwrap();
            if n == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..n]);
            assert!(bytes.len() < 65536);
            if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
                let length: usize = headers
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("content-length: ")
                            .map(|value| value.parse().unwrap())
                    })
                    .unwrap_or(0);
                if bytes.len() >= end + 4 + length {
                    break;
                }
            }
        }
        let _ = tx.send(String::from_utf8(bytes).unwrap());
        let response = format!(
            "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        for part in response.as_bytes().chunks(13) {
            if socket.write_all(part).await.is_err() {
                break;
            }
        }
    });
    (format!("http://{address}/v1/generate"), rx)
}

#[test]
fn kind_identity_and_billing_are_distinct() {
    assert_eq!(Kind::CommandCode.name(), "commandcode");
    assert_eq!(Kind::CommandCode.credential_id(), "commandcode");
    assert_eq!(Kind::CommandCode.api_key_variable(), "COMMAND_CODE_API_KEY");
    assert_eq!(Kind::CommandCode.billing_label(), "API billing");
    assert_eq!(Kind::CommandCodeSub.name(), "commandcode-sub");
    assert_eq!(Kind::CommandCodeSub.credential_id(), "commandcode-sub");
    assert_eq!(
        Kind::CommandCodeSub.api_key_variable(),
        "COMMAND_CODE_SUB_API_KEY"
    );
    assert_eq!(Kind::CommandCodeSub.billing_label(), "subscription");
    assert!(Kind::CommandCodeSub.is_commandcode() && Kind::CommandCode.is_commandcode());
    assert_eq!(
        serde_json::from_value::<Kind>(json!("commandcode-sub")).unwrap(),
        Kind::CommandCodeSub
    );
    assert!(!Kind::CommandCode.subscription());
    assert!(!Kind::CommandCode.supports_device_login());
    assert_eq!(
        serde_json::to_value(Kind::CommandCode).unwrap(),
        "commandcode"
    );
    assert_eq!(
        serde_json::from_value::<Kind>(json!("command_code")).unwrap(),
        Kind::CommandCode
    );
}

#[tokio::test]
async fn malformed_generate_tool_arguments_are_classified_after_the_finish_reason() {
    for (reason, truncated) in [("tool-calls", false), ("length", true)] {
        let body = format!(
            "{}\n{}\n",
            json!({"type":"tool-call","toolCallId":"bad","toolName":"read","input":"{\"path\":\"private-incomplete"}),
            json!({"type":"finish","finishReason":reason}),
        );
        let (url, _captured) = fixture(&body, 200).await;
        let provider = HttpProvider::new(
            Kind::CommandCode,
            "fixture",
            Secret::new("fixture-key"),
            Some(&url),
            None,
        )
        .unwrap();
        let (tx, mut rx) = mpsc::channel(64);
        let error = provider
            .stream(request(), tx, CancellationToken::new())
            .await
            .unwrap_err();
        if truncated {
            assert!(
                error.to_string().contains("model output was truncated"),
                "{error}"
            );
        } else {
            assert!(
                matches!(error, ModelError::IncompleteToolCall(None)),
                "{error}"
            );
        }
        assert!(!error.to_string().contains("private-incomplete"));
        assert!(
            !error
                .diagnostic()
                .to_string()
                .contains("private-incomplete")
        );
        while let Ok(event) = rx.try_recv() {
            assert!(!matches!(event, ModelEvent::ToolCallReady(_)));
        }
    }
}

#[test]
fn api_key_default_uses_chat_without_changing_subscription_or_explicit_native_routes() {
    for (kind, endpoint, chat) in [
        (Kind::CommandCode, None, true),
        (Kind::CommandCodeSub, None, false),
        (
            Kind::CommandCode,
            Some("https://api.commandcode.ai/v1/generate"),
            false,
        ),
        (
            Kind::CommandCode,
            Some("https://api.commandcode.ai/provider/v1/chat/completions/"),
            true,
        ),
    ] {
        let provider = HttpProvider::new(
            kind,
            "deepseek/deepseek-v4.1-flash",
            Secret::new("fixture-key"),
            endpoint,
            None,
        )
        .unwrap()
        .with_reasoning(Some(ReasoningEffort::Medium))
        .unwrap();
        let body = provider.payload(&request()).unwrap();
        if chat {
            assert!(body.get("params").is_none(), "{body}");
            assert_eq!(body["model"], "deepseek/deepseek-v4.1-flash");
            assert_eq!(body["reasoning_effort"], "medium");
            assert_eq!(body["max_tokens"], 64);
            assert_eq!(body["stream_options"]["include_usage"], true);
            assert_eq!(
                body["messages"][0],
                json!({"role":"system","content":"host policy"})
            );
            assert_eq!(body["messages"][2]["reasoning_content"], "plan");
            assert_eq!(body["messages"][3]["tool_call_id"], "call-1");
            assert_eq!(body["tools"][0]["function"]["name"], "read");
            let without_replay = provider
                .with_reasoning_replay(false)
                .payload(&request())
                .unwrap();
            assert!(
                without_replay["messages"][2]
                    .get("reasoning_content")
                    .is_none()
            );
        } else {
            assert_eq!(body["params"]["reasoning_effort"], "medium");
            assert_eq!(body["permissionMode"], "standard");
        }
    }
}

#[tokio::test]
async fn api_key_chat_stream_preserves_tools_reasoning_usage_and_bearer_auth() {
    let (native_url, captured) = fixture(concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"hello\",\"reasoning_content\":\"plan \",\"tool_calls\":[{\"index\":0,\"id\":\"call-2\",\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"a\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":7,\"prompt_tokens_details\":{\"cached_tokens\":20}}}\n\n",
        "data: [DONE]\n\n"
    ), 200).await;
    let url = native_url.replace("/v1/generate", "/provider/v1/chat/completions");
    let provider = HttpProvider::new(
        Kind::CommandCode,
        "deepseek/deepseek-v4.1-flash",
        Secret::new("fixture-key"),
        Some(&url),
        None,
    )
    .unwrap()
    .with_reasoning(Some(ReasoningEffort::Medium))
    .unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    let reply = provider
        .stream(request(), tx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(reply.text, "hello");
    assert_eq!(reply.reasoning, "plan ");
    assert_eq!(reply.tool_calls.len(), 1);
    assert_eq!(reply.tool_calls[0].arguments, json!({"path":"a"}));
    assert_eq!(reply.usage.input_tokens, 100);
    assert_eq!(reply.usage.cache_read_tokens, 20);
    assert_eq!(reply.usage.output_tokens, 7);
    assert_eq!(reply.stop_reason, "tool_calls");
    let mut ready = false;
    while let Ok(event) = rx.try_recv() {
        ready |= matches!(event, ModelEvent::ToolCallReady(_));
    }
    assert!(ready);
    let wire = captured.await.unwrap();
    assert!(wire.starts_with("POST /provider/v1/chat/completions "));
    assert!(
        wire.to_ascii_lowercase()
            .contains("authorization: bearer fixture-key")
    );
    let body: Value = serde_json::from_str(wire.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert!(body.get("params").is_none());
    assert_eq!(body["reasoning_effort"], "medium");
}

#[test]
fn payload_uses_the_generate_wire_shape() {
    let provider = HttpProvider::new(
        Kind::CommandCode,
        "gpt-6-sol",
        Secret::new("fixture-key"),
        Some("https://api.commandcode.ai/v1/generate"),
        None,
    )
    .unwrap()
    .with_reasoning(Some(ReasoningEffort::High))
    .unwrap();
    let body = provider.payload(&request()).unwrap();
    assert_eq!(body["permissionMode"], "standard");
    assert_eq!(body["memory"], Value::Null);
    let params = &body["params"];
    assert_eq!(params["model"], "gpt-6-sol");
    assert_eq!(params["system"], "host policy");
    assert_eq!(params["max_tokens"], 64);
    assert_eq!(params["stream"], true);
    assert_eq!(params["reasoning_effort"], "high");
    assert_eq!(params["tools"][0]["name"], "read");
    assert_eq!(params["tools"][0]["input_schema"]["type"], "object");
    let messages = params["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["content"][0]["text"], "hello");
    let assistant = messages[1]["content"].as_array().unwrap();
    assert_eq!(assistant[0], json!({"type":"reasoning","text":"plan"}));
    assert_eq!(assistant[1], json!({"type":"text","text":"checking"}));
    assert_eq!(
        assistant[2],
        json!({
            "type":"tool-call",
            "toolCallId":"call-1",
            "toolName":"read",
            "input":{"path":"a"}
        })
    );
    assert_eq!(messages[2]["role"], "tool");
    assert_eq!(messages[2]["content"][0]["toolName"], "read");
    assert_eq!(messages[2]["content"][0]["toolCallId"], "call-1");
    assert_eq!(messages[2]["content"][0]["output"]["value"], "ok");
}

#[tokio::test]
async fn generate_stream_parses_text_reasoning_tools_usage_and_headers() {
    let (url, captured) = fixture(concat!(
        "{\"type\":\"reasoning-delta\",\"text\":\"plan \"}\n",
        "{\"type\":\"text-delta\",\"text\":\"hello \"}\n",
        "{\"type\":\"text-delta\",\"text\":\"world\"}\n",
        "{\"type\":\"tool-call\",\"toolCallId\":\"call-1\",\"toolName\":\"read\",\"input\":{\"path\":\"a\"}}\n",
        "{\"type\":\"finish\",\"finishReason\":\"tool-calls\",\"rawFinishReason\":\"tool-calls\",\"totalUsage\":{\"inputTokens\":120,\"outputTokens\":7,\"inputTokenDetails\":{\"cacheReadTokens\":20,\"cacheWriteTokens\":10}}}"
    ), 200).await;
    let provider = HttpProvider::new(
        Kind::CommandCode,
        "gpt-6-sol",
        Secret::new("fixture-key"),
        Some(&url),
        None,
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    let reply = provider
        .stream(request(), tx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(reply.text, "hello world");
    assert_eq!(reply.reasoning, "plan ");
    assert_eq!(reply.tool_calls.len(), 1);
    assert_eq!(reply.tool_calls[0].id, "call-1");
    assert_eq!(reply.tool_calls[0].name, "read");
    assert_eq!(reply.tool_calls[0].arguments, json!({"path":"a"}));
    assert_eq!(reply.usage.input_tokens, 90);
    assert_eq!(reply.usage.output_tokens, 7);
    assert_eq!(reply.usage.cache_read_tokens, 20);
    assert_eq!(reply.usage.cache_write_tokens, 10);
    assert_eq!(reply.stop_reason, "tool_calls");
    assert!(!reply.truncated);
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ModelEvent::TextDelta(_)))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ModelEvent::ReasoningDelta(_)))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ModelEvent::ToolCallReady(_)))
    );

    let wire = captured.await.unwrap();
    let lower = wire.to_ascii_lowercase();
    assert!(lower.contains("authorization: bearer fixture-key"));
    assert!(lower.contains("user-agent: spore"));
    // Without this header the API answers 403 upgrade_required.
    assert!(lower.contains("x-command-code-version: 1.96.2"));
    let body: Value = serde_json::from_str(wire.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["params"]["model"], "gpt-6-sol");
    assert_eq!(body["permissionMode"], "standard");
    // The API rejects a string here with 400.
    assert_eq!(body["config"]["structure"], json!([]));
}

#[tokio::test]
async fn stream_error_before_output_is_quota_and_after_output_is_not() {
    let (url, _) = fixture(
        "{\"type\":\"error\",\"error\":{\"message\":\"premium_credits_exhausted\",\"statusCode\":429}}\n",
        200,
    )
    .await;
    let provider = HttpProvider::new(
        Kind::CommandCode,
        "gpt-6-sol",
        Secret::new("fixture-key"),
        Some(&url),
        None,
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(64);
    assert!(matches!(
        provider
            .stream(request(), tx, CancellationToken::new())
            .await,
        Err(ModelError::Quota)
    ));

    let (url, _) = fixture(concat!(
        "{\"type\":\"text-delta\",\"text\":\"partial\"}\n",
        "{\"type\":\"error\",\"error\":{\"message\":\"premium_credits_exhausted\",\"statusCode\":429}}\n"
    ), 200).await;
    let provider = HttpProvider::new(
        Kind::CommandCode,
        "gpt-6-sol",
        Secret::new("fixture-key"),
        Some(&url),
        None,
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(64);
    let error = provider
        .stream(request(), tx, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ModelError::ProviderRejected { status: 429, .. }
    ));
}

async fn byte_stream_fixture(body: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = socket.set_nodelay(true);
        let mut bytes = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = socket.read(&mut buffer).await.unwrap();
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..read]);
            if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
                let length: usize = headers
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("content-length: ")
                            .map(|value| value.parse().unwrap())
                    })
                    .unwrap_or(0);
                if bytes.len() >= end + 4 + length {
                    break;
                }
            }
        }
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        for byte in header.as_bytes().iter().chain(body.as_bytes()) {
            if socket.write_all(&[*byte]).await.is_err() {
                break;
            }
        }
    });
    format!("http://{address}/v1/generate")
}

async fn byte_by_byte_stream(size: usize) -> (String, std::time::Duration) {
    let text = "x".repeat(size);
    let body = format!(
        "{}\n{}\n",
        json!({"type":"text-delta","text":text}),
        json!({"type":"finish","finishReason":"stop","totalUsage":{"inputTokens":4,"outputTokens":2}})
    );
    let url = byte_stream_fixture(body).await;
    let provider = HttpProvider::new(
        Kind::CommandCode,
        "gpt-6-sol",
        Secret::new("fixture-key"),
        Some(&url),
        None,
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(64);
    let started = std::time::Instant::now();
    let reply = provider
        .stream(request(), tx, CancellationToken::new())
        .await
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(reply.text, text);
    assert_eq!(reply.stop_reason, "stop");
    (reply.text, elapsed)
}

#[tokio::test]
async fn byte_by_byte_stream_lines_parse_correctly_and_scale_linearly() {
    let (small_text, small) = byte_by_byte_stream(1_024).await;
    let (large_text, large) = byte_by_byte_stream(8_192).await;
    assert_eq!(small_text.len(), 1_024);
    assert_eq!(large_text.len(), 8_192);
    assert!(
        large < small * 30 + std::time::Duration::from_millis(100),
        "8192-byte line took {large:?}, 1024-byte line took {small:?}"
    );
}
