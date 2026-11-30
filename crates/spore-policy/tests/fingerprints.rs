use spore_policy::*;
use tokio_util::sync::CancellationToken;

async fn check(environment: &dyn ExecutionEnvironment, workspace: &std::path::Path) {
    std::fs::write(workspace.join("input"), b"one\0binary").unwrap();
    let before = environment
        .execute(
            Operation::Fingerprint {
                path: "input".into(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(before.stdout.len(), 64);
    assert!(!before.stdout.contains("binary"));
    std::fs::write(workspace.join("input"), b"two\0binary").unwrap();
    let after = environment
        .execute(
            Operation::Fingerprint {
                path: "input".into(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_ne!(before.stdout, after.stdout);
    for path in ["missing", ".", "/etc/shadow"] {
        assert!(
            environment
                .execute(
                    Operation::Fingerprint { path: path.into() },
                    CancellationToken::new()
                )
                .await
                .is_err()
        );
    }
    std::fs::write(workspace.join("large"), vec![b'x'; 1_048_577]).unwrap();
    assert!(
        environment
            .execute(
                Operation::Fingerprint {
                    path: "large".into()
                },
                CancellationToken::new()
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn fingerprints_are_bounded_and_authorized() {
    let root = tempfile::tempdir().unwrap();
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    check(environment.as_ref(), root.path()).await;
    environment.shutdown().await.unwrap();
}

#[cfg(all(unix, feature = "sandbox-tests"))]
#[tokio::test]
async fn isolated_fingerprints_use_worker_paths() {
    let root = tempfile::tempdir().unwrap();
    let backend = bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let environment = backend
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    check(environment.as_ref(), root.path()).await;
    environment.shutdown().await.unwrap();
}
