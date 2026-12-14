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
    for (index, sheet) in metadata.iter().enumerate() {
        let reference = format!("[sheet {}] ", index + 1);
        let visibility = match sheet.visible {
            SheetVisible::Visible => "visible",
            SheetVisible::Hidden => "hidden",
            SheetVisible::VeryHidden => "veryHidden",
        };
        lines.push(
            &reference,
            &format!(
                "## Sheet: {} | visibility: {visibility} | type: {:?}",
                escape(&sheet.name),
                sheet.typ
            ),
        )?;
        if sheet.typ != SheetType::WorkSheet {
            // Chart, dialog, macro, and VBA sheets have no safe worksheet cell stream.
            // Report them instead of failing the whole workbook or reading macro content.
            lines.push(
                &reference,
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
                        lines.push(&reference, "Warning: merged-range metadata is unavailable through the ODS reader. Cell coordinates remain explicit.")?;
                        Vec::new()
                    }
                }
            }
        };
        for merged in merges {
            lines.push(
                &reference,
                &format!(
                    "Merged range: {}:{}",
                    coordinate(merged.start),
                    coordinate(merged.end)
                ),
            )?;
        }
        let mut count = 0;
        for (position, (value, formula)) in cells {
            if value == Data::Empty && formula.is_none() {
                continue;
            }
            let text = if let Some(formula) = formula {
                let cached = if value == Data::Empty {
                    "unavailable".into()
                } else {
                    typed(&value)
                };
                format!(
                    "formula: {} | cached value (not recalculated): {cached}",
                    escape(&formula)
                )
            } else {
                typed(&value)
            };
            lines.push(
                &format!("[sheet {} {}] ", index + 1, coordinate(position)),
                &text,
            )?;
            count += 1;
        }
        if count == 0 {
            lines.push(&reference, "Empty sheet: no populated cells.")?;
        }
    }
    Ok(lines)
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
