use spore_harness::{application::Application, config::Config};
use spore_server::{read_frame, serve};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncWrite, BufReader};
use tokio_util::sync::CancellationToken;

struct Stalled;
impl AsyncWrite for Stalled {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<io::Result<usize>> {
        Poll::Pending
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Pending
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}
#[tokio::test(start_paused = true)]
async fn slow_protocol_consumers_have_a_bounded_deadline() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let script = root.path().join("script.json");
    std::fs::write(&script, "[]").unwrap();
    let app = Application::open(
        Config {
            workspace: work,
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            script: Some(script),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    let input:&'static[u8]=b"{\"jsonrpc\":\"2.0\",\"id\":\"1\",\"method\":\"initialize\",\"params\":{\"version\":1}}\n";
    assert!(
        serve(app, input, Stalled, CancellationToken::new())
            .await
            .unwrap_err()
            .to_string()
            .contains("deadline")
    );
}
#[tokio::test]
async fn framing_accepts_large_input_but_rejects_unterminated_input() {
    for size in [10, 1_048_577] {
        let bytes = vec![b'x'; size];
        assert_eq!(
            read_frame(&mut BufReader::new(bytes.as_slice()))
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof,
        );
    }
    let text = "ação 🦀\n\"quoted\"\\".repeat(100_000);
    let mut bytes = serde_json::to_vec(&serde_json::json!({
        "jsonrpc":"2.0", "id":"large", "method":"prompt", "params":{"text":text}
    }))
    .unwrap();
    bytes.push(b'\n');
    assert!(bytes.len() > 1_048_576);
    let first = bytes.clone();
    bytes.extend_from_slice(b"{\"next\":true}\n");
    let mut reader = BufReader::with_capacity(127, bytes.as_slice());
    let received = read_frame(&mut reader).await.unwrap().unwrap();
    assert_eq!(received, first);
    match spore_protocol::decode_request(&received).unwrap().command {
        spore_protocol::Command::Prompt { text: actual, .. } => assert_eq!(actual, text),
        _ => panic!("expected prompt"),
    }
    assert_eq!(
        read_frame(&mut reader).await.unwrap().unwrap(),
        b"{\"next\":true}\n"
    );
    assert!(read_frame(&mut reader).await.unwrap().is_none());
}
