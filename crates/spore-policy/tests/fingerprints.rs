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
    let batch = environment
        .execute(
            Operation::ReadBatch {
                requests: (0..64)
                    .map(|_| ReadBatchRequest::fingerprint("input"))
                    .collect(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let entries: Vec<ReadBatchEntry> = serde_json::from_str(&batch.stdout).unwrap();
    assert_eq!(entries.len(), 64);
    assert!(entries.iter().all(
        |entry| entry.error.is_none() && entry.hash.as_deref() == Some(before.stdout.as_str())
    ));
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

#[tokio::test]
async fn read_batch_returns_per_file_errors_hashes_and_text_ranges() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("one"), "alpha\nbeta\n").unwrap();
    std::fs::write(root.path().join("two"), "gamma\n").unwrap();
    std::fs::write(root.path().join(".env"), "secret").unwrap();
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let requests = vec![
        ReadBatchRequest::fingerprint("one"),
        ReadBatchRequest::fingerprint(".env"),
        ReadBatchRequest::fingerprint("two"),
        ReadBatchRequest::text("one", 2, 5),
    ];
    let output = environment
        .execute(Operation::ReadBatch { requests }, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(output.exit_code, 0);
    let entries: Vec<ReadBatchEntry> = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0].hash.as_ref().map(String::len), Some(64));
    assert!(entries[0].error.is_none());
    assert!(entries[1].denied, "{entries:?}");
    assert!(entries[1].error.is_some());
    assert!(entries[1].hash.is_none());
    assert!(entries[2].error.is_none());
    assert!(entries[3].error.is_none());
    assert_eq!(entries[3].start, Some(2));
    assert_eq!(entries[3].end, Some(2));
    assert_eq!(
        entries[3].version.as_deref(),
        entries[0].hash.as_deref(),
        "a text read reports the same version as the content hash"
    );
    // A content change changes the version at once, so a later receipt cannot
    // claim the old version.
    let old_version = entries[3].version.clone();
    std::fs::write(root.path().join("one"), "changed\n").unwrap();
    let output = environment
        .execute(
            Operation::ReadBatch {
                requests: vec![ReadBatchRequest::text("one", 1, 1)],
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let entries: Vec<ReadBatchEntry> = serde_json::from_str(&output.stdout).unwrap();
    assert_ne!(entries[0].version, old_version);
    environment.shutdown().await.unwrap();
}
