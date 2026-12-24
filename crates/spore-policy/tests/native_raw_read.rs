use spore_policy::{ExecutionEnvironment, ExecutionProfile, Operation, select_backend};
use tokio_util::sync::CancellationToken;
async fn environment(root: &std::path::Path) -> std::sync::Arc<dyn ExecutionEnvironment> {
    select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.into(),
            ..Default::default()
        })
        .await
        .unwrap()
}
#[tokio::test]
async fn sdk_raw_reads_are_bounded_regular_utf8_snapshots_and_never_read_receipts() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    let env = environment(root.path()).await;
    assert!(
        env.execute(
            Operation::ReadRaw {
                path: "missing".into()
            },
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    for bytes in [vec![0], vec![0xff], vec![b'x'; 1_048_577]] {
        std::fs::write(&path, bytes).unwrap();
        assert!(
            env.execute(
                Operation::ReadRaw {
                    path: "file".into()
                },
                CancellationToken::new()
            )
            .await
            .is_err()
        );
    }
    std::fs::write(&path, "zero\nfalse\n🦀\n").unwrap();
    let output = env
        .execute(
            Operation::ReadRaw {
                path: "file".into(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let snapshot: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(snapshot["text"], "zero\nfalse\n🦀\n");
    assert_eq!(snapshot["version"].as_str().unwrap().len(), 64);
    assert!(!output.stdout.contains("Read-Range:"));
    assert!(
        env.execute(
            Operation::ReadRaw { path: ".".into() },
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), "outside").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), root.path().join("link"))
            .unwrap();
        assert!(
            env.execute(
                Operation::ReadRaw {
                    path: "link".into()
                },
                CancellationToken::new()
            )
            .await
            .is_err()
        );
    }
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn sdk_raw_slices_return_only_the_range_and_hash_the_whole_file() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    let huge = format!("head\n{}\ntail\n", "x".repeat(800_000));
    std::fs::write(&path, &huge).unwrap();
    let env = environment(root.path()).await;
    let output = env
        .execute(
            Operation::ReadRawSlice {
                path: "file".into(),
                offset: 1,
                limit: 1,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let snapshot: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(snapshot["text"], "head");
    assert_eq!(snapshot["lines"], 4);
    assert_eq!(snapshot["plain_lines"], 3);
    assert_eq!(snapshot["version"].as_str().unwrap().len(), 64);
    assert!(output.stdout.len() < 1024);
    assert!(
        env.execute(
            Operation::ReadRawSlice {
                path: "file".into(),
                offset: 99,
                limit: 1,
            },
            CancellationToken::new(),
        )
        .await
        .is_err()
    );
    env.shutdown().await.unwrap();
}
