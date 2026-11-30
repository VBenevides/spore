use spore_policy::*;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn direct_backend_is_explicit_and_does_not_need_a_sandbox_runtime() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("hello"), "hello\nworld\n").unwrap();
    assert!(select_backend("docker").is_err());
    let backend = select_backend("none").unwrap();
    let env = backend
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!env.isolation().filesystem);
    assert_eq!(env.isolation().backend, "none");
    let output = env
        .execute(
            Operation::Read {
                path: "hello".into(),
                offset: 2,
                limit: 1,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    use sha2::{Digest, Sha256};
    assert_eq!(
        output.stdout,
        format!(
            "Version: {:x}\nRead-Range: 2-2\n2: world\n",
            Sha256::digest(b"hello\nworld\n")
        )
    );
    env.shutdown().await.unwrap();
    assert!(
        env.execute(
            Operation::Read {
                path: "hello".into(),
                offset: 1,
                limit: 1
            },
            CancellationToken::new()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn file_tools_reject_escape_and_readonly_mutation() {
    let root = tempfile::tempdir().unwrap();
    let refs = tempfile::tempdir().unwrap();
    std::fs::write(refs.path().join("reference"), "unchanged").unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            read_only_roots: vec![refs.path().into()],
            ..Default::default()
        })
        .await
        .unwrap();
    let outside = refs.path().join("reference").display().to_string();
    assert!(
        env.execute(
            Operation::Write {
                path: outside,
                content: "bad".into()
            },
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    assert!(
        env.execute(
            Operation::Read {
                path: "../escape".into(),
                offset: 1,
                limit: 1
            },
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(refs.path().join("reference")).unwrap(),
        "unchanged"
    );
}
