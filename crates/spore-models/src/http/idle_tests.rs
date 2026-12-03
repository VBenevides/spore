use super::*;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

#[tokio::test]
async fn idle_body_closes_the_http_response() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        let mut length = 0;
        loop {
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse::<usize>().unwrap();
            }
        }
        socket.read_exact(&mut vec![0; length]).await.unwrap();
        let chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
        socket.get_mut().write_all(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{chunk}\r\n", chunk.len()
        ).as_bytes()).await.unwrap();
        // Keep the body open. Dropping the timed-out response must close it.
        assert_eq!(socket.read(&mut [0; 1]).await.unwrap(), 0);
    });
    let provider = HttpProvider::new(
        Kind::OpenAi,
        "fixture",
        Secret::new("fixture"),
        Some(&format!("http://{address}/stream")),
        None,
    )
    .unwrap();
    let request = Request {
        system: String::new(),
        messages: vec![crate::Message::user("work")],
        tools: vec![],
        max_output_tokens: 10,
    };
    let (tx, mut rx) = mpsc::channel(32);
    let task =
        tokio::spawn(async move { provider.stream(request, tx, CancellationToken::new()).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await.expect("stream ended before partial text") {
                ModelEvent::TextDelta(text) => {
                    assert_eq!(text, "partial");
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    tokio::time::pause();
    tokio::task::yield_now().await;
    tokio::time::advance(STREAM_IDLE_TIMEOUT + Duration::from_secs(1)).await;
    assert!(matches!(
        task.await.unwrap(),
        Err(ModelError::StreamIdleTimeout)
    ));
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn missing_headers_or_chunk_times_out_after_two_minutes() {
    let started = tokio::time::Instant::now();
    let result = stream_read(
        std::future::pending::<Result<(), ModelError>>(),
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(result, Err(ModelError::StreamIdleTimeout)));
    assert_eq!(started.elapsed(), Duration::from_secs(120));
}

#[tokio::test(start_paused = true)]
async fn each_chunk_gets_a_fresh_idle_deadline() {
    let started = tokio::time::Instant::now();
    for _ in 0..4 {
        let chunk = stream_read(
            async {
                tokio::time::sleep(Duration::from_secs(100)).await;
                Ok(Some(vec![1_u8]))
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(chunk, Some(vec![1]));
    }
    assert_eq!(started.elapsed(), Duration::from_secs(400));
    assert_eq!(REQUEST_TIMEOUT, Duration::from_secs(1800));
}

#[tokio::test(start_paused = true)]
async fn cancellation_interrupts_an_idle_read() {
    let cancel = CancellationToken::new();
    let other = cancel.clone();
    let started = tokio::time::Instant::now();
    let trigger = async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        other.cancel();
    };
    let read = stream_read(std::future::pending::<Result<(), ModelError>>(), &cancel);
    let (result, ()) = tokio::join!(read, trigger);
    assert!(matches!(result, Err(ModelError::Cancelled)));
    assert_eq!(started.elapsed(), Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn eof_and_transport_errors_are_not_idle_timeouts() {
    assert!(
        stream_read(
            async { Ok::<_, ModelError>(None::<Vec<u8>>) },
            &CancellationToken::new()
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(matches!(
        stream_read(
            async { Err::<(), _>(ModelError::Provider("fixture".into())) },
            &CancellationToken::new()
        )
        .await,
        Err(ModelError::Provider(_))
    ));
}
