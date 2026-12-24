use serde_json::json;
use spore_models::{
    auth::Secret,
    http::{HttpProvider, Kind},
    *,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;
fn request() -> Request {
    Request {
        system: "Code safely.".into(),
        messages: vec![Message::user("Hi")].into(),
        tools: vec![],
        max_output_tokens: 10,
    }
}
#[test]
fn catalog_models_select_their_transport_and_limits_without_changing_billing() {
    let provider = HttpProvider::new(
        Kind::OpenAi,
        "gpt-6.1-sol",
        Secret::new("fixture"),
        None,
        None,
    )
    .unwrap();
    let body = provider.payload(&request()).unwrap();
    assert!(body.get("input").is_some());
    assert_eq!(body["max_output_tokens"], 10);
    assert_eq!(
        provider.model().context_tokens,
        spore_models::catalog::find(Kind::OpenAi, "gpt-6.1-sol")
            .unwrap()
            .context_tokens
    );
    let codex = HttpProvider::new(
        Kind::Codex,
        "gpt-6.1-sol",
        Secret::new("fixture"),
        None,
        Some("fixture-account".into()),
    )
    .unwrap();
    assert!(
        codex
            .payload(&request())
            .unwrap()
            .get("max_output_tokens")
            .is_none()
    );
    let legacy = HttpProvider::new(
        Kind::OpenAi,
        "gpt-6.1-sol",
        Secret::new("fixture"),
        Some("https://api.openai.com/v1/chat/completions"),
        None,
    )
    .unwrap();
    assert!(
        legacy
            .payload(&request())
            .unwrap()
            .get("messages")
            .is_some()
    );
}
#[tokio::test]
async fn openai_responses_streams_and_scopes_replay_to_the_same_route_and_model() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/responses", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut received = Vec::new();
        loop {
            let mut chunk = [0; 4096];
            let count = socket.read(&mut chunk).await.unwrap();
            assert!(count > 0);
            received.extend_from_slice(&chunk[..count]);
            if let Some(end) = received.windows(4).position(|v| v == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(&received[..end]);
                let length: usize = header
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|value| value.trim().parse().unwrap())
                    })
                    .unwrap();
                if received.len() >= end + 4 + length {
                    break;
                }
            }
        }
        let text = String::from_utf8(received).unwrap();
        assert!(text.starts_with("POST /responses"));
        assert!(!text.to_ascii_lowercase().contains("chatgpt-account-id"));
        let body =
            serde_json::from_str::<serde_json::Value>(text.split_once("\r\n\r\n").unwrap().1)
                .unwrap();
        assert!(body.get("input").is_some());
        let event = json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"reasoning","id":"r1","encrypted_content":"fixture-cipher"},{"type":"message","id":"m1","role":"assistant","content":[{"type":"output_text","text":"Hello"}]}],"usage":{"input_tokens":2,"output_tokens":1}}});
        let data = format!("data: {event}\n\n");
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            data.len()
        );
        socket.write_all(header.as_bytes()).await.unwrap();
        socket.write_all(data.as_bytes()).await.unwrap();
    });
    let provider = HttpProvider::new(
        Kind::OpenAi,
        "gpt-6.1-sol",
        Secret::new("fixture"),
        Some(&url),
        None,
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(16);
    let reply = provider
        .stream(request(), tx, CancellationToken::new())
        .await
        .unwrap();
    server.await.unwrap();
    assert_eq!(reply.text, "Hello");
    let message = Message {
        role: "assistant".into(),
        text: reply.text,
        tool_calls: vec![],
        tool_call_id: None,
        is_error: false,
        images: vec![],
        provider_data: reply.provider_data,
    };
    let mut replay = request();
    replay.messages.push(message);
    assert!(
        provider
            .payload(&replay)
            .unwrap()
            .to_string()
            .contains("fixture-cipher")
    );
    let other = HttpProvider::new(
        Kind::Codex,
        "gpt-6.1-sol",
        Secret::new("fixture"),
        None,
        Some("fixture-account".into()),
    )
    .unwrap();
    assert!(
        !other
            .payload(&replay)
            .unwrap()
            .to_string()
            .contains("fixture-cipher")
    );
    let changed = HttpProvider::new(
        Kind::OpenAi,
        "gpt-4.1-mini",
        Secret::new("fixture"),
        None,
        None,
    )
    .unwrap();
    assert!(
        !changed
            .payload(&replay)
            .unwrap()
            .to_string()
            .contains("fixture-cipher")
    );
}
