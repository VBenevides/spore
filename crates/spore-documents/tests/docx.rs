mod support;
use spore_documents::{Error, worker};
use tokio_util::sync::CancellationToken;

fn document(body: &str, extra: &[(&str, &[u8])]) -> Vec<u8> {
    let main = format!(
        "<w:document xmlns:w='http://schemas.openxmlformats.org/wordprocessingml/2006/main' xmlns:r='http://schemas.openxmlformats.org/officeDocument/2006/relationships'><w:body>{body}</w:body></w:document>"
    );
    let mut parts = vec![
        ("[Content_Types].xml", b"<Types/>".as_slice()),
        ("_rels/.rels", b"<Relationships/>".as_slice()),
        ("word/document.xml", main.as_bytes()),
    ];
    parts.extend_from_slice(extra);
    support::zip(&parts)
}
async fn read(bytes: Vec<u8>, offset: usize, limit: usize) -> Result<worker::Output, Error> {
    worker::run(
        std::path::Path::new(env!("CARGO_BIN_EXE_spore-document-worker")),
        bytes,
        "fixture.docx",
        offset,
        limit,
        CancellationToken::new(),
    )
    .await
}

#[tokio::test]
async fn runs_tables_text_boxes_and_unicode_keep_document_order() {
    let bytes = document(
        "<w:p><w:r><w:t xml:space='preserve'>Café </w:t></w:r><w:r><w:t>Ω</w:t><w:tab/><w:t>tab</w:t><w:br/><w:t>next</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:tcPr><w:gridSpan w:val='2'/><w:vMerge w:val='restart'/></w:tcPr><w:p><w:r><w:t>table text</w:t></w:r></w:p></w:tc><w:tc><w:p/></w:tc></w:tr></w:tbl><w:p><w:r><w:t>after table</w:t><w:drawing><w:txbxContent><w:p><w:r><w:t>box text</w:t></w:r></w:p></w:txbxContent></w:drawing></w:r></w:p>",
        &[],
    );
    let before = bytes.clone();
    let output = read(bytes.clone(), 1, 2000).await.unwrap();
    for text in [
        "Café Ω\ttab",
        "next",
        "gridSpan=2, verticalMerge=restart",
        "(empty paragraph)",
        "[text box]",
        "box text",
    ] {
        assert!(
            output.stdout.contains(text),
            "missing {text}: {}",
            output.stdout
        );
    }
    assert!(output.stdout.contains("--- Section 1 ---\n\n"));
    assert!(output.stdout.contains("Café Ω\ttab\nnext\n\nTable start"));
    assert!(!output.stdout.contains("[section "));
    assert!(!output.stdout.contains("paragraph 1]"));
    assert!(output.stdout.find("Café").unwrap() < output.stdout.find("table text").unwrap());
    assert!(output.stdout.find("table text").unwrap() < output.stdout.find("after table").unwrap());
    assert_eq!(bytes, before);
    assert_eq!(output.stdout, read(bytes, 1, 2000).await.unwrap().stdout);
}

#[tokio::test]
async fn notes_comments_duplicate_ids_and_revisions_have_end_sections_and_anchors() {
    let bytes = document("<w:p><w:r><w:t>body</w:t><w:footnoteReference w:id='1'/><w:endnoteReference w:id='2'/><w:commentReference w:id='3'/></w:r><w:ins w:id='4' w:author='Ann' w:date='2026-01-01'><w:r><w:t>inserted</w:t></w:r></w:ins><w:del w:id='4' w:author='Bob'><w:r><w:delText>deleted</w:delText></w:r></w:del></w:p>",&[
        ("word/footnotes.xml",b"<w:footnotes xmlns:w='w'><w:footnote w:id='1'><w:p><w:r><w:t>footnote</w:t></w:r></w:p></w:footnote></w:footnotes>"),
        ("word/endnotes.xml",b"<w:endnotes xmlns:w='w'><w:endnote w:id='2'><w:p><w:r><w:t>endnote</w:t></w:r></w:p></w:endnote></w:endnotes>"),
        ("word/comments.xml",b"<w:comments xmlns:w='w'><w:comment w:id='3' w:author='Ann'><w:p><w:r><w:t>comment one</w:t></w:r></w:p></w:comment><w:comment w:id='3' w:author='Bob'><w:p><w:r><w:t>comment two</w:t></w:r></w:p></w:comment></w:comments>")]);
    let output = read(bytes, 1, 2000).await.unwrap();
    let mut previous = 0;
    for heading in [
        "body",
        "## Footnotes",
        "## Endnotes",
        "## Comments",
        "## Revisions",
    ] {
        let at = output.stdout.find(heading).unwrap();
        assert!(at >= previous);
        previous = at;
    }
    for text in [
        "footnoteReference id=1",
        "endnoteReference id=2",
        "commentReference id=3",
        "entry 1 comment id=3",
        "entry 2 comment id=3",
        "comment one",
        "comment two",
        "type=ins",
        "type=del",
        "inserted",
        "deleted",
        "author=\"Ann\"",
        "author=\"Bob\"",
        "date=\"2026-01-01\"",
        "id=\"4\"",
        "footnote\n",
        "endnote\n",
        "anchor=",
    ] {
        assert!(
            output.stdout.contains(text),
            "missing {text}: {}",
            output.stdout
        );
    }
    assert!(!output.stdout.contains("[section "));
    assert!(!output.stdout.contains("[revision "));
    assert!(!output.stdout.contains("paragraph 1]"));
}

#[tokio::test]
async fn headers_follow_explicit_pages_first_even_and_inherited_sections() {
    let rels = b"<Relationships><Relationship Id='d' Target='header1.xml'/><Relationship Id='f' Target='header2.xml'/><Relationship Id='e' Target='header3.xml'/><Relationship Id='z' Target='footer1.xml'/></Relationships>";
    let body = "<w:p><w:pPr><w:sectPr><w:titlePg/><w:headerReference w:type='default' r:id='d'/><w:headerReference w:type='first' r:id='f'/><w:headerReference w:type='even' r:id='e'/><w:footerReference w:type='default' r:id='z'/></w:sectPr></w:pPr><w:r><w:t>one</w:t><w:br w:type='page'/><w:t>two</w:t><w:lastRenderedPageBreak/><w:t>three</w:t></w:r></w:p><w:p><w:r><w:t>inherited</w:t></w:r></w:p><w:sectPr/>";
    let bytes = document(
        body,
        &[
            ("word/_rels/document.xml.rels", rels),
            (
                "word/header1.xml",
                b"<w:hdr xmlns:w='w'><w:p><w:r><w:t>DEFAULT HEADER</w:t></w:r></w:p></w:hdr>",
            ),
            (
                "word/header2.xml",
                b"<w:hdr xmlns:w='w'><w:p><w:r><w:t>FIRST HEADER</w:t></w:r></w:p></w:hdr>",
            ),
            (
                "word/header3.xml",
                b"<w:hdr xmlns:w='w'><w:p><w:r><w:t>EVEN HEADER</w:t></w:r></w:p></w:hdr>",
            ),
            (
                "word/footer1.xml",
                b"<w:ftr xmlns:w='w'><w:p><w:r><w:t>FOOTER</w:t></w:r></w:p></w:ftr>",
            ),
            (
                "word/settings.xml",
                b"<w:settings xmlns:w='w'><w:evenAndOddHeaders/></w:settings>",
            ),
        ],
    );
    let output = read(bytes, 1, 2000).await.unwrap();
    for text in [
        "reported-page 1 header first",
        "reported-page 2 header even",
        "reported-page 3 header default",
        "section 2 Header default",
        "Pagination unavailable or unreliable",
        "FOOTER",
        "not verified Word pagination",
    ] {
        assert!(
            output.stdout.contains(text),
            "missing {text}: {}",
            output.stdout
        );
    }
    for page in 1..=3 {
        let heading = format!("--- Page {page} ---\n\n");
        assert_eq!(output.stdout.matches(&heading).count(), 1);
    }
    assert!(output.stdout.contains("--- Section 2 ---\n\n"));
    assert!(!output.stdout.contains("[reported-page "));
    assert!(!output.stdout.contains("[section "));
    assert!(output.stdout.find("FIRST HEADER").unwrap() < output.stdout.find("\none\n").unwrap());
    assert!(output.stdout.find("EVEN HEADER").unwrap() < output.stdout.find("\ntwo\n").unwrap());
}

#[tokio::test]
async fn empty_image_only_and_missing_boundaries_report_honest_results() {
    for body in ["", "<w:p><w:r><w:drawing/></w:r></w:p>"] {
        let output = read(document(body, &[]), 1, 200).await.unwrap();
        assert!(output.stdout.contains("no extractable text"));
        assert!(output.stdout.contains("Pagination unavailable"));
        assert!(output.stdout.contains("--- Section 1 ---\n\n"));
        assert!(!output.stdout.contains("--- Page "));
    }
}

#[tokio::test]
async fn external_relationships_are_inert_and_missing_parts_are_errors() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let rels = format!(
        "<Relationships><Relationship Id='link' Target='http://{}/secret' TargetMode='External'/></Relationships>",
        listener.local_addr().unwrap()
    );
    let output = read(
        document(
            "<w:p><w:hyperlink r:id='link'><w:r><w:t>link text</w:t></w:r></w:hyperlink></w:p>",
            &[("word/_rels/document.xml.rels", rels.as_bytes())],
        ),
        1,
        200,
    )
    .await
    .unwrap();
    assert!(output.stdout.contains("link text"));
    assert!(output.stdout.contains("was not fetched"));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    for bytes in [
        document("<w:p>", &[]),
        document(
            "<w:sectPr><w:headerReference r:id='missing'/></w:sectPr>",
            &[],
        ),
        support::zip(&[("word/document.xml", b"<document/>")]),
    ] {
        assert!(read(bytes, 1, 200).await.is_err());
    }
}

#[tokio::test]
async fn docx_pagination_and_cancellation_remain_bounded() {
    let body = format!("<w:p><w:r><w:t>{}</w:t></w:r></w:p>", "é🙂".repeat(30000));
    let bytes = document(&body, &[]);
    let output = read(bytes.clone(), 1, 2000).await.unwrap();
    assert!(output.truncated);
    assert!(output.stdout.len() <= 50 * 1024);
    assert!(output.stdout.contains("Next-Offset:"));
    let token = CancellationToken::new();
    token.cancel();
    assert_eq!(
        worker::run(
            std::path::Path::new(env!("CARGO_BIN_EXE_spore-document-worker")),
            bytes,
            "x.docx",
            1,
            200,
            token
        )
        .await
        .unwrap_err(),
        Error::Cancelled
    );
}
