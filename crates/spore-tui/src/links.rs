//! Copy-only Markdown link targets. No destination is opened or executed.
use ratatui::{layout::Rect, text::Line};
use std::path::{Component, Path, PathBuf};
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Debug)]
pub(crate) struct InlineLink {
    pub text: String,
    pub target: String,
}

#[derive(Clone, Debug)]
pub struct RenderedLink {
    pub line: usize,
    pub column: u16,
    pub width: u16,
    pub target: String,
}

#[derive(Clone, Debug)]
pub struct LinkHit {
    pub rect: Rect,
    pub target: String,
}

impl crate::ClientState {
    /// Return a copy target only for a visible link cell from the last frame.
    pub fn link_target_at(&self, column: u16, row: u16) -> Option<String> {
        self.link_hits
            .borrow()
            .iter()
            .find(|hit| hit.rect.contains((column, row).into()))
            .map(|hit| hit.target.clone())
    }
}

/// Find the label and destination boundaries after an opening `[`. Balance
/// brackets and parentheses so filenames such as `report (2).md` stay intact.
pub(crate) fn bounds(after: &str) -> Option<(usize, usize)> {
    let mut brackets = 0usize;
    let mut escaped = false;
    let mut label_end = None;
    for (index, ch) in after.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '[' => brackets += 1,
            ']' if brackets == 0 => {
                label_end = Some(index);
                break;
            }
            ']' => brackets -= 1,
            _ => {}
        }
    }
    let end = label_end?;
    let destination = after.get(end + 2..)?;
    if !after[end..].starts_with("](") {
        return None;
    }
    let mut parentheses = 0usize;
    escaped = false;
    for (index, ch) in destination.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '(' => parentheses += 1,
            ')' if parentheses == 0 => return Some((end, index)),
            ')' => parentheses -= 1,
            _ => {}
        }
    }
    None
}

/// Resolve file destinations lexically. The file need not exist. URI schemes
/// and same-document anchors are preserved; neither triggers external actions.
pub(crate) fn destination(raw: &str, workspace: Option<&Path>) -> String {
    let raw = raw.trim().trim_start_matches('<').trim_end_matches('>');
    let scheme = raw.split_once(':').is_some_and(|(prefix, _)| {
        prefix.starts_with(|c: char| c.is_ascii_alphabetic())
            && prefix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    });
    if raw.is_empty() || raw.starts_with('#') || scheme {
        return raw.to_owned();
    }
    let (file, fragment) = raw
        .split_once('#')
        .map_or((raw, None), |(file, fragment)| (file, Some(fragment)));
    let path = Path::new(file);
    let base = workspace
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok());
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else if let Some(base) = base {
        base.join(path)
    } else {
        return raw.to_owned();
    };
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    let mut target = normalized.to_string_lossy().into_owned();
    if let Some(fragment) = fragment {
        target.push('#');
        target.push_str(fragment);
    }
    target
}

/// Map rendered link text through the same character wrapping as section lines.
/// Store one hit range per visible row; wide characters occupy all their cells.
pub(crate) fn wrapped_links(
    line: &Line<'_>,
    links: &[InlineLink],
    width: usize,
    first_line: usize,
) -> Vec<RenderedLink> {
    let text = line.to_string();
    let width = width.max(1);
    let mut result = Vec::new();
    for link in links {
        for (start, _) in text.match_indices(&link.text) {
            wrap_occurrence(&text, link, start, width, first_line, &mut result);
        }
    }
    result
}

fn wrap_occurrence(
    text: &str,
    link: &InlineLink,
    start: usize,
    width: usize,
    first_line: usize,
    result: &mut Vec<RenderedLink>,
) {
    let end = start + link.text.len();
    let mut row = first_line;
    let mut column = 0usize;
    let mut range: Option<RenderedLink> = None;
    for (index, ch) in text.char_indices() {
        let cells = ch.width().unwrap_or(0);
        if column > 0 && column + cells > width {
            if let Some(hit) = range.take() {
                result.push(hit);
            }
            row += 1;
            column = 0;
        }
        if index >= start && index < end && cells > 0 {
            let hit = range.get_or_insert_with(|| RenderedLink {
                line: row,
                column: (column + 2) as u16,
                width: 0,
                target: link.target.clone(),
            });
            hit.width = hit.width.saturating_add(cells as u16);
        }
        column += cells;
        if index >= end {
            break;
        }
    }
    if let Some(hit) = range {
        result.push(hit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_wide_link_text_keeps_each_wrapped_cell_range() {
        let links = [InlineLink {
            text: "界界".into(),
            target: "copy-target".into(),
        }];
        let hits = wrapped_links(&Line::from("x界界 y界界"), &links, 5, 7);
        let cells: Vec<_> = hits
            .iter()
            .map(|hit| (hit.line, hit.column, hit.width))
            .collect();
        assert_eq!(cells, vec![(7, 3, 4), (8, 4, 2), (9, 2, 2)]);
        assert!(hits.iter().all(|hit| hit.target == "copy-target"));
    }
}
