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
async fn framing_rejects_unterminated_and_oversized_input() {
    assert!(
        read_frame(&mut BufReader::new(&b"unfinished"[..]))
            .await
            .is_err()
    );
    let bytes = vec![b'x'; spore_protocol::MAX_FRAME_BYTES + 1];
    assert!(
        read_frame(&mut BufReader::new(bytes.as_slice()))
            .await
            .is_err()
    );
}
