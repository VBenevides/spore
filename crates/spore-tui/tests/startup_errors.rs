use spore_tui::connection::{Connection, ServerMessage};
#[tokio::test]
async fn startup_exit_retains_bounded_stderr_after_transport_eof() {
    let (connection, mut events) = Connection::spawn(
        std::path::Path::new("/bin/sh"),
        &[
            "-c".into(),
            "printf 'spore-server: secret-path scan exceeds limit\\n' >&2; exit 7".into(),
        ],
    )
    .unwrap();
    while let Some(event) = events.recv().await {
        if matches!(event, ServerMessage::Closed(_)) {
            break;
        }
    }
    let error = connection.close().await.unwrap_err().to_string();
    assert!(error.contains("secret-path scan exceeds limit"), "{error}");
    assert!(error.contains('7'), "{error}");
}
#[tokio::test]
async fn startup_details_are_bounded() {
    let (connection, mut events) = Connection::spawn(
        std::path::Path::new("/bin/sh"),
        &["-c".into(), "printf '%09000d\\n' 0 >&2; exit 1".into()],
    )
    .unwrap();
    while let Some(event) = events.recv().await {
        if matches!(event, ServerMessage::Closed(_)) {
            break;
        }
    }
    let error = connection.close().await.unwrap_err().to_string();
    assert!(error.len() < 8300);
    assert!(error.contains("server exited"));
}
#[tokio::test]
async fn a_diagnostic_after_protocol_output_still_explains_the_exit() {
    // A replacement server reports its fatal start error after the first frame,
    // so these lines must reach the exit message.
    let (connection, mut events) = Connection::spawn(
        std::path::Path::new("/bin/sh"),
        &[
            "-c".into(),
            "printf '{}\\n'; sleep 0.1; printf 'later diagnostic\\n' >&2; exit 1".into(),
        ],
    )
    .unwrap();
    while let Some(event) = events.recv().await {
        if matches!(event, ServerMessage::Closed(_)) {
            break;
        }
    }
    let error = connection.close().await.unwrap_err().to_string();
    assert!(error.contains("later diagnostic"), "{error}");
}
