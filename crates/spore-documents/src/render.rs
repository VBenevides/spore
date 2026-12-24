use crate::{Error, Format, worker::Output};
use sha2::{Digest, Sha256};

/// Deterministic extracted lines with bounded line widths and preserved references.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Lines(
    pub(crate) Vec<String>,
    usize,
    std::collections::BTreeMap<usize, Vec<String>>,
    Vec<String>,
);

impl Lines {
    /// Start a source section and repeat its heading in paginated windows.
    pub fn section(&mut self, heading: &str) -> Result<(), Error> {
        if heading.len() > 4096 {
            return Err(Error::OutputBudget);
        }
        self.2.insert(self.0.len(), Vec::new());
        self.push("", heading)?;
        self.3 = vec![heading.to_owned()];
        self.2.insert(self.0.len(), self.3.clone());
        Ok(())
    }

    pub(crate) fn table_header(&mut self, header: &str, separator: &str) -> Result<(), Error> {
        self.2.insert(self.0.len(), self.3.clone());
        self.row(header.to_owned())?;
        let mut context = self.3.clone();
        context.push(header.to_owned());
        self.2.insert(self.0.len(), context.clone());
        self.row(separator.to_owned())?;
        context.push(separator.to_owned());
        self.2.insert(self.0.len(), context);
        Ok(())
    }

    /// Preserve Markdown rows atomically instead of splitting their columns.
    pub(crate) fn row(&mut self, row: String) -> Result<(), Error> {
        if row.len() > 24 * 1024 || row.contains(['\n', '\r']) {
            return Err(Error::OutputBudget);
        }
        self.1 = self
            .1
            .checked_add(row.len() + 1)
            .ok_or(Error::OutputBudget)?;
        if self.1 > crate::MAX_EXPANDED_BYTES as usize {
            return Err(Error::OutputBudget);
        }
        self.0.push(row);
        Ok(())
    }

    pub fn push(&mut self, reference: &str, text: &str) -> Result<(), Error> {
        if reference.len() > 1024 {
            return Err(Error::OutputBudget);
        }
        for line in text.lines() {
            let mut rest = line;
            loop {
                // Count the reference in the row width. A later composition
                // pass must not split this row from its source reference.
                let mut end = rest.len().min(4096 - reference.len());
                while !rest.is_char_boundary(end) {
                    end -= 1;
                }
                let row = format!("{reference}{}", &rest[..end]);
                self.row(row)?;
                rest = &rest[end..];
                if rest.is_empty() {
                    break;
                }
            }
        }
        Ok(())
    }
}

pub fn render(
    format: Format,
    bytes: &[u8],
    lines: &Lines,
    offset: usize,
    limit: usize,
) -> Result<Output, Error> {
    if offset == 0 || limit == 0 || limit > 2000 {
        return Err(Error::InvalidRange);
    }
    let digest = format!("{:x}", Sha256::digest(bytes));
    let start = offset - 1;
    let mut body = String::new();
    if start < lines.0.len()
        && let Some((_, context)) = lines.2.range(..=start).next_back()
    {
        for row in context {
            body.push_str(row);
            body.push('\n');
        }
    }
    let mut end = start;
    // Reserve room for fixed metadata and continuation fields within 50 KiB.
    const BODY_BUDGET: usize = 50 * 1024 - 1024;
    for (i, line) in lines.0.iter().enumerate().skip(offset - 1).take(limit) {
        let row = format!("{line}\n");
        if body.len() + row.len() > BODY_BUDGET {
            break;
        }
        body.push_str(&row);
        end = i + 1;
    }
    let truncated = end < lines.0.len();
    let range = if end == start {
        "empty".to_owned()
    } else {
        format!("{offset}-{end}")
    };
    let mut stdout = format!(
        "Document-Format: {}\nSource-SHA256: {digest}\nExtracted-Range: {range}\nExtracted-Lines: {}\n{body}",
        format.name(),
        lines.0.len()
    );
    if truncated {
        stdout.push_str(&format!("Next-Offset: {}\n", end + 1));
    }
    Ok(Output { stdout, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extracted_pagination_is_deterministic_and_validates_limits() {
        let mut lines = Lines::default();
        lines.section("--- Page 1 ---").unwrap();
        lines.push("", "a\nb").unwrap();
        lines.section("--- Page 2 ---").unwrap();
        lines.push("", "c").unwrap();
        let first = render(Format::Pdf, b"bytes", &lines, 3, 1).unwrap();
        assert!(first.stdout.contains("--- Page 1 ---\nb\nNext-Offset: 4"));
        assert!(!first.stdout.contains("3: "));
        assert!(first.truncated);
        assert_eq!(
            first.stdout,
            render(Format::Pdf, b"bytes", &lines, 3, 1).unwrap().stdout
        );
        assert_ne!(
            first.stdout,
            render(Format::Pdf, b"changed", &lines, 3, 1)
                .unwrap()
                .stdout
        );
        let second = render(Format::Pdf, b"bytes", &lines, 4, 2).unwrap();
        assert!(!second.stdout.contains("Page 1"));
        assert!(second.stdout.contains("--- Page 2 ---\nc"));
        let tail = render(Format::Pdf, b"bytes", &lines, 6, 200).unwrap();
        assert!(tail.stdout.contains("Extracted-Range: empty"));
        assert!(!tail.truncated);
        for (offset, limit) in [(0, 1), (1, 0), (1, 2001)] {
            assert_eq!(
                render(Format::Pdf, b"", &lines, offset, limit).unwrap_err(),
                Error::InvalidRange
            );
        }
        assert!(render(Format::Pdf, b"", &lines, 1, 2000).is_ok());
    }

    #[test]
    fn long_unicode_lines_keep_references_and_preview_continuations() {
        let mut lines = Lines::default();
        lines.section("--- Page 3 ---").unwrap();
        lines.push("", &"é🙂".repeat(30000)).unwrap();
        let mut offset = 1;
        let mut rebuilt = String::new();
        loop {
            let output = render(Format::Pdf, b"", &lines, offset, 2000).unwrap();
            assert!(output.stdout.len() <= 50 * 1024);
            assert!(output.stdout.contains("--- Page 3 ---"));
            for line in output.stdout.lines() {
                if line.starts_with('é') || line.starts_with('🙂') {
                    rebuilt.push_str(line);
                }
            }
            if !output.truncated {
                break;
            }
            offset = output
                .stdout
                .lines()
                .find_map(|l| l.strip_prefix("Next-Offset: "))
                .unwrap()
                .parse()
                .unwrap();
        }
        assert_eq!(rebuilt, "é🙂".repeat(30000));
    }
}
