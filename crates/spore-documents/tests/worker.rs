use spore_documents::{Error, worker};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn real_worker_contains_malformed_pdf_zip_and_legacy_inputs() {
    let executable = std::path::Path::new(env!("CARGO_BIN_EXE_spore-document-worker"));
    for bytes in [
        b"PK\x03\x04private secret".to_vec(),
        b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1password".to_vec(),
        b"not a document".to_vec(),
    ] {
        let error = worker::run(
            executable,
            bytes,
            "private.docx",
            1,
            200,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(error, Error::InvalidPackage);
        let text = error.to_string();
        for secret in ["secret", "password", "private.docx"] {
            assert!(!text.contains(secret));
        }
    }
    assert_eq!(worker::MEMORY_BYTES, 1024 * 1024 * 1024);
    assert_eq!(spore_documents::WORKER_SECONDS, 30);
}
