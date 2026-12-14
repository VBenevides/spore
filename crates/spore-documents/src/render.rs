use crate::{Error, Format, worker::Output};
use sha2::{Digest, Sha256};

/// Deterministic extracted lines with bounded line widths and preserved references.
#[derive(Default)]
pub struct Lines(pub(crate) Vec<String>, usize);

impl Lines {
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
                self.1 = self
                    .1
                    .checked_add(row.len() + 1)
                    .ok_or(Error::OutputBudget)?;
                if self.1 > crate::MAX_EXPANDED_BYTES as usize {
                    return Err(Error::OutputBudget);
                }
                self.0.push(row);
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
    let mut body = String::new();
    let mut end = offset.saturating_sub(1);
    // Reserve room for fixed metadata and continuation fields within 50 KiB.
    const BODY_BUDGET: usize = 50 * 1024 - 1024;
    for (i, line) in lines.0.iter().enumerate().skip(offset - 1).take(limit) {
        let row = format!("{}: {line}\n", i + 1);
        if body.len() + row.len() > BODY_BUDGET {
            break;
        }
        body.push_str(&row);
        end = i + 1;
    }
    let truncated = end < lines.0.len();
    let range = if body.is_empty() {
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
        lines.push("[page 1] ", "a\nb").unwrap();
        lines.push("[page 2] ", "c").unwrap();
        let first = render(Format::Pdf, b"bytes", &lines, 2, 1).unwrap();
        assert!(first.stdout.contains("2: [page 1] b\nNext-Offset: 3"));
        assert!(first.truncated);
        assert_eq!(
            first.stdout,
            render(Format::Pdf, b"bytes", &lines, 2, 1).unwrap().stdout
        );
        assert_ne!(
            first.stdout,
            render(Format::Pdf, b"changed", &lines, 2, 1)
                .unwrap()
                .stdout
        );
        let tail = render(Format::Pdf, b"bytes", &lines, 4, 200).unwrap();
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
        lines.push("[page 3] ", &"é🙂".repeat(30000)).unwrap();
        let mut offset = 1;
        let mut rebuilt = String::new();
        loop {
            let output = render(Format::Pdf, b"", &lines, offset, 2000).unwrap();
            assert!(output.stdout.len() <= 50 * 1024);
            for line in output.stdout.lines() {
                if let Some((_, value)) = line.split_once(": [page 3] ") {
                    rebuilt.push_str(value);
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
