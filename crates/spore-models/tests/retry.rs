use spore_models::{auth::Secret, http::*, *};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

const SUCCESS: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
async fn endpoint(
    responses: Vec<(u16, &'static str, &'static str)>,
) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    let task = tokio::spawn(async move {
        for (status, headers, body) in responses {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 2048];
            loop {
                let read = socket.read(&mut buffer).await.unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                assert!(request.len() < 65536);
                if let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                    let header = std::str::from_utf8(&request[..end]).unwrap();
                    let length = header
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|value| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            observed.fetch_add(1, Ordering::SeqCst);
            let response = format!(
                "HTTP/1.1 {status} Fixture\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    (format!("http://{address}/stream"), count, task)
}
fn provider(url: &str, retries: usize) -> HttpProvider {
    HttpProvider::new(
        Kind::OpenAi,
        "fixture",
        Secret::new("fixture-key"),
        Some(url),
        None,
    )
    .unwrap()
    .with_retries(retries)
    .unwrap()
}
fn request() -> Request {
    Request {
        system: "fixture".into(),
        messages: vec![Message::user("work")].into(),
        tools: vec![],
        max_output_tokens: 10,
    }
}

#[tokio::test]
async fn transient_rejections_retry_within_the_explicit_budget() {
    let (url, count, task) = endpoint(vec![
        (503, "", "untrusted payload"),
        (502, "Retry-After: 0\r\n", "bad gateway"),
        (200, "", SUCCESS),
    ])
    .await;
    let (tx, _rx) = mpsc::channel(16);
    assert_eq!(
        provider(&url, 2)
            .stream(request(), tx, CancellationToken::new())
            .await
            .unwrap()
            .text,
        "done"
    );
    task.await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 3);
}
#[tokio::test]
async fn exhausted_retries_preserve_the_final_failure_without_sensitive_payloads() {
    let (url, count, task) = endpoint(vec![
        (503, "", "private response"),
        (503, "", "private response"),
        (503, "", "private response"),
    ])
    .await;
    let (tx, _rx) = mpsc::channel(16);
    let error = provider(&url, 2)
        .stream(request(), tx, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ModelError::RetryExhausted { attempts: 3, .. }
    ));
    assert!(std::error::Error::source(&error).is_some());
    assert!(!error.to_string().contains("private response"));
    task.await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 3);
}
#[tokio::test]
async fn terminal_status_long_guidance_and_partial_streams_are_not_replayed() {
    for (status, headers, body) in [
        (401, "", "unauthorized"),
        (429, "Retry-After: 0\r\n", "limited"),
        (429, "Retry-After: 120\r\n", "limited"),
        (
            503,
            "Retry-After: Wed, 21 Oct 2030 07:28:00 GMT\r\n",
            "unavailable",
        ),
        (
            200,
            "",
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
        ),
    ] {
        let (url, count, task) = endpoint(vec![(status, headers, body)]).await;
        let (tx, _rx) = mpsc::channel(16);
        assert!(
            provider(&url, 2)
                .stream(request(), tx, CancellationToken::new())
                .await
                .is_err()
        );
        task.await.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}
#[tokio::test]
async fn truncated_chat_tool_call_reports_an_actionable_error_without_raw_arguments() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",",
        "\"function\":{\"name\":\"write\",\"arguments\":\"{\\\"path\\\":\\\"notes.txt\\\",",
        "\\\"content\\\":\\\"partial\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let (url, count, task) = endpoint(vec![(200, "", body)]).await;
    let (tx, _rx) = mpsc::channel(16);
    let error = provider(&url, 0)
        .stream(request(), tx, CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("model output was truncated while generating a tool call"));
    assert!(!error.contains("notes.txt"));
    assert!(!error.contains("partial"));
    assert!(!error.contains("incomplete JSON"));
    task.await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn truncated_chat_finish_reason_still_returns_a_complete_tool_call() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",",
        "\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"notes.txt\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let (url, _count, task) = endpoint(vec![(200, "", body)]).await;
    let (tx, _rx) = mpsc::channel(16);
    let reply = provider(&url, 0)
        .stream(request(), tx, CancellationToken::new())
        .await
        .unwrap();
    assert!(reply.truncated);
    assert_eq!(reply.tool_calls.len(), 1);
    assert_eq!(reply.tool_calls[0].name, "read");
    assert_eq!(reply.tool_calls[0].arguments["path"], "notes.txt");
    task.await.unwrap();
}

#[tokio::test]
async fn cancellation_stops_backoff_and_default_transport_does_not_retry() {
    let (url, count, task) = endpoint(vec![(503, "Retry-After: 2\r\n", "wait")]).await;
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let observed = count.clone();
    let stop = async move {
        while observed.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        token.cancel();
    };
    let (tx, _rx) = mpsc::channel(16);
    let provider = provider(&url, 2);
    let (result, _) = tokio::join!(provider.stream(request(), tx, cancel), stop);
    assert!(matches!(result, Err(ModelError::Cancelled)));
    task.await.unwrap();
    let (url, count, task) = endpoint(vec![(503, "", "failure")]).await;
    let (tx, _rx) = mpsc::channel(16);
    let error = HttpProvider::new(
        Kind::OpenAi,
        "fixture",
        Secret::new("fake"),
        Some(&url),
        None,
    )
    .unwrap()
    .stream(request(), tx, CancellationToken::new())
    .await
    .unwrap_err();
    assert!(!matches!(error, ModelError::RetryExhausted { .. }));
    task.await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
}
