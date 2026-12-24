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
        tools: vec![ToolDefinition {
            name: "read".into(),
            description: "Read a file.".into(),
            parameters: json!({"type":"object","properties":{"path":{"type":"string"},"offset":{"type":"integer","minimum":1}},"required":["path"],"additionalProperties":false}),
        }],
        max_output_tokens: 100,
    }
}
#[test]
fn codex_explicitly_preserves_optional_tool_parameters() {
    let provider = HttpProvider::new(
        Kind::Codex,
        "fixture",
        Secret::new("fixture-token"),
        None,
        Some("fixture-account".into()),
    )
    .unwrap();
    let body = provider.payload(&request()).unwrap();
    assert_eq!(body["tools"][0]["strict"], false);
    assert_eq!(
        body["tools"][0]["parameters"],
        request().tools[0].parameters
    );
    assert_eq!(body["store"], false);
    assert_eq!(body["stream"], true);
}

async fn rejection_error(body: Vec<u8>, status: u16) -> ModelError {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 65536];
        let _ = socket.read(&mut request).await;
        let head = format!(
            "HTTP/1.1 {status} Rejected\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        if socket.write_all(head.as_bytes()).await.is_ok() {
            let _ = socket.write_all(&body).await;
        }
    });
    let provider = HttpProvider::new(
        Kind::Codex,
        "fixture",
        Secret::new("fixture-token"),
        Some(&url),
        Some("fixture-account".into()),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(16);
    provider
        .stream(request(), tx, CancellationToken::new())
        .await
        .unwrap_err()
}
async fn rejection(body: Vec<u8>, status: u16) -> String {
    rejection_error(body, status).await.to_string()
}

#[tokio::test]
async fn errors_explain_schema_and_model_rejections_without_echoing_provider_text() {
    for (body, expected) in [
        (
            json!({"error":{"code":"invalid_function_parameters","param":"tools[0].parameters","message":"Invalid schema. private-sensitive-text"}}),
            "tool schema rejected",
        ),
        (
            json!({"detail":"The 'private-sensitive-text' model is not supported when using Codex with a ChatGPT account."}),
            "model unavailable",
        ),
        (
            json!({"error":{"code":"model_not_found","message":"private-sensitive-text"}}),
            "model unavailable",
        ),
        (
            json!({"error":{"code":"unsupported_parameter","param":"temperature","message":"private-sensitive-text"}}),
            "unsupported request parameter",
        ),
    ] {
        let error = rejection(serde_json::to_vec(&body).unwrap(), 400).await;
        assert!(error.contains("Codex subscription HTTP 400"));
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("private-sensitive-text"));
        assert!(!error.contains("fixture-token"));
        assert!(!error.contains("fixture-account"));
    }
}

#[tokio::test]
async fn context_limit_rejections_are_typed_without_provider_text() {
    for body in [
        json!({"error":{"code":"context_length_exceeded","message":"private-sensitive-text"}}),
        json!({"error":{"type":"invalid_request_error","message":"prompt is too long: private-sensitive-text"}}),
        json!({"detail":"This model's maximum context length is 8192 tokens. private-sensitive-text"}),
    ] {
        let error = rejection_error(serde_json::to_vec(&body).unwrap(), 400).await;
        assert!(error.is_context_limit());
        assert!(matches!(error, ModelError::ContextLimit));
        assert!(!error.to_string().contains("private-sensitive-text"));
        assert!(!error.to_string().contains("fixture-token"));
        assert!(!error.to_string().contains("fixture-account"));
    }
}

#[tokio::test]
async fn unrecognized_malformed_and_oversized_error_bodies_stay_private() {
    for body in [b"private-sensitive-text".to_vec(), serde_json::to_vec(&json!({"error":{"code":"private-sensitive-text","param":"private-sensitive-text","message":"private-sensitive-text"}})).unwrap(), vec![b'x';65536]] {
        let error = rejection(body,400).await;
        assert!(error.contains("request rejected"));
        assert!(!error.contains("private-sensitive-text"));
        assert!(!error.contains(&"x".repeat(100)));
    }
}

#[tokio::test]
async fn stalled_rejection_bodies_have_a_deadline_and_allow_cancellation() {
    for cancel_early in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 65536];
            let _ = socket.read(&mut request).await;
            socket
                .write_all(b"HTTP/1.1 400 Rejected\r\nContent-Length: 100\r\n\r\n")
                .await
                .unwrap();
            let _ = ready_tx.send(());
            std::future::pending::<()>().await;
            drop(socket);
        });
        let provider = HttpProvider::new(
            Kind::Codex,
            "fixture",
            Secret::new("fixture-token"),
            Some(&url),
            Some("fixture-account".into()),
        )
        .unwrap();
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            let (tx, _rx) = mpsc::channel(16);
            provider.stream(request(), tx, task_cancel).await
        });
        ready_rx.await.unwrap();
        if cancel_early {
            cancel.cancel();
        }
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), task).await;
        server.abort();
        let _ = server.await;
        let error = result
            .expect("rejection body read must be bounded")
            .unwrap()
            .unwrap_err();
        if cancel_early {
            assert!(matches!(error, ModelError::Cancelled));
        } else {
            assert!(error.to_string().contains("HTTP 400: request rejected"));
        }
    }
}
