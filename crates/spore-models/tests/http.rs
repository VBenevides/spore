use spore_models::{auth::Secret, http::*, *};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

async fn endpoint(body: &'static str, status: u16) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = vec![0; 65536];
        let _ = socket.read(&mut request).await;
        let response = format!(
            "HTTP/1.1 {status} OK\r\nContent-Type: text/event-stream\r\nx-request-id: req-fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        for part in response.as_bytes().chunks(7) {
            socket.write_all(part).await.unwrap();
        }
    });
    format!("http://{address}/stream")
}
fn request() -> Request {
    Request {
        system: "code safely".into(),
        messages: vec![Message::user("hello")].into(),
        tools: vec![],
        max_output_tokens: 100,
    }
}

#[tokio::test]
async fn compatible_endpoint_streams_chat_without_an_api_key() {
    let url = endpoint("data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n", 200).await;
    let provider = HttpProvider::new(
        Kind::OpenAiCompatible,
        "local-model",
        Secret::new(String::new()),
        Some(&url),
        None,
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(16);
    let reply = provider
        .stream(request(), tx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(reply.text, "hello");
}

#[tokio::test]
async fn fragmented_chat_stream_normalizes_text_and_usage() {
    let url = endpoint("data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n", 200).await;
    let provider = HttpProvider::new(
        Kind::OpenAi,
        "test-model",
        Secret::new("fake-key"),
        Some(&url),
        None,
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(16);
    let reply = provider
        .stream(request(), tx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(reply.text, "hello");
    assert_eq!(reply.usage.input_tokens, 10);
    assert!(matches!(rx.recv().await, Some(ModelEvent::RequestSent)));
    match rx.recv().await {
        Some(ModelEvent::ResponseHeaders {
            status,
            retries,
            headers,
        }) => {
            assert_eq!(status, 200);
            assert_eq!(retries, 0);
            assert_eq!(
                headers.get("x-request-id").map(String::as_str),
                Some("req-fixture")
            );
        }
        other => panic!("expected response headers, got {other:?}"),
    }
    assert!(matches!(rx.recv().await, Some(ModelEvent::FirstResponse)));
    assert!(matches!(rx.recv().await, Some(ModelEvent::TextDelta(s)) if s == "hello"));
}

#[tokio::test]
async fn done_sentinel_ends_a_stream_that_omits_finish_reason() {
    // Gateways forward DeepSeek-style streams that end at the sentinel without a
    // chunk carrying finish_reason. The sentinel is the terminal event.
    let url = endpoint(
        "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\ndata: [DONE]\n\n",
        200,
    )
    .await;
    let provider = HttpProvider::new(
        Kind::OpenAi,
        "test-model",
        Secret::new("fake-key"),
        Some(&url),
        None,
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(16);
    let reply = provider
        .stream(request(), tx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(reply.text, "hello");
    assert!(!reply.truncated);
}

#[tokio::test]
async fn a_stream_without_any_terminal_marker_still_fails() {
    let url = endpoint(
        "data: {\"choices\":[{\"delta\":{\"content\":\"cut\"}}]}\n\n",
        200,
    )
    .await;
    let provider = HttpProvider::new(
        Kind::OpenAi,
        "test-model",
        Secret::new("fake-key"),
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
    assert!(
        error.contains("terminal event"),
        "unexpected error: {error}"
    );
}

#[tokio::test]
async fn incomplete_stream_and_http_errors_stay_visible() {
    for (body, status) in [("data: {}\n\n", 200), ("sensitive error payload", 401)] {
        let url = endpoint(body, status).await;
        let provider = HttpProvider::new(
            Kind::Anthropic,
            "test",
            Secret::new("fake"),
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
        assert!(!error.contains("sensitive error payload"));
    }
}

#[test]
fn claude_subscription_and_codex_have_separate_request_shapes() {
    let claude = HttpProvider::new(
        Kind::Claude,
        "claude-sonnet-4-6",
        Secret::new("fake"),
        None,
        None,
    )
    .unwrap();
    assert!(
        claude.payload(&request()).unwrap()["system"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Claude Code")
    );
    let codex = HttpProvider::new(
        Kind::Codex,
        "gpt-5.1-codex",
        Secret::new("fake"),
        None,
        Some("account".into()),
    )
    .unwrap();
    let body = codex.payload(&request()).unwrap();
    assert_eq!(body["store"], false);
    assert!(body.get("input").is_some());
    assert!(body.get("max_tokens").is_none());
}
