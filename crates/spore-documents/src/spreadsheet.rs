use crate::{Error, Format, Lines};
use calamine::{Data, Reader, SheetType, SheetVisible, Sheets};
use std::{collections::BTreeMap, io::Cursor};

type Cells = BTreeMap<(u32, u32), (Data, Option<String>)>;

pub(crate) fn extract(bytes: &[u8], format: Format) -> Result<Lines, Error> {
    let input = Cursor::new(bytes);
    // Choose the validated format directly. Do not retry other parsers on failure.
    let mut workbook = match format {
        Format::Xlsx => {
            Sheets::Xlsx(calamine::Xlsx::new(input).map_err(|_| Error::InvalidSpreadsheet)?)
        }
        Format::Xlsb => {
            Sheets::Xlsb(calamine::Xlsb::new(input).map_err(|_| Error::InvalidSpreadsheet)?)
        }
        Format::Xls => {
            Sheets::Xls(calamine::Xls::new(input).map_err(|_| Error::InvalidSpreadsheet)?)
        }
        Format::Ods => {
            Sheets::Ods(calamine::Ods::new(input).map_err(|_| Error::InvalidSpreadsheet)?)
        }
        _ => return Err(Error::InvalidSpreadsheet),
    };
    let metadata = workbook.sheets_metadata().to_vec();
    let mut lines = Lines::default();
    lines.push("", "Warning: formulas and cached values are not recalculated. External links and macros remain inactive.")?;
    if metadata.is_empty() {
        lines.push("", "No worksheets.")?;
    }
    for sheet in &metadata {
        let reference = "";
        let visibility = match sheet.visible {
            SheetVisible::Visible => "visible",
            SheetVisible::Hidden => "hidden",
            SheetVisible::VeryHidden => "veryHidden",
        };
        lines.section(&format!(
            "## Sheet: {} | visibility: {visibility} | type: {:?}",
            escape(&sheet.name),
            sheet.typ
        ))?;
        if sheet.typ != SheetType::WorkSheet {
            // Chart, dialog, macro, and VBA sheets have no safe worksheet cell stream.
            // Report them instead of failing the whole workbook or reading macro content.
            lines.push(
                reference,
                &format!(
                    "Not extracted: {:?} has no worksheet cells. Macros and VBA code are not read.",
                    sheet.typ
                ),
            )?;
            continue;
        }
        let mut cells = Cells::new();
        let merges = match &mut workbook {
            Sheets::Xlsx(w) => {
                let mut stream = w
                    .worksheet_cells_reader(&sheet.name)
                    .map_err(|_| Error::InvalidSpreadsheet)?;
                while let Some(cell) = stream
                    .next_cell_with_formula()
                    .map_err(|_| Error::InvalidSpreadsheet)?
                {
                    cells.insert(cell.pos, (Data::from(cell.value), cell.formula));
                }
                drop(stream);
                w.merge_cells_by_sheet_name(&sheet.name)
                    .map_err(|_| Error::InvalidSpreadsheet)?
            }
            Sheets::Xlsb(w) => {
                let mut stream = w
                    .worksheet_cells_reader(&sheet.name)
                    .map_err(|_| Error::InvalidSpreadsheet)?;
                while let Some(cell) = stream.next_cell().map_err(|_| Error::InvalidSpreadsheet)? {
                    cells.entry(cell.get_position()).or_default().0 =
                        Data::from(cell.get_value().clone());
                }
                drop(stream);
                let mut formulas = w
                    .worksheet_cells_reader(&sheet.name)
                    .map_err(|_| Error::InvalidSpreadsheet)?;
                while let Some(cell) = formulas
                    .next_formula()
                    .map_err(|_| Error::InvalidSpreadsheet)?
                {
                    cells.entry(cell.get_position()).or_default().1 =
                        Some(cell.get_value().clone());
                }
                drop(formulas);
                w.merge_cells_by_sheet_name(&sheet.name)
                    .map_err(|_| Error::InvalidSpreadsheet)?
            }
            _ => {
                let range = workbook
                    .worksheet_range(&sheet.name)
                    .map_err(|_| Error::InvalidSpreadsheet)?;
                let start = range.start().unwrap_or((0, 0));
                for (row, col, value) in range.used_cells() {
                    cells
                        .entry((start.0 + row as u32, start.1 + col as u32))
                        .or_default()
                        .0 = value.clone();
                }
                match workbook.worksheet_formula(&sheet.name) {
                    Ok(formulas) => {
                        let start = formulas.start().unwrap_or((0, 0));
                        for (row, col, formula) in formulas.used_cells() {
                            cells
                                .entry((start.0 + row as u32, start.1 + col as u32))
                                .or_default()
                                .1 = Some(formula.clone());
                        }
                    }
                    Err(_) => return Err(Error::InvalidSpreadsheet),
                }
                match &workbook {
                    Sheets::Xls(w) => w
                        .merge_cells_by_sheet_name(&sheet.name)
                        .map_err(|_| Error::InvalidSpreadsheet)?,
                    _ => {
                        lines.push(reference, "Warning: merged-range metadata is unavailable through the ODS reader. Cell coordinates remain explicit.")?;
                        Vec::new()
                    }
                }
            }
        };
        for merged in merges {
            lines.push(
                reference,
                &format!(
                    "Merged range: {}:{}",
                    coordinate(merged.start),
                    coordinate(merged.end)
                ),
            )?;
        }
        render_cells(cells, &mut lines)?;
    }
    Ok(lines)
}

/// Render only occupied rows in eight-column bands. Sparse cells never create
/// a dense rectangle, and long values continue in rows with the same source row.
fn render_cells(cells: Cells, lines: &mut Lines) -> Result<(), Error> {
    let mut bands = BTreeMap::<u32, BTreeMap<u32, BTreeMap<u32, Vec<String>>>>::new();
    for ((row, col), (value, formula)) in cells {
        if value == Data::Empty && formula.is_none() {
            continue;
        }
        let text = if let Some(formula) = formula {
            let cache = if value == Data::Empty {
                "unavailable".into()
            } else {
                display_value(&value)
            };
            format!("formula: ={formula}\ncached value (not recalculated): {cache}")
        } else {
            display_value(&value)
        };
        let mut chunks = Vec::new();
        let mut rest = text.as_str();
        loop {
            let mut end = rest.len().min(256);
            while !rest.is_char_boundary(end) {
                end -= 1;
            }
            chunks.push(table_escape(&rest[..end]));
            rest = &rest[end..];
            if rest.is_empty() {
                break;
            }
        }
        bands
            .entry(col / 8)
            .or_default()
            .entry(row)
            .or_default()
            .insert(col, chunks);
    }
    if bands.is_empty() {
        return lines.push("", "Empty sheet: no populated cells.");
    }
    for rows in bands.values() {
        let first = rows
            .values()
            .flat_map(|cols| cols.keys())
            .copied()
            .min()
            .unwrap();
        let last = rows
            .values()
            .flat_map(|cols| cols.keys())
            .copied()
            .max()
            .unwrap();
        let mut header = "| Row |".to_owned();
        let mut separator = "| --- |".to_owned();
        for col in first..=last {
            let cell = coordinate((0, col));
            header.push_str(&format!(" {} |", cell.trim_end_matches('1')));
            separator.push_str(" --- |");
        }
        lines.push("", " ")?;
        lines.table_header(&header, &separator)?;
        for (row, columns) in rows {
            let height = columns.values().map(Vec::len).max().unwrap();
            for part in 0..height {
                let label = if part == 0 {
                    (u64::from(*row) + 1).to_string()
                } else {
                    format!("{} (cont. {})", u64::from(*row) + 1, part + 1)
                };
                let mut rendered = format!("| {label} |");
                for col in first..=last {
                    let cell = columns
                        .get(&col)
                        .and_then(|chunks| chunks.get(part))
                        .map(String::as_str)
                        .unwrap_or("");
                    rendered.push_str(&format!(" {cell} |"));
                }
                lines.row(rendered)?;
            }
        }
    }
    Ok(())
}

fn display_value(value: &Data) -> String {
    match value {
        Data::String(text) => text.clone(),
        Data::Int(n) => n.to_string(),
        Data::Float(n) => n.to_string(),
        Data::Bool(value) => value.to_string(),
        Data::Error(error) => error.to_string(),
        other => typed(other),
    }
}

fn table_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\\', "&#92;")
        .replace('|', "&#124;")
        .replace('`', "&#96;")
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "<br>")
        .replace('\t', "&#9;")
}

fn escape(text: &str) -> String {
    serde_json::to_string(text)
        .unwrap_or_default()
        .replace('|', "\\|")
        .replace('`', "\\`")
}

fn coordinate((row, col): (u32, u32)) -> String {
    let mut col = col as u64 + 1;
    let mut letters = Vec::new();
    while col > 0 {
        col -= 1;
        letters.push((b'A' + (col % 26) as u8) as char);
        col /= 26;
    }
    format!(
        "{}{}",
        letters.into_iter().rev().collect::<String>(),
        row as u64 + 1
    )
}

fn typed(value: &Data) -> String {
    match value {
        Data::Int(v) => format!("integer: {v}"),
        Data::Float(v) => format!("number: {v}"),
        Data::String(v) => format!("string: {}", escape(v)),
        Data::Bool(v) => format!("boolean: {v}"),
        Data::DateTime(v) if v.is_duration() => format!("duration (days): {}", v.as_f64()),
        Data::DateTime(v) => {
            let (y, m, d, h, min, s, ms) = v.to_ymd_hms_milli();
            format!(
                "datetime: {y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}.{ms:03} | Excel serial: {}",
                v.as_f64()
            )
        }
        Data::DateTimeIso(v) => format!("datetime: {}", escape(v)),
        Data::DurationIso(v) => format!("duration: {}", escape(v)),
        Data::Error(v) => format!("error: {v}"),
        Data::Empty => "empty".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coordinates_and_typed_values_are_unambiguous() {
        for (position, expected) in [
            ((0, 0), "A1"),
            ((1, 26), "AA2"),
            ((1048575, 16383), "XFD1048576"),
        ] {
            assert_eq!(coordinate(position), expected);
        }
        for (value, expected) in [
            (Data::Int(-2), "integer: -2"),
            (Data::Float(1.25), "number: 1.25"),
            (Data::Bool(true), "boolean: true"),
            (Data::Error(calamine::CellErrorType::Div0), "error: #DIV/0!"),
        ] {
            assert_eq!(typed(&value), expected);
        }
        assert_eq!(
            typed(&Data::String("é\t\n|`".into())),
            "string: \"é\\t\\n\\|\\`\""
        );
        let date = |epoch| {
            Data::DateTime(calamine::ExcelDateTime::new(
                1.0,
                calamine::ExcelDateTimeType::DateTime,
                epoch,
            ))
        };
        assert!(typed(&date(false)).contains("1900-01-01"));
        assert!(typed(&date(true)).contains("1904-01-02"));
        assert!(typed(&Data::DateTimeIso("2026-01-02".into())).contains("2026-01-02"));
    }
}
