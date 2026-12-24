use crate::{Error, Lines};

pub(crate) fn extract(bytes: &[u8]) -> Result<Lines, Error> {
    let document = lopdf::Document::load_mem(bytes).map_err(|_| Error::InvalidPdf)?;
    if document.was_encrypted() || document.is_encrypted() {
        return Err(Error::InvalidPdf);
    }
    let pages = document.get_pages();
    if pages.is_empty() {
        return Err(Error::InvalidPdf);
    }
    let mut lines = Lines::default();
    lines.push(
        "",
        "Warning: PDF content order does not reproduce visual layout. OCR is disabled.",
    )?;
    for number in pages.keys() {
        let page = document
            .extract_text(&[*number])
            .map_err(|_| Error::InvalidPdf)?;
        lines.section(&format!("--- Page {number} ---"))?;
        lines.push("", "\n")?;
        if page.trim().is_empty() {
            lines.push("", "No extractable text. OCR is disabled.")?;
        } else {
            lines.push("", page.trim_matches(['\r', '\n']))?;
        }
        lines.push("", "\n")?;
    }
    Ok(lines)
}
