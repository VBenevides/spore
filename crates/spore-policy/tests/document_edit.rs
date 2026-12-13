use spore_policy::{ExecutionProfile, Operation, select_backend};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn document_signatures_and_extensions_never_receive_source_edit_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: dir.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    for (path, bytes) in [
        ("disguised.txt", b"%PDF-1.4\nplain ASCII PDF".as_slice()),
        ("plain.pdf", b"plain text".as_slice()),
        ("book.bin", b"PK\x03\x04payload".as_slice()),
    ] {
        std::fs::write(dir.path().join(path), bytes).unwrap();
        assert!(
            environment
                .execute(
                    Operation::Read {
                        path: path.into(),
                        offset: 1,
                        limit: 200
                    },
                    CancellationToken::new()
                )
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(dir.path().join(path)).unwrap(), bytes);
    }
    environment.shutdown().await.unwrap();
}

#[tokio::test]
async fn prior_text_receipt_cannot_edit_replacement_document_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.txt");
    std::fs::write(&path, "original").unwrap();
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: dir.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = environment
        .execute(
            Operation::Read {
                path: "file.txt".into(),
                offset: 1,
                limit: 200,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let hash = output
        .stdout
        .lines()
        .next()
        .unwrap()
        .strip_prefix("Version: ")
        .unwrap();
    let document = b"%PDF-1.4\noriginal";
    std::fs::write(&path, document).unwrap();
    let result = environment
        .execute(
            Operation::VerifiedEdit {
                path: "file.txt".into(),
                old_text: "original".into(),
                new_text: "changed".into(),
                expected_sha256: hash.into(),
                read_start: 1,
                read_end: 1,
                read_ranges: vec![],
            },
            CancellationToken::new(),
        )
        .await;
    assert!(result.is_err());
    assert_eq!(std::fs::read(path).unwrap(), document);
    environment.shutdown().await.unwrap();
}
