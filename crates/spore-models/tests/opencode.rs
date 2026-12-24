use serde_json::{Value, json};
use spore_models::{
    auth::Secret,
    discovery,
    http::{HttpProvider, Kind},
    *,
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
        messages: vec![Message::user("hello")].into(),
        tools: vec![ToolDefinition {
            name: "read".into(),
            description: "read a file".into(),
            parameters: json!({"type":"object","properties":{"path":{"type":"string"}}}),
        }],
        max_output_tokens: 64,
    }
}

async fn fixture(body: &'static str, status: u16) -> (String, oneshot::Receiver<String>) {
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
        tx.send(String::from_utf8(bytes).unwrap()).unwrap();
        let response = format!(
            "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        for part in response.as_bytes().chunks(11) {
            if socket.write_all(part).await.is_err() {
                break;
            }
        }
    });
    (format!("http://{address}/chat/completions"), rx)
}

#[tokio::test]
async fn both_routes_use_bearer_chat_streaming_and_preserve_tool_calls_and_usage() {
    for kind in [Kind::OpenCode, Kind::OpenCodeGo] {
        let (url, captured) = fixture(concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"a\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3}}\n\n",
            "data: [DONE]\n\n"
        ), 200).await;
        let provider = HttpProvider::new(
            kind,
            "kimi-k3",
            Secret::new("fixture-key"),
            Some(&url),
            None,
        )
        .unwrap();
        let (tx, _rx) = mpsc::channel(32);
        let reply = provider
            .stream(request(), tx, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(reply.text, "hello");
        assert_eq!(reply.tool_calls[0].arguments, json!({"path":"a"}));
        assert_eq!(reply.usage.input_tokens, 12);
        let wire = captured.await.unwrap();
        assert!(
            wire.to_ascii_lowercase()
                .contains("authorization: bearer fixture-key")
        );
        assert!(!wire.to_ascii_lowercase().contains("x-api-key:"));
        let body: Value = serde_json::from_str(wire.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["model"], "kimi-k3");
        assert!(body["messages"].is_array());
        assert!(body["tools"].is_array());
    }
}

#[test]
fn identities_keys_models_and_billing_routes_are_separate() {
    assert_eq!(Kind::OpenCode.credential_id(), "opencode");
    assert_eq!(Kind::OpenCodeGo.credential_id(), "opencode-go");
    assert_eq!(Kind::OpenCode.api_key_variable(), "OPENCODE_API_KEY");
    assert_eq!(Kind::OpenCodeGo.api_key_variable(), "OPENCODE_GO_API_KEY");
    assert!(!Kind::OpenCode.subscription() && !Kind::OpenCodeGo.subscription());
    assert!(!Kind::OpenCode.supports_device_login());
    assert!(Kind::OpenCodeGo.supports_device_login());
    for kind in [Kind::OpenAi, Kind::Anthropic, Kind::Codex, Kind::Claude] {
        assert!(!kind.supports_device_login());
    }
    assert_eq!(
        serde_json::to_value(Kind::OpenCodeGo).unwrap(),
        "opencode-go"
    );
    assert_eq!(
        serde_json::from_value::<Kind>(json!("opencode")).unwrap(),
        Kind::OpenCode
    );
    assert!(Kind::OpenCodeGo.billing_label().contains("Go subscription"));
    for kind in [Kind::OpenCode, Kind::OpenCodeGo] {
        assert!(discovery::supported(kind));
        for suffix in ["responses", "messages"] {
            assert!(
                HttpProvider::new(
                    kind,
                    "kimi-k3",
                    Secret::new("fixture"),
                    Some(&format!("http://127.0.0.1:9/{suffix}")),
                    None
                )
                .is_err()
            );
        }
        assert!(
            HttpProvider::new(
                kind,
                "kimi-k3",
                Secret::new("fixture"),
                Some("http://example.test/chat/completions"),
                None
            )
            .is_err()
        );
    }
}

#[tokio::test]
async fn go_400_includes_only_normalized_safe_error_metadata() {
    let body = r#"{"error":{"code":"invalid_request_error","type":"invalid_request_error","param":"messages","message":"private https://example.test/secret?token=value"}}"#;
    let (url, captured) = fixture(body, 400).await;
    let provider = HttpProvider::new(
        Kind::OpenCodeGo,
        "kimi-k3",
        Secret::new("fixture-key"),
        Some(&url),
        None,
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(16);
    let error = provider
        .stream(request(), tx, CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("HTTP 400"));
    assert!(error.contains("error.code=invalid_request_error"));
    assert!(error.contains("error.type=invalid_request_error"));
    assert!(error.contains("error.param=messages"));
    for secret in ["private", "https://", "token=value", "fixture-key"] {
        assert!(!error.contains(secret), "{secret}");
    }
    captured.await.unwrap();

    let (url, captured) = fixture(
        r#"{"error":{"code":"SECRET TOKEN","type":"https://example.test/secret","param":"messages[0]","message":"private"}}"#,
        400,
    )
    .await;
    let provider = HttpProvider::new(
        Kind::OpenCodeGo,
        "kimi-k3",
        Secret::new("fixture-key"),
        Some(&url),
        None,
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(16);
    let error = provider
        .stream(request(), tx, CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    for unsafe_text in ["SECRET TOKEN", "https://", "messages[0]", "private"] {
        assert!(!error.contains(unsafe_text), "{unsafe_text}");
    }
    captured.await.unwrap();
}

#[tokio::test]
async fn rejected_and_incomplete_streams_fail_without_exposing_body_or_switching_route() {
    for kind in [Kind::OpenCode, Kind::OpenCodeGo] {
        for (body, status) in [("private rejected payload", 401), ("data: {}\n\n", 200)] {
            let (url, captured) = fixture(body, status).await;
            let provider = HttpProvider::new(
                kind,
                "kimi-k3",
                Secret::new("fixture-key"),
                Some(&url),
                None,
            )
            .unwrap();
            let (tx, _rx) = mpsc::channel(16);
            let error = provider
                .stream(request(), tx, CancellationToken::new())
                .await
                .unwrap_err()
                .to_string();
            assert!(!error.contains("private rejected payload"));
            assert!(!error.contains("fixture-key"));
            captured.await.unwrap();
        }
    }
}
