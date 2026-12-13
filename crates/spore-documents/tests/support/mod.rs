#![allow(dead_code)]
use std::io::{Cursor, Write};

pub fn zip(parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in parts {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

pub fn xlsx(sheet: &str, names: &[(&str, &str)], epoch: bool) -> Vec<u8> {
    let mut sheets = String::new();
    let mut rels = String::new();
    for (i, (name, state)) in names.iter().enumerate() {
        sheets.push_str(&format!(
            "<sheet name='{name}' sheetId='{}' state='{state}' r:id='r{}'/>",
            i + 1,
            i + 1
        ));
        rels.push_str(&format!("<Relationship Id='r{}' Type='http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet' Target='worksheets/sheet1.xml'/>",i+1));
    }
    let workbook = format!(
        "<workbook xmlns='http://schemas.openxmlformats.org/spreadsheetml/2006/main' xmlns:r='http://schemas.openxmlformats.org/officeDocument/2006/relationships'><workbookPr date1904='{}'/><sheets>{sheets}</sheets></workbook>",
        u8::from(epoch)
    );
    let relationships = format!(
        "<Relationships xmlns='http://schemas.openxmlformats.org/package/2006/relationships'>{rels}</Relationships>"
    );
    let types = b"<Types xmlns='http://schemas.openxmlformats.org/package/2006/content-types'><Override PartName='/xl/workbook.xml' ContentType='application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml'/></Types>";
    zip(&[("[Content_Types].xml",types), ("_rels/.rels",b"<Relationships xmlns='http://schemas.openxmlformats.org/package/2006/relationships'><Relationship Id='root' Type='http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument' Target='xl/workbook.xml'/></Relationships>"), ("xl/workbook.xml",workbook.as_bytes()), ("xl/_rels/workbook.xml.rels",relationships.as_bytes()), ("xl/worksheets/sheet1.xml",sheet.as_bytes()), ("xl/styles.xml",b"<styleSheet xmlns='http://schemas.openxmlformats.org/spreadsheetml/2006/main'><cellXfs count='2'><xf numFmtId='0'/><xf numFmtId='14'/></cellXfs></styleSheet>")])
}

pub fn ods(body: &str) -> Vec<u8> {
    let content = format!(
        "<?xml version='1.0'?><office:document-content xmlns:office='urn:oasis:names:tc:opendocument:xmlns:office:1.0' xmlns:table='urn:oasis:names:tc:opendocument:xmlns:table:1.0' xmlns:text='urn:oasis:names:tc:opendocument:xmlns:text:1.0'><office:body><office:spreadsheet>{body}</office:spreadsheet></office:body></office:document-content>"
    );
    zip(&[("mimetype",b"application/vnd.oasis.opendocument.spreadsheet"), ("META-INF/manifest.xml",b"<manifest:manifest xmlns:manifest='urn:oasis:names:tc:opendocument:xmlns:manifest:1.0'/>"), ("content.xml",content.as_bytes())])
}

fn biff(kind: u16, data: &[u8], output: &mut Vec<u8>) {
    output.extend(kind.to_le_bytes());
    output.extend((data.len() as u16).to_le_bytes());
    output.extend(data);
}

pub fn xls(empty: bool) -> Vec<u8> {
    xls_with_distant_cell(empty, None)
}

pub fn xls_with_distant_cell(empty: bool, distant: Option<(u16, u16)>) -> Vec<u8> {
    let mut globals = Vec::new();
    biff(
        0x0809,
        &[0, 6, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        &mut globals,
    );
    biff(0x0042, &1200u16.to_le_bytes(), &mut globals);
    if !empty {
        let offset = globals.len() + 4 + 12 + 4;
        let mut bound = (offset as u32).to_le_bytes().to_vec();
        bound.extend([0, 0, 4, 0]);
        bound.extend(b"Data");
        biff(0x0085, &bound, &mut globals);
    }
    biff(0x000A, &[], &mut globals);
    if !empty {
        biff(
            0x0809,
            &[0, 6, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            &mut globals,
        );
        let mut value = vec![0, 0, 0, 0, 0, 0];
        value.extend(42f64.to_le_bytes());
        biff(0x0203, &value, &mut globals);
        if let Some((row, col)) = distant {
            value[..2].copy_from_slice(&row.to_le_bytes());
            value[2..4].copy_from_slice(&col.to_le_bytes());
            biff(0x0203, &value, &mut globals);
        }
        biff(0x000A, &[], &mut globals);
    }
    let mut compound = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    {
        let mut stream = compound.create_stream("/Workbook").unwrap();
        stream.write_all(&globals).unwrap();
    }
    compound.into_inner().into_inner()
}

fn record(kind: u16, data: &[u8], output: &mut Vec<u8>) {
    if kind < 128 {
        output.push(kind as u8);
    } else {
        output.extend([(kind as u8 & 0x7f) | 0x80, (kind >> 7) as u8]);
    }
    let mut length = data.len();
    loop {
        let mut byte = (length & 0x7f) as u8;
        length >>= 7;
        if length != 0 {
            byte |= 0x80;
        }
        output.push(byte);
        if length == 0 {
            break;
        }
    }
    output.extend(data);
}
fn wide(text: &str) -> Vec<u8> {
    let mut bytes = (text.encode_utf16().count() as u32).to_le_bytes().to_vec();
    for c in text.encode_utf16() {
        bytes.extend(c.to_le_bytes());
    }
    bytes
}

pub fn xlsb() -> Vec<u8> {
    let mut workbook = Vec::new();
    record(0x0083, &[], &mut workbook); // BeginBook is ignored by Calamine.
    let mut bundle = vec![0; 8];
    bundle.extend(wide("r1"));
    bundle.extend(wide("Binary"));
    record(0x009C, &bundle, &mut workbook);
    record(0x0090, &[], &mut workbook);
    record(0x0084, &[], &mut workbook);
    let mut sheet = Vec::new();
    record(0x0081, &[], &mut sheet);
    record(0x0094, &[0; 16], &mut sheet);
    record(0x0091, &[], &mut sheet);
    record(0x0000, &[0; 4], &mut sheet);
    let mut number = vec![0; 8];
    number.extend(42f64.to_le_bytes());
    record(0x0005, &number, &mut sheet);
    record(0x0092, &[], &mut sheet);
    record(0x0082, &[], &mut sheet);
    zip(&[("[Content_Types].xml", b"<Types/>"), ("_rels/.rels", b"<Relationships/>"), ("xl/_rels/workbook.bin.rels", b"<Relationships xmlns='http://schemas.openxmlformats.org/package/2006/relationships'><Relationship Id='r1' Type='http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet' Target='worksheets/sheet1.bin'/></Relationships>"), ("xl/workbook.bin",&workbook), ("xl/worksheets/sheet1.bin",&sheet)])
}
