use spore_policy::{ExecutionError, ExecutionProfile, Operation, select_backend};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn timeout_keeps_partial_output_private_and_does_not_replay_side_effects() {
    let root = tempfile::tempdir().unwrap();
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let error = environment.execute(Operation::Shell {
        command: "printf 'once\\n' >> effects; printf 'partial stdout\\n'; printf 'partial stderr\\n' >&2; sleep 30 & wait".into(),
        timeout_ms: 300,
    }, CancellationToken::new()).await.unwrap_err();
    assert!(matches!(error, ExecutionError::Failed(_)));
    let text = error.to_string();
    for expected in [
        "command deadline exceeded",
        "process group terminated",
        "command was not retried",
        "partial stdout",
        "partial stderr",
        "Full output:",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert_eq!(
        std::fs::read_to_string(root.path().join("effects")).unwrap(),
        "once\n"
    );
    let capture = text
        .split("Full output: ")
        .nth(1)
        .unwrap()
        .split(" (private")
        .next()
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(std::path::Path::new(capture).join("stdout")).unwrap(),
        "partial stdout\n"
    );
    assert_eq!(
        std::fs::read_to_string(std::path::Path::new(capture).join("stderr")).unwrap(),
        "partial stderr\n"
    );
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(capture).unwrap().permissions().mode() & 0o077,
        0
    );
    std::fs::remove_dir_all(capture).unwrap();
    environment.shutdown().await.unwrap();
}

#[tokio::test]
async fn unicode_timeout_previews_are_bounded_and_valid_utf8() {
    let root = tempfile::tempdir().unwrap();
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let error = environment
        .execute(
            Operation::Shell {
                command: "i=0; while [ $i -lt 5000 ]; do printf '界'; i=$((i+1)); done; sleep 30"
                    .into(),
                timeout_ms: 500,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("command deadline exceeded"));
    assert!(error.len() < 18000, "{}", error.len());
    let capture = error
        .split("Full output: ")
        .nth(1)
        .unwrap()
        .split(" (private")
        .next()
        .unwrap();
    std::fs::remove_dir_all(capture).unwrap();
    environment.shutdown().await.unwrap();
}
