mod support;
use spore_documents::{Error, worker};
use tokio_util::sync::CancellationToken;

async fn read(
    bytes: Vec<u8>,
    path: &str,
    offset: usize,
    limit: usize,
) -> Result<worker::Output, Error> {
    worker::run(
        std::path::Path::new(env!("CARGO_BIN_EXE_spore-document-worker")),
        bytes,
        path,
        offset,
        limit,
        CancellationToken::new(),
    )
    .await
}
const SHEET: &str = "<worksheet xmlns='http://schemas.openxmlformats.org/spreadsheetml/2006/main'><sheetData><row r='1'><c r='A1'><v>42</v></c></row></sheetData></worksheet>";

#[tokio::test]
async fn every_calamine_extension_reads_its_container_without_external_tools() {
    for extension in ["xlsx", "xlsm", "xlam", "xls", "xla", "xlsb", "ods"] {
        let bytes = match extension {
            "xls" | "xla" => support::xls(false),
            "xlsb" => support::xlsb(),
            "ods" => support::ods(
                "<table:table table:name='Data'><table:table-row><table:table-cell office:value-type='float' office:value='42'/></table:table-row></table:table>",
            ),
            _ => support::xlsx(SHEET, &[("Data", "visible")], false),
        };
        let before = bytes.clone();
        let output = read(bytes.clone(), &format!("fixture.{extension}"), 1, 200)
            .await
            .unwrap_or_else(|e| panic!("{extension}: {e}"));
        assert!(
            output.stdout.contains("visibility: visible"),
            "{}",
            output.stdout
        );
        assert!(
            output.stdout.contains("| Row | A |")
                && output.stdout.contains("| --- | --- |\n| 1 | 42 |"),
            "{}",
            output.stdout
        );
        assert_eq!(bytes, before);
        assert_eq!(
            output.stdout,
            read(bytes, &format!("fixture.{extension}"), 1, 200)
                .await
                .unwrap()
                .stdout
        );
    }
}

#[tokio::test]
async fn all_visibility_states_sparse_coordinates_formulas_and_merges_are_preserved() {
    let sheet = "<worksheet xmlns='http://schemas.openxmlformats.org/spreadsheetml/2006/main'><dimension ref='A1:XFD1048576'/><sheetData><row r='1'><c r='A1' t='inlineStr'><is><t>é&#9;line&#10;|</t></is></c><c r='B1'><f>1+1</f><v>99</v></c><c r='C1'><f>2+2</f></c><c r='D1' t='b'><v>1</v></c><c r='E1' t='e'><v>#DIV/0!</v></c></row><row r='1048576'><c r='XFD1048576'><v>7</v></c></row></sheetData><mergeCells count='1'><mergeCell ref='A2:B2'/></mergeCells></worksheet>";
    let bytes = support::xlsx(
        sheet,
        &[
            ("Visible", "visible"),
            ("Hidden", "hidden"),
            ("Secret", "veryHidden"),
        ],
        false,
    );
    let output = read(bytes.clone(), "sheets.xlsx", 1, 2000).await.unwrap();
    for state in ["visible", "hidden", "veryHidden"] {
        assert!(output.stdout.contains(&format!("visibility: {state}")));
    }
    for text in [
        "Sheet: \"Visible\"",
        "Sheet: \"Hidden\"",
        "Sheet: \"Secret\"",
        "| 1048576 | 7 |",
        "Merged range: A2:B2",
        "formula: =1+1<br>cached value (not recalculated): 99",
        "formula: =2+2<br>cached value (not recalculated): unavailable",
        "| true |",
        "#DIV/0!",
        "é&#9;line<br>&#124;",
    ] {
        assert!(
            output.stdout.contains(text),
            "missing {text}: {}",
            output.stdout
        );
    }
    assert!(
        output.stdout.len() < 10000,
        "sparse coordinates must not expand the empty rectangle"
    );
    let window = read(bytes, "sheets.xlsx", 4, 2).await.unwrap();
    assert!(window.truncated);
    assert!(window.stdout.contains("Next-Offset: 6"));
}

#[tokio::test]
async fn empty_sheets_and_worksheet_free_addins_have_explicit_results() {
    let empty = support::xlsx(
        "<worksheet xmlns='http://schemas.openxmlformats.org/spreadsheetml/2006/main'><sheetData/></worksheet>",
        &[("Empty", "visible")],
        false,
    );
    assert!(
        read(empty, "empty.xlsx", 1, 200)
            .await
            .unwrap()
            .stdout
            .contains("Empty sheet")
    );
    for (extension, bytes) in [
        ("xlam", support::xlsx(SHEET, &[], false)),
        ("xla", support::xls(true)),
    ] {
        assert!(
            read(bytes, &format!("empty.{extension}"), 1, 200)
                .await
                .unwrap()
                .stdout
                .contains("No worksheets")
        );
    }
}

#[tokio::test]
async fn excel_epochs_and_ods_iso_dates_are_preserved() {
    let sheet = "<worksheet xmlns='http://schemas.openxmlformats.org/spreadsheetml/2006/main'><sheetData><row r='1'><c r='A1' s='1'><v>1</v></c></row></sheetData></worksheet>";
    for (epoch, expected) in [(false, "1900-01-01"), (true, "1904-01-02")] {
        assert!(
            read(
                support::xlsx(sheet, &[("Dates", "visible")], epoch),
                "dates.xlsx",
                1,
                200
            )
            .await
            .unwrap()
            .stdout
            .contains(expected)
        );
    }
    let bytes = support::ods(
        "<table:table table:name='Dates'><table:table-row><table:table-cell office:value-type='date' office:date-value='2026-01-02T03:04:05'/></table:table-row></table:table>",
    );
    assert!(
        read(bytes, "dates.ods", 1, 200)
            .await
            .unwrap()
            .stdout
            .contains("2026-01-02T03:04:05")
    );
}

#[tokio::test]
async fn corrupt_encrypted_and_eager_expansion_inputs_fail_in_the_worker() {
    for (path, bytes) in [
        (
            "bad.xls",
            vec![0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1],
        ),
        ("bad.ods", b"PK\x03\x04invalid".to_vec()),
        (
            "bad.xlsx",
            support::zip(&[
                ("EncryptionInfo", b"encrypted"),
                ("EncryptedPackage", b"secret"),
            ]),
        ),
    ] {
        assert!(read(bytes, path, 1, 200).await.is_err());
    }
    let bomb = support::ods(
        "<table:table table:name='Huge'><table:table-row table:number-rows-repeated='1048576'><table:table-cell table:number-columns-repeated='16384' office:value-type='float' office:value='1'/></table:table-row></table:table>",
    );
    let result = read(bomb, "huge.ods", 1, 200).await;
    assert!(
        matches!(result, Err(Error::WorkerFailed | Error::InvalidSpreadsheet)),
        "{result:?}"
    );
    let legacy = support::xls_with_distant_cell(false, Some((u16::MAX, u16::MAX)));
    let result = read(legacy, "huge.xls", 1, 200).await;
    assert!(
        matches!(result, Err(Error::WorkerFailed | Error::InvalidSpreadsheet)),
        "{result:?}"
    );
}

#[tokio::test]
async fn spreadsheet_pagination_crosses_sheets_and_cancellation_stops_the_worker() {
    let bytes = support::xlsx(SHEET, &[("First", "visible"), ("Second", "hidden")], false);
    let full = read(bytes.clone(), "two.xlsx", 1, 200).await.unwrap();
    let second: usize = full
        .stdout
        .lines()
        .skip_while(|line| !line.starts_with("Warning:"))
        .position(|line| line.contains("## Sheet: \"Second\""))
        .unwrap()
        + 1;
    let window = read(bytes.clone(), "two.xlsx", second - 1, 2)
        .await
        .unwrap();
    assert!(window.stdout.contains("| 1 | 42 |"));
    assert!(window.stdout.contains("## Sheet: \"Second\""));
    assert!(!window.stdout.contains("[sheet"));
    assert!(window.truncated);
    let cancel = CancellationToken::new();
    let work = worker::run(
        std::path::Path::new(env!("CARGO_BIN_EXE_spore-document-worker")),
        bytes,
        "two.xlsx",
        1,
        200,
        cancel.clone(),
    );
    let trigger = async {
        tokio::task::yield_now().await;
        cancel.cancel();
    };
    let (result, _) = tokio::join!(work, trigger);
    assert_eq!(result.unwrap_err(), Error::Cancelled);
    let ods = support::ods(
        "<table:table table:name='Data'><table:table-row><table:table-cell office:value-type='float' office:value='1'/></table:table-row></table:table>",
    );
    assert!(
        read(ods, "one.ods", 1, 200)
            .await
            .unwrap()
            .stdout
            .contains("merged-range metadata is unavailable")
    );
}

#[tokio::test]
async fn markdown_tables_keep_columns_rows_and_headers_in_continuations() {
    let sheet = "<worksheet xmlns='http://schemas.openxmlformats.org/spreadsheetml/2006/main'><sheetData><row r='1'><c r='A1' t='inlineStr'><is><t>Produto</t></is></c><c r='B1' t='inlineStr'><is><t>Preço</t></is></c><c r='J1'><v>9</v></c></row><row r='2'><c r='A2' t='inlineStr'><is><t>Café</t></is></c><c r='B2'><v>12.5</v></c></row><row r='5'><c r='B5' t='inlineStr'><is><t>&lt;b&gt;|&#10;tab&#9;end</t></is></c></row></sheetData></worksheet>";
    let bytes = support::xlsx(sheet, &[("Data", "visible")], false);
    let full = read(bytes.clone(), "table.xlsx", 1, 2000).await.unwrap();
    assert!(full.stdout.contains(
        "| Row | A | B |\n| --- | --- | --- |\n| 1 | Produto | Preço |\n| 2 | Café | 12.5 |"
    ));
    assert!(
        full.stdout
            .contains("| 5 |  | &lt;b&gt;&#124;<br>tab&#9;end |"),
        "{}",
        full.stdout
    );
    assert!(
        full.stdout
            .contains("| Row | J |\n| --- | --- |\n| 1 | 9 |")
    );
    assert!(!full.stdout.contains("| 3 |"));
    let offset = full
        .stdout
        .lines()
        .skip_while(|line| !line.starts_with("Warning:"))
        .position(|line| line.starts_with("| 2 | Café"))
        .unwrap()
        + 1;
    let window = read(bytes, "table.xlsx", offset, 1).await.unwrap();
    assert!(window.stdout.contains("## Sheet: \"Data\""));
    assert!(
        window
            .stdout
            .contains("| Row | A | B |\n| --- | --- | --- |\n| 2 | Café | 12.5 |")
    );
    assert!(
        window
            .stdout
            .contains(&format!("Next-Offset: {}", offset + 1))
    );
}

#[tokio::test]
async fn long_unicode_cells_remain_complete_atomic_markdown_rows() {
    let value = "éΩ".repeat(20000);
    let sheet = format!(
        "<worksheet xmlns='http://schemas.openxmlformats.org/spreadsheetml/2006/main'><sheetData><row r='1'><c r='A1' t='inlineStr'><is><t>{value}</t></is></c></row></sheetData></worksheet>"
    );
    let bytes = support::xlsx(&sheet, &[("Long", "visible")], false);
    let mut offset = 1;
    let mut rebuilt = String::new();
    let mut windows = 0;
    loop {
        let output = read(bytes.clone(), "long.xlsx", offset, 2000)
            .await
            .unwrap();
        windows += 1;
        assert!(output.stdout.len() <= 50 * 1024);
        assert!(output.stdout.contains("| Row | A |\n| --- | --- |"));
        for row in output.stdout.lines().filter(|row| row.starts_with("| 1")) {
            assert!(row.ends_with(" |"));
            let cells: Vec<_> = row.split('|').collect();
            assert_eq!(cells.len(), 4);
            rebuilt.push_str(cells[2].trim());
        }
        if !output.truncated {
            break;
        }
        let next: usize = output
            .stdout
            .lines()
            .find_map(|line| line.strip_prefix("Next-Offset: "))
            .unwrap()
            .parse()
            .unwrap();
        assert!(next > offset);
        offset = next;
    }
    assert!(windows > 1);
    assert_eq!(rebuilt, value);
}

#[tokio::test]
async fn macros_and_external_relationships_remain_inert() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let marker = scratch.path().join("executed");
    let base = support::xlsx(SHEET, &[("Data", "visible")], false);
    let mut package = spore_documents::Package::open(&base).unwrap();
    let rel = format!(
        "<Relationships><Relationship Target='http://{}/secret' TargetMode='External'/><Relationship Target='file:///private' TargetMode='External'/></Relationships>",
        listener.local_addr().unwrap()
    );
    package.members.insert(
        "xl/externalLinks/_rels/externalLink1.xml.rels".into(),
        rel.into_bytes(),
    );
    package.members.insert(
        "xl/vbaProject.bin".into(),
        format!("#!/bin/sh\ntouch '{}'", marker.display()).into_bytes(),
    );
    let parts: Vec<_> = package
        .members
        .iter()
        .map(|(name, data)| (name.as_str(), data.as_slice()))
        .collect();
    let output = read(support::zip(&parts), "macros.xlsm", 1, 200)
        .await
        .unwrap();
    assert!(output.stdout.contains("macros remain inactive"));
    assert!(!marker.exists());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn chart_sheets_are_reported_without_failing_the_workbook() {
    let base = support::xlsx(SHEET, &[("Data", "visible")], false);
    let mut package = spore_documents::Package::open(&base).unwrap();
    let workbook = String::from_utf8(package.members["xl/workbook.xml"].clone())
        .unwrap()
        .replace(
            "</sheets>",
            "<sheet name='Chart' sheetId='2' r:id='chart'/></sheets>",
        );
    let rels = String::from_utf8(package.members["xl/_rels/workbook.xml.rels"].clone())
        .unwrap()
        .replace(
            "</Relationships>",
            "<Relationship Id='chart' Type='http://schemas.openxmlformats.org/officeDocument/2006/relationships/chartsheet' Target='chartsheets/sheet1.xml'/></Relationships>",
        );
    package
        .members
        .insert("xl/workbook.xml".into(), workbook.into_bytes());
    package
        .members
        .insert("xl/_rels/workbook.xml.rels".into(), rels.into_bytes());
    package.members.insert(
        "xl/chartsheets/sheet1.xml".into(),
        b"<chartsheet xmlns='http://schemas.openxmlformats.org/spreadsheetml/2006/main'/>".to_vec(),
    );
    let parts: Vec<_> = package
        .members
        .iter()
        .map(|(name, data)| (name.as_str(), data.as_slice()))
        .collect();
    let output = read(support::zip(&parts), "charts.xlsx", 1, 200)
        .await
        .unwrap();
    assert!(output.stdout.contains("## Sheet: \"Data\""));
    assert!(output.stdout.contains("42"));
    assert!(
        output
            .stdout
            .contains("## Sheet: \"Chart\" | visibility: visible | type: ChartSheet")
    );
    assert!(
        output
            .stdout
            .contains("Not extracted: ChartSheet has no worksheet cells")
    );
}
