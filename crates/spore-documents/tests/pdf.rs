use sha2::{Digest, Sha256};
use spore_documents::{Error, worker};
use tokio_util::sync::CancellationToken;

fn stream(data: &[u8]) -> Vec<u8> {
    let mut object = format!("<< /Length {} >>\nstream\n", data.len()).into_bytes();
    object.extend(data);
    object.extend(b"\nendstream");
    object
}

fn pdf(contents: &[&[u8]], encrypted: bool) -> Vec<u8> {
    let mut objects = vec![b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(), Vec::new(), b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /ToUnicode 4 0 R >>".to_vec(), stream(b"/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Test def\n/CMapType 2 def\n1 begincodespacerange\n<00> <FF>\nendcodespacerange\n2 beginbfchar\n<E9> <00E9>\n<80> <03A9>\nendbfchar\nendcmap\nCMapName currentdict /CMap defineresource pop\nend end")];
    let mut kids = String::new();
    for content in contents {
        let page = objects.len() + 1;
        kids.push_str(&format!("{page} 0 R "));
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>", page + 1).into_bytes());
        objects.push(stream(content));
    }
    objects[1] = format!(
        "<< /Type /Pages /Kids [{kids}] /Count {} >>",
        contents.len()
    )
    .into_bytes();
    let mut bytes = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend(format!("{} 0 obj\n", i + 1).bytes());
        bytes.extend(object);
        bytes.extend(b"\nendobj\n");
    }
    let xref = bytes.len();
    bytes.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for offset in offsets {
        bytes.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    let encrypt = if encrypted {
        " /Encrypt << /Filter /Standard /V 99 /R 99 >>"
    } else {
        ""
    };
    bytes.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R{encrypt} >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .bytes(),
    );
    bytes
}

async fn read(bytes: Vec<u8>, offset: usize, limit: usize) -> Result<worker::Output, Error> {
    worker::run(
        std::path::Path::new(env!("CARGO_BIN_EXE_spore-document-worker")),
        bytes,
        "fixture.pdf",
        offset,
        limit,
        CancellationToken::new(),
    )
    .await
}

#[tokio::test]
async fn pdf_unicode_pages_layout_warning_and_source_identity() {
    let bytes = pdf(
        &[
            b"BT /F1 12 Tf 20 700 Td (Caf\xE9 \x80) Tj ET",
            b"BT /F1 12 Tf 20 700 Td (Column A) Tj 200 0 Td (Column B) Tj ET",
        ],
        false,
    );
    let before = Sha256::digest(&bytes);
    let result = read(bytes.clone(), 1, 2000).await.unwrap();
    assert!(result.stdout.contains("Café Ω"), "{}", result.stdout);
    assert!(result.stdout.contains("--- Page 1 ---\n\nCafé Ω"));
    assert!(result.stdout.contains("--- Page 2 ---\n\n"));
    assert!(!result.stdout.contains("[page "));
    assert_eq!(result.stdout.matches("--- Page 1 ---").count(), 1);
    assert_eq!(result.stdout.matches("--- Page 2 ---").count(), 1);
    assert!(result.stdout.contains("Column A"));
    assert!(result.stdout.contains("Column B"));
    assert!(result.stdout.contains("does not reproduce visual layout"));
    assert!(
        result
            .stdout
            .contains(&format!("Source-SHA256: {before:x}"))
    );
    assert_eq!(before, Sha256::digest(&bytes));
    assert_eq!(
        result.stdout,
        read(bytes.clone(), 1, 2000).await.unwrap().stdout
    );
    assert!(!result.stdout.starts_with("Version:"));
    let window = read(bytes, 2, 1).await.unwrap();
    assert!(window.truncated);
    assert!(window.stdout.contains("Next-Offset: 3"));
}

#[tokio::test]
async fn blank_and_image_only_pages_report_no_ocr() {
    let bytes = pdf(
        &[
            b"",
            b"q BI /W 1 /H 1 /BPC 8 /CS /DeviceRGB ID \x01\x02\x03 EI Q",
        ],
        false,
    );
    let output = read(bytes, 1, 200).await.unwrap();
    assert!(
        output
            .stdout
            .contains("--- Page 1 ---\n\nNo extractable text. OCR is disabled.")
    );
    assert!(
        output
            .stdout
            .contains("--- Page 2 ---\n\nNo extractable text. OCR is disabled.")
    );
}

#[tokio::test]
async fn one_page_unicode_keeps_its_original_page_reference() {
    let bytes = pdf(&[b"BT /F1 12 Tf (Caf\xE9 \x80) Tj ET"], false);
    let output = read(bytes, 1, 200).await.unwrap();
    assert!(output.stdout.contains("--- Page 1 ---\n\nCafé Ω"));
    assert!(!output.stdout.contains("--- Page 2 ---"));
    assert!(!output.stdout.contains("[page "));
}

#[tokio::test]
async fn encrypted_malformed_and_truncated_pdfs_have_bounded_errors() {
    let good = pdf(&[b"BT /F1 12 Tf (hello) Tj ET"], false);
    for bytes in [
        b"%PDF-private password".to_vec(),
        good[..40].to_vec(),
        pdf(&[b""], true),
    ] {
        let error = read(bytes, 1, 200).await.unwrap_err();
        assert!(matches!(error, Error::InvalidPdf | Error::WorkerFailed));
        assert!(!error.to_string().contains("password"));
    }
}

#[tokio::test]
async fn later_page_errors_cannot_return_partial_success() {
    let bytes = pdf(
        &[
            b"BT /F1 12 Tf (first page) Tj ET",
            b"BT /F1 (invalid-font-size) Tf (second page) Tj ET",
        ],
        false,
    );
    assert!(matches!(
        read(bytes, 1, 200).await.unwrap_err(),
        Error::InvalidPdf | Error::WorkerFailed
    ));
}

#[tokio::test]
async fn pdf_read_cancellation_and_input_budget_are_enforced() {
    let token = CancellationToken::new();
    token.cancel();
    let result = worker::run(
        std::path::Path::new(env!("CARGO_BIN_EXE_spore-document-worker")),
        pdf(&[b""], false),
        "fixture.pdf",
        1,
        200,
        token,
    )
    .await;
    assert_eq!(result.unwrap_err(), Error::Cancelled);
    let oversized = vec![0; spore_documents::MAX_INPUT_BYTES as usize + 1];
    assert_eq!(
        read(oversized, 1, 200).await.unwrap_err(),
        Error::InputBudget
    );
}
