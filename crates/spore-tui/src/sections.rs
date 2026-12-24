//! Semantic labels come from structured events, never from body text.
use crate::theme::{Theme, Token};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, VecDeque},
    rc::Rc,
};
use unicode_width::UnicodeWidthChar;

#[cfg(test)]
#[path = "render_cache_tests.rs"]
mod render_cache_tests;

/// Most per-block overrides retained for one client session. Older overrides
/// are discarded so a long conversation cannot grow this state without bound.
pub const MAX_BLOCK_OVERRIDES: usize = 256;
/// Accounted retained payload, excluding allocator metadata and live frame handles.
pub const RENDER_CACHE_BYTES: usize = 16 * 1024 * 1024;
const LAYOUT_CACHE_BYTES: usize = 4 * 1024 * 1024;
const LAYOUT_CACHE_ENTRIES: usize = 4096;
/// Maximum visual body rows shown by a collapsed tool/skill/error block.
const COLLAPSED_BODY_ROWS: usize = 4;
/// Maximum visual header rows shown by a collapsed tool/skill/error block.
const COLLAPSED_HEADER_ROWS: usize = 5;
/// Maximum thumbnail rows an attachment preview may occupy.
const ATTACHMENT_PREVIEW_ROWS: usize = 10;

fn underscore_can_open(text: &str, index: usize, len: usize) -> bool {
    let before = text[..index].chars().next_back();
    let after = text[index + len..].chars().next();
    !before.is_some_and(char::is_alphanumeric) && after.is_some_and(|c| !c.is_whitespace())
}
fn underscore_can_close(text: &str, index: usize, len: usize) -> bool {
    let before = text[..index].chars().next_back();
    let after = text[index + len..].chars().next();
    before.is_some_and(|c| !c.is_whitespace()) && !after.is_some_and(char::is_alphanumeric)
}
fn find_underscore_plain(text: &str, delimiter: &str, from: usize, open: bool) -> Option<usize> {
    let mut start = from;
    while let Some(offset) = text[start..].find(delimiter) {
        let index = start + offset;
        if (open && underscore_can_open(text, index, delimiter.len()))
            || (!open && underscore_can_close(text, index, delimiter.len()))
        {
            return Some(index);
        }
        start = index + delimiter.len();
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiffOp {
    Same,
    Removed,
    Added,
}

#[derive(Clone)]
struct DiffLine {
    prefix: String,
    prefix_token: Token,
    segments: Vec<(String, Token)>,
}

/// Return (kind, prefix including marker/line number, content).
fn parse_diff_line(line: &str) -> Option<(char, String, &str)> {
    if line.starts_with("--- ") || line.starts_with("+++ ") {
        return None;
    }
    let kind = match line.as_bytes().first()? {
        b'-' => '-',
        b'+' => '+',
        b' ' => ' ',
        _ => return None,
    };
    let rest = &line[1..];
    if let Some((number, text)) = rest.split_once(": ")
        && !number.is_empty()
        && number.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Some((kind, format!("{kind}{number}: "), text));
    }
    Some((kind, kind.to_string(), rest))
}

fn diff_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut word = None;
    for character in text.chars() {
        let is_word = character.is_alphanumeric() || character == '_';
        match word {
            Some(previous) if previous == is_word => current.push(character),
            Some(_) => {
                tokens.push(std::mem::take(&mut current));
                current.push(character);
                word = Some(is_word);
            }
            None => {
                current.push(character);
                word = Some(is_word);
            }
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn token_diff(old: &str, new: &str) -> Vec<(DiffOp, String)> {
    let a = diff_tokens(old);
    let b = diff_tokens(new);
    if a.len().saturating_mul(b.len()) > 40_000 {
        return bounded_token_diff(&a, &b);
    }
    lcs_token_diff(&a, &b)
}

/// Diff two large token runs by trimming the shared prefix and suffix, so the
/// quadratic table is never built.
fn bounded_token_diff(a: &[String], b: &[String]) -> Vec<(DiffOp, String)> {
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let mut ops = Vec::new();
    ops.extend(
        a[..prefix]
            .iter()
            .map(|token| (DiffOp::Same, token.clone())),
    );
    ops.extend(
        a[prefix..a.len() - suffix]
            .iter()
            .map(|token| (DiffOp::Removed, token.clone())),
    );
    ops.extend(
        b[prefix..b.len() - suffix]
            .iter()
            .map(|token| (DiffOp::Added, token.clone())),
    );
    ops.extend(
        a[a.len() - suffix..]
            .iter()
            .map(|token| (DiffOp::Same, token.clone())),
    );
    ops
}

/// Length table of the longest common subsequence of both token runs.
fn lcs_table(a: &[String], b: &[String], cols: usize) -> Vec<u32> {
    let mut table = vec![0u32; (a.len() + 1) * cols];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            table[i * cols + j] = if a[i] == b[j] {
                table[(i + 1) * cols + j + 1] + 1
            } else {
                table[(i + 1) * cols + j].max(table[i * cols + j + 1])
            };
        }
    }
    table
}

/// Diff two token runs through their longest common subsequence.
fn lcs_token_diff(a: &[String], b: &[String]) -> Vec<(DiffOp, String)> {
    let cols = b.len() + 1;
    let table = lcs_table(a, b, cols);
    let mut ops = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            ops.push((DiffOp::Same, a[i].clone()));
            i += 1;
            j += 1;
        } else if table[(i + 1) * cols + j] >= table[i * cols + j + 1] {
            ops.push((DiffOp::Removed, a[i].clone()));
            i += 1;
        } else {
            ops.push((DiffOp::Added, b[j].clone()));
            j += 1;
        }
    }
    ops.extend(a[i..].iter().map(|token| (DiffOp::Removed, token.clone())));
    ops.extend(b[j..].iter().map(|token| (DiffOp::Added, token.clone())));
    ops
}

fn diff_segments(ops: &[(DiffOp, String)], keep: DiffOp) -> Vec<(String, Token)> {
    let mut out: Vec<(String, Token)> = Vec::new();
    let mut text = String::new();
    let mut token = None;
    for (op, part) in ops {
        if *op != DiffOp::Same && *op != keep {
            continue;
        }
        let next = match op {
            DiffOp::Same => Token::Grey,
            DiffOp::Removed => Token::Error,
            DiffOp::Added => Token::Mint,
        };
        if token != Some(next) && !text.is_empty() {
            out.push((std::mem::take(&mut text), token.unwrap()));
        }
        token = Some(next);
        text.push_str(part);
    }
    if !text.is_empty() {
        out.push((text, token.unwrap()));
    }
    out
}

fn diff_highlights(all_lines: &[String], start: usize) -> Vec<Option<DiffLine>> {
    let mut out = vec![None; all_lines.len()];
    let mut removed: Vec<(usize, String, String)> = Vec::new();
    let mut added: Vec<(usize, String, String)> = Vec::new();
    fn flush(
        out: &mut [Option<DiffLine>],
        removed: &mut Vec<(usize, String, String)>,
        added: &mut Vec<(usize, String, String)>,
    ) {
        let pairs = removed.len().min(added.len());
        for index in 0..removed.len().max(added.len()) {
            if index < pairs {
                let (ri, rp, rt) = &removed[index];
                let (ai, ap, at) = &added[index];
                let ops = token_diff(rt, at);
                out[*ri] = Some(DiffLine {
                    prefix: rp.clone(),
                    prefix_token: Token::Error,
                    segments: diff_segments(&ops, DiffOp::Removed),
                });
                out[*ai] = Some(DiffLine {
                    prefix: ap.clone(),
                    prefix_token: Token::Mint,
                    segments: diff_segments(&ops, DiffOp::Added),
                });
            } else if index < removed.len() {
                let (ri, rp, rt) = &removed[index];
                out[*ri] = Some(DiffLine {
                    prefix: rp.clone(),
                    prefix_token: Token::Error,
                    segments: vec![(rt.clone(), Token::Error)],
                });
            } else {
                let (ai, ap, at) = &added[index];
                out[*ai] = Some(DiffLine {
                    prefix: ap.clone(),
                    prefix_token: Token::Mint,
                    segments: vec![(at.clone(), Token::Mint)],
                });
            }
        }
        removed.clear();
        added.clear();
    }
    for (offset, line) in all_lines.iter().enumerate().skip(start) {
        let Some((kind, prefix, text)) = parse_diff_line(line) else {
            flush(&mut out, &mut removed, &mut added);
            continue;
        };
        if kind == '-' {
            removed.push((offset, prefix, text.to_owned()));
        } else if kind == '+' {
            added.push((offset, prefix, text.to_owned()));
        } else {
            flush(&mut out, &mut removed, &mut added);
        }
    }
    flush(&mut out, &mut removed, &mut added);
    out
}

#[derive(Default)]
struct InlineContext<'a> {
    workspace: Option<&'a std::path::Path>,
    links: Vec<crate::links::InlineLink>,
}

fn inline_line(text: &str, base: Style, code: Style, theme: Theme) -> Line<'static> {
    inline_line_with_links(text, base, code, theme, &mut InlineContext::default(), 0)
}

/// Inline delimiters in precedence order. At the same position the longer
/// delimiter wins.
const INLINE_DELIMITERS: [&str; 8] = ["**", "__", "~~", "<u>", "`", "*", "_", "["];

/// Absence is stable across suffixes. Every suffix starts after a delimiter or
/// closer, whose last character is non-alphanumeric, so the underscore boundary
/// rules give the same answer at the start of a later suffix.
fn delimiter_slot(delimiter: &str) -> usize {
    INLINE_DELIMITERS
        .iter()
        .position(|candidate| *candidate == delimiter)
        .expect("every delimiter has a slot")
}

/// The earliest inline delimiter in the text. At the same position the longer
/// delimiter wins. A delimiter that does not occur in this suffix cannot occur
/// in a later suffix, so it is skipped after its first miss.
fn next_delimiter(
    rest: &str,
    absent: &mut [bool; INLINE_DELIMITERS.len()],
) -> Option<(usize, &'static str)> {
    let mut found: Option<(usize, &'static str)> = None;
    for (slot, delimiter) in INLINE_DELIMITERS.iter().enumerate() {
        if absent[slot] {
            continue;
        }
        let index = match *delimiter {
            "__" | "_" => find_underscore_plain(rest, delimiter, 0, true),
            _ => rest.find(*delimiter),
        };
        let Some(index) = index else {
            absent[slot] = true;
            continue;
        };
        let better = found.is_none_or(|(current, current_delimiter)| {
            index < current || (index == current && delimiter.len() > current_delimiter.len())
        });
        if better {
            found = Some((index, *delimiter));
        }
    }
    found
}

/// Where the text after an opening delimiter closes: the offset, the closing
/// text, and the length of any link target.
fn closing_delimiter(delimiter: &str, after: &str) -> Option<(usize, &'static str, usize)> {
    match delimiter {
        "`" => after.find('`').map(|end| (end, "`", 0)),
        "**" => after.find(delimiter).map(|end| (end, "**", 0)),
        "__" => find_underscore_plain(after, delimiter, 0, false).map(|end| (end, "__", 0)),
        "~~" => after.find("~~").map(|end| (end, "~~", 0)),
        "*" => after.find(delimiter).map(|end| (end, "*", 0)),
        "_" => find_underscore_plain(after, delimiter, 0, false).map(|end| (end, "_", 0)),
        "<u>" => after.find("</u>").map(|end| (end, "</u>", 0)),
        "[" => crate::links::bounds(after).map(|(end, url_end)| (end, ")", url_end)),
        _ => None,
    }
}

fn inline_line_with_links(
    text: &str,
    base: Style,
    code: Style,
    theme: Theme,
    context: &mut InlineContext<'_>,
    depth: usize,
) -> Line<'static> {
    use ratatui::text::Span;
    if depth >= 16 {
        return Line::styled(text.to_owned(), base);
    }
    let mut spans = Vec::new();
    let mut rest = text;
    let mut absent = [false; INLINE_DELIMITERS.len()];
    let mut unclosed = [false; INLINE_DELIMITERS.len()];
    while !rest.is_empty() {
        let found = next_delimiter(rest, &mut absent);
        let Some((index, delimiter)) = found else {
            spans.push(Span::styled(rest.to_owned(), base));
            break;
        };
        if index > 0 {
            spans.push(Span::styled(rest[..index].to_owned(), base));
        }
        let after = &rest[index + delimiter.len()..];
        let slot = delimiter_slot(delimiter);
        let close = if unclosed[slot] {
            None
        } else {
            closing_delimiter(delimiter, after)
        };
        let Some((end, closer, url_end)) = close else {
            unclosed[slot] = true;
            spans.push(Span::styled(delimiter.to_owned(), base));
            rest = after;
            continue;
        };
        let inside = &after[..end];
        match delimiter {
            "`" => spans.push(Span::styled(inside.to_owned(), code)),
            "**" | "__" => {
                spans.extend(
                    inline_line_with_links(
                        inside,
                        base.add_modifier(Modifier::BOLD),
                        code,
                        theme,
                        context,
                        depth + 1,
                    )
                    .spans,
                );
            }
            "*" | "_" => {
                spans.push(Span::styled(
                    inside.to_owned(),
                    base.add_modifier(Modifier::ITALIC),
                ));
            }
            "~~" => {
                spans.push(Span::styled(
                    inside.to_owned(),
                    base.add_modifier(Modifier::CROSSED_OUT),
                ));
            }
            "<u>" => {
                spans.push(Span::styled(
                    inside.to_owned(),
                    base.add_modifier(Modifier::UNDERLINED),
                ));
            }
            "[" => {
                let url = crate::links::destination(
                    &after[end + 2..end + 2 + url_end],
                    context.workspace,
                );
                let mut label =
                    inline_line_with_links(inside, base, code, theme, context, depth + 1);
                let visible = format!("{} ({url})", label);
                for span in &mut label.spans {
                    span.style = span
                        .style
                        .patch(theme.style(Token::Cyan).add_modifier(Modifier::UNDERLINED));
                }
                spans.extend(label.spans);
                spans.push(Span::styled(format!(" ({url})"), theme.style(Token::Muted)));
                if !url.is_empty() {
                    context.links.push(crate::links::InlineLink {
                        text: visible,
                        target: url,
                    });
                }
                let consumed = end + 2 + url_end + 1;
                rest = &after[consumed..];
                continue;
            }
            _ => {}
        }
        rest = &after[end + closer.len()..];
    }
    Line::from(spans).style(base)
}

fn inline_width(line: &Line<'static>) -> usize {
    line.spans
        .iter()
        .map(|span| {
            span.content
                .chars()
                .map(|ch| ch.width().unwrap_or(0))
                .sum::<usize>()
        })
        .sum()
}

fn wrap_line(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    use ratatui::text::Span;
    let width = width.max(1);
    let base = line.style;
    let mut out = Vec::new();
    let mut spans = Vec::new();
    let mut used = 0usize;
    for span in line.spans {
        let mut text = String::new();
        for ch in span.content.chars() {
            let char_width = ch.width().unwrap_or(0);
            if used > 0 && used + char_width > width {
                if !text.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut text), span.style));
                }
                out.push(Line::from(std::mem::take(&mut spans)).style(base));
                used = 0;
            }
            text.push(ch);
            used += char_width;
        }
        if !text.is_empty() {
            spans.push(Span::styled(text, span.style));
        }
    }
    if !spans.is_empty() || out.is_empty() {
        out.push(Line::from(spans).style(base));
    }
    out
}

#[derive(Clone)]
struct TableLayout {
    widths: Vec<usize>,
    header: bool,
    separator: bool,
}

/// Widest table that the transcript formats as a grid. A model can emit an
/// arbitrarily wide row, and a terminal cannot show it usefully beyond this
/// bound. Wider rows stay literal text.
const MAX_TABLE_COLUMNS: usize = 32;

fn table_cells(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|')?.strip_suffix('|')?;
    let cells = inner
        .split('|')
        .take(MAX_TABLE_COLUMNS + 1)
        .map(|cell| cell.trim().to_owned())
        .collect::<Vec<_>>();
    (cells.len() >= 2 && cells.len() <= MAX_TABLE_COLUMNS).then_some(cells)
}

fn table_separator(cells: &[String]) -> bool {
    cells.iter().all(|cell| {
        let value = cell.trim_matches(':');
        !value.is_empty() && value.chars().all(|ch| ch == '-')
    })
}

fn table_layouts(
    lines: &[String],
    theme: crate::theme::Theme,
    content_width: usize,
) -> Vec<Option<TableLayout>> {
    let mut layouts = vec![None; lines.len()];
    let mut code = false;
    let mut index = 0usize;
    while index < lines.len() {
        if lines[index].trim_start().starts_with("```") {
            code = !code;
            index += 1;
            continue;
        }
        if code || table_cells(&lines[index]).is_none() {
            index += 1;
            continue;
        }
        let start = index;
        let rows = collect_table_rows(lines, &mut index);
        if !rows.iter().any(|(_, cells)| table_separator(cells)) {
            continue;
        }
        let columns = rows.iter().map(|(_, cells)| cells.len()).max().unwrap_or(0);
        let widths = table_widths(&rows, columns, theme, content_width);
        apply_layout(&mut layouts, &rows, &widths);
        if index == start {
            index += 1;
        }
    }
    layouts
}

/// Read the run of table rows that starts at `index`.
fn collect_table_rows(lines: &[String], index: &mut usize) -> Vec<(usize, Vec<String>)> {
    let mut rows = Vec::new();
    while *index < lines.len() {
        let Some(cells) = table_cells(&lines[*index]) else {
            break;
        };
        rows.push((*index, cells));
        *index += 1;
    }
    rows
}

/// Width of every column, shrunk until the table fits the content width.
fn table_widths(
    rows: &[(usize, Vec<String>)],
    columns: usize,
    theme: crate::theme::Theme,
    content_width: usize,
) -> Vec<usize> {
    let mut widths = vec![0usize; columns];
    for (_, cells) in rows {
        for (column, cell) in cells.iter().enumerate() {
            widths[column] = widths[column].max(inline_width(&inline_line(
                cell,
                theme.style(Token::TextBright),
                theme.style(Token::Mint),
                theme,
            )));
        }
    }
    let minimum = columns.saturating_mul(3);
    let available = content_width
        .saturating_sub(minimum.saturating_add(1))
        .max(minimum);
    shrink_widths(&mut widths, available);
    widths
}

/// Take cells from the widest columns until the table fits the content width.
/// One level pass replaces the old per-cell loop, so a large row cannot spend
/// quadratic time reducing one column at a time.
fn shrink_widths(widths: &mut [usize], available: usize) {
    let Some(maximum) = widths.iter().copied().max() else {
        return;
    };
    if maximum <= 3 || widths.iter().sum::<usize>() <= available {
        return;
    }
    // The lowest level that keeps every column at three cells.
    let target = available.max(widths.len().saturating_mul(3));
    let original = widths.to_vec();
    let (mut low, mut high) = (3, maximum);
    while low < high {
        let middle = (low + high).div_ceil(2);
        let total = original
            .iter()
            .map(|width| (*width).min(middle))
            .sum::<usize>();
        if total <= target {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    let mut total = 0;
    for (width, original) in widths.iter_mut().zip(&original) {
        *width = (*original).min(low);
        total += *width;
    }
    // Hand out the cells that the level pass left, without exceeding a
    // column's natural width.
    let mut remaining = target.saturating_sub(total);
    for (width, original) in widths.iter_mut().zip(&original) {
        if remaining == 0 {
            break;
        }
        if *original > low {
            *width += 1;
            remaining -= 1;
        }
    }
}

fn apply_layout(
    layouts: &mut [Option<TableLayout>],
    rows: &[(usize, Vec<String>)],
    widths: &[usize],
) {
    for (offset, (line, cells)) in rows.iter().enumerate() {
        layouts[*line] = Some(TableLayout {
            widths: widths.to_vec(),
            header: offset == 0,
            separator: table_separator(cells),
        });
    }
}

fn table_lines(
    cells: &[String],
    layout: &TableLayout,
    theme: crate::theme::Theme,
) -> (Vec<Line<'static>>, Vec<Vec<(u16, u16)>>) {
    if layout.separator {
        return (vec![separator_line(layout, theme)], Vec::new());
    }
    let wrapped = wrapped_cells(cells, layout, theme);
    let height = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let cells = (0..height)
        .map(|row| {
            // The gutter and the opening "| " take two columns each.
            let mut x = 4;
            layout
                .widths
                .iter()
                .zip(&wrapped)
                .map(|(width, parts)| {
                    let cell = (x, parts.get(row).map_or(0, inline_width));
                    x += width + 3;
                    (cell.0 as u16, cell.1 as u16)
                })
                .collect()
        })
        .collect();
    let lines = (0..height)
        .map(|row| table_row(&wrapped, layout, row, theme))
        .collect();
    (lines, cells)
}

/// Wrap every cell of one table row to its column width.
fn wrapped_cells(
    cells: &[String],
    layout: &TableLayout,
    theme: crate::theme::Theme,
) -> Vec<Vec<Line<'static>>> {
    layout
        .widths
        .iter()
        .enumerate()
        .map(|(column, width)| {
            let cell = cells.get(column).map_or("", String::as_str);
            let line = inline_line(
                cell,
                table_cell_style(layout.header, theme),
                theme.style(Token::Mint),
                theme,
            );
            wrap_line(line, *width)
        })
        .collect()
}

fn table_cell_style(header: bool, theme: crate::theme::Theme) -> Style {
    if header {
        theme.style(Token::TextBright).add_modifier(Modifier::BOLD)
    } else {
        theme.style(Token::TextBright)
    }
}

/// Text that closes a cell; the last cell has no trailing space.
fn cell_divider(last: bool) -> &'static str {
    if last { " |" } else { " | " }
}

fn table_row(
    wrapped: &[Vec<Line<'static>>],
    layout: &TableLayout,
    row: usize,
    theme: crate::theme::Theme,
) -> Line<'static> {
    let mut spans = vec![Span::styled("| ", theme.style(Token::Muted))];
    for (column, width) in layout.widths.iter().enumerate() {
        let line = wrapped[column].get(row);
        let visible = line.map(inline_width).unwrap_or(0);
        if let Some(line) = line {
            spans.extend(line.spans.clone());
        }
        if visible < *width {
            spans.push(Span::styled(
                " ".repeat(width - visible),
                theme.style(Token::TextBright),
            ));
        }
        spans.push(Span::styled(
            cell_divider(column + 1 == layout.widths.len()),
            theme.style(Token::Muted),
        ));
    }
    Line::from(spans).style(theme.style(Token::TextBright))
}

fn separator_line(layout: &TableLayout, theme: crate::theme::Theme) -> Line<'static> {
    let mut spans = vec![Span::styled("| ", theme.style(Token::Muted))];
    for (column, width) in layout.widths.iter().enumerate() {
        spans.push(Span::styled("-".repeat(*width), theme.style(Token::Muted)));
        spans.push(Span::styled(
            cell_divider(column + 1 == layout.widths.len()),
            theme.style(Token::Muted),
        ));
    }
    Line::from(spans).style(theme.style(Token::Muted))
}

fn fence_line(info: &str, code: &mut bool, theme: crate::theme::Theme) -> Line<'static> {
    if *code {
        *code = false;
        return Line::styled("```", theme.style(Token::Muted));
    }
    *code = true;
    let name = info.trim();
    let caption = if name.is_empty() {
        "```".to_string()
    } else {
        format!("``` {name}")
    };
    Line::styled(
        caption,
        theme.style(Token::Mint).add_modifier(Modifier::BOLD),
    )
}

fn code_line(body: &str, theme: crate::theme::Theme) -> Line<'static> {
    Line::styled(body.to_string(), theme.style(Token::Text))
}

fn assistant_line(
    body: &str,
    code: &mut bool,
    theme: crate::theme::Theme,
    context: &mut InlineContext<'_>,
) -> Line<'static> {
    use crate::theme::Token;
    let trimmed = body.trim_start();
    if let Some(info) = trimmed.strip_prefix("```") {
        return fence_line(info, code, theme);
    }
    if *code {
        return code_line(body, theme);
    }
    if let Some(heading) = trimmed.strip_prefix('#') {
        let heading = heading.trim_start_matches('#').trim_start();
        return inline_line_with_links(
            heading,
            theme.title(),
            theme.style(Token::Mint),
            theme,
            context,
            0,
        );
    }
    if let Some(quote) = trimmed.strip_prefix('>') {
        let mut line = inline_line_with_links(
            quote.trim_start(),
            theme.style(Token::Muted).add_modifier(Modifier::ITALIC),
            theme.style(Token::Mint),
            theme,
            context,
            0,
        );
        line.spans
            .insert(0, Span::styled("▎ ", theme.style(Token::Teal)));
        return line;
    }
    if let Some(item) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
    {
        let mut line = inline_line_with_links(
            item,
            theme.style(Token::TextBright),
            theme.style(Token::Mint),
            theme,
            context,
            0,
        );
        line.spans.insert(0, Span::styled("• ", theme.accent()));
        return line;
    }
    inline_line_with_links(
        body,
        theme.style(Token::TextBright),
        theme.style(Token::Mint),
        theme,
        context,
        0,
    )
}

fn highlight_inline(text: &str, style: Style, code: Style) -> Line<'static> {
    let mut spans = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        if let Some(close) = rest[open + 1..].find('`') {
            let close = open + 1 + close;
            if open > 0 {
                spans.push(Span::styled(rest[..open].to_string(), style));
            }
            spans.push(Span::styled(rest[open + 1..close].to_string(), code));
            rest = &rest[close + 1..];
            continue;
        }
        break;
    }
    if !rest.is_empty() || spans.is_empty() {
        spans.push(Span::styled(rest.to_string(), style));
    }
    Line::from(spans).style(style)
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    User,
    Assistant,
    Tool,
    Error,
    Skill,
    Thinking,
    Notice,
    Timer,
    Exec,
    Command,
    /// Host-written job completion block.
    Job,
}

impl Kind {
    /// Blocks whose body can be folded independently. User prompts, answers,
    /// notices, and timers always stay fully visible. Reasoning folds like a
    /// tool block, because one turn can stream hundreds of kilobytes of it.
    pub fn collapsible(self) -> bool {
        matches!(
            self,
            Self::Tool | Self::Error | Self::Skill | Self::Thinking
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub kind: Kind,
    pub text: String,
    /// Workspace-relative attachment labels. The renderer shows a bounded
    /// thumbnail for each; unknown or unreadable labels stay textual.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
}

impl Section {
    pub fn collapsible(&self) -> bool {
        self.kind.collapsible()
    }
}

/// One rendered block together with its stable identity. Tool events use the
/// server-assigned tool id; everything else uses a bounded content fingerprint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub section: Section,
    pub id: String,
    /// Cheap content identity. Tool ids are stable across running/completed
    /// output, so this distinguishes cache entries when the body changes.
    pub content: u64,
}

/// Visible pointer target for one block header. `rect` is in terminal cells and
/// is refreshed on every transcript render.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockHit {
    pub id: String,
    pub rect: Rect,
    pub expanded: bool,
}

/// Per-block collapse overrides. The global `interface.tool_details` preference
/// remains the default; an override records an explicit per-block choice until
/// Ctrl+O expands or collapses every block again.
#[derive(Default)]
pub struct Blocks {
    overrides: VecDeque<(String, bool)>,
    hits: RefCell<Vec<BlockHit>>,
    rendered: RefCell<VecDeque<Rendered>>,
    /// The latest geometry of each block, by block id.
    layouts: RefCell<HashMap<String, CachedLayout>>,
    layout_pass: Cell<u64>,
    focused: RefCell<Option<String>>,
}

/// One native Kitty placement requested by a rendered block. `line` is the
/// first reserved blank row in the block's logical line output; the caller maps
/// it to a screen rectangle.
#[derive(Clone, Debug)]
pub struct NativeAttachment {
    pub line: usize,
    pub key: String,
    pub columns: u16,
    pub rows: u16,
    pub width: u32,
    pub height: u32,
    pub rgba: std::sync::Arc<[u8]>,
}

/// A table row that wrapped onto several lines.
#[derive(Clone, Debug)]
pub struct TableRow {
    /// Index of its first line.
    pub line: usize,
    /// For each line, the first column and the width of the text in each cell.
    pub cells: Vec<Vec<(u16, u16)>>,
}

/// A rendered block plus any native placements whose cells it reserved.
#[derive(Clone, Debug, Default)]
pub struct RenderOutput {
    pub lines: Vec<Line<'static>>,
    pub attachments: Vec<NativeAttachment>,
    pub links: Vec<crate::links::RenderedLink>,
    /// Visual rows occupied by the block header. The transcript uses this to
    /// make every wrapped header row a click target, not only the first.
    pub header_rows: usize,
    /// An image still decodes. Such output is not cached, so a later frame
    /// shows the picture.
    pub pending_images: bool,
    /// Indexes of lines that continue the line above because it wrapped.
    /// Copied text joins them.
    pub joins: Vec<usize>,
    /// Wrapped table rows. Copied text joins them cell by cell.
    pub table_rows: Vec<TableRow>,
}

/// Lightweight geometry retained independently of the rendered text/images.
#[derive(Debug)]
pub(crate) struct BlockLayout {
    pub starts: Vec<usize>,
    pub rows: usize,
    pub background_rows: usize,
}

struct CachedLayout {
    key: RenderKey,
    layout: Rc<BlockLayout>,
    pass: u64,
}

struct Rendered {
    key: RenderKey,
    output: Rc<RenderOutput>,
    bytes: usize,
}

/// Accounted cache retention, not process RSS or peak allocation volume.
#[derive(Debug)]
pub struct CacheUsage {
    pub render_entries: usize,
    pub render_bytes: usize,
    pub layout_entries: usize,
    pub layout_bytes: usize,
}

impl RenderOutput {
    fn retained_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            + self.lines.capacity() * std::mem::size_of::<Line<'static>>()
            + self.attachments.capacity() * std::mem::size_of::<NativeAttachment>()
            + self.links.capacity() * std::mem::size_of::<crate::links::RenderedLink>()
            + self.joins.capacity() * std::mem::size_of::<usize>()
            + self.table_rows.capacity() * std::mem::size_of::<TableRow>();
        for row in &self.table_rows {
            for cells in &row.cells {
                bytes = bytes.saturating_add(cells.capacity() * std::mem::size_of::<(u16, u16)>());
            }
        }
        for line in &self.lines {
            bytes = bytes.saturating_add(
                line.spans.capacity() * std::mem::size_of::<ratatui::text::Span<'static>>(),
            );
            for span in &line.spans {
                if let std::borrow::Cow::Owned(text) = &span.content {
                    bytes = bytes.saturating_add(text.capacity());
                }
            }
        }
        for image in &self.attachments {
            bytes = bytes
                .saturating_add(image.key.capacity())
                .saturating_add(image.rgba.len());
        }
        for link in &self.links {
            bytes = bytes.saturating_add(link.target.capacity());
        }
        bytes
    }
}

impl RenderKey {
    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.id.capacity()
            + self.workspace.as_ref().map_or(0, |path| path.capacity())
            + self
                .session_images
                .as_ref()
                .map_or(0, |path| path.capacity())
    }
}

fn layout_bytes(key: &RenderKey, layout: &BlockLayout) -> usize {
    key.retained_bytes()
        + std::mem::size_of::<BlockLayout>()
        + layout.starts.capacity() * std::mem::size_of::<usize>()
}

#[derive(Clone, PartialEq, Eq)]
struct RenderKey {
    id: String,
    content: u64,
    width: usize,
    expanded: bool,
    colors: bool,
    ascii: bool,
    native: bool,
    workspace: Option<std::path::PathBuf>,
    session_images: Option<std::path::PathBuf>,
}

impl Blocks {
    pub fn expanded(&self, id: &str, default: bool) -> bool {
        self.overrides
            .iter()
            .rev()
            .find(|(key, _)| key == id)
            .map_or(default, |(_, expanded)| *expanded)
    }

    /// Render one block with a bounded cache. Scrolling changes only the
    /// viewport, so parsing/markdown/highlighting must not run every frame.
    /// `native` requests Kitty placements; attachment line numbers stay
    /// relative to this block, and their keys are prefixed with the block id.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        block: &Block,
        width: usize,
        expanded: bool,
        colors: bool,
        ascii: bool,
        workspace: Option<&std::path::Path>,
        session_images: Option<&std::path::Path>,
        native: bool,
    ) -> Rc<RenderOutput> {
        self.render_with_theme(
            block,
            width,
            expanded,
            colors,
            ascii,
            workspace,
            session_images,
            native,
            Theme::current(colors),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_with_theme(
        &self,
        block: &Block,
        width: usize,
        expanded: bool,
        colors: bool,
        ascii: bool,
        workspace: Option<&std::path::Path>,
        session_images: Option<&std::path::Path>,
        native: bool,
        theme: Theme,
    ) -> Rc<RenderOutput> {
        let key = RenderKey {
            id: block.id.clone(),
            content: block.content,
            width,
            expanded,
            colors,
            ascii,
            native,
            workspace: workspace.map(std::path::Path::to_path_buf),
            session_images: session_images.map(std::path::Path::to_path_buf),
        };
        if let Some(entry) = self.rendered.borrow().iter().find(|entry| entry.key == key) {
            return entry.output.clone();
        }
        let mut output = render_with_images_and_theme(
            &block.section,
            width,
            expanded,
            workspace,
            session_images,
            native,
            theme,
        );
        for attachment in &mut output.attachments {
            attachment.key = format!("{}:{}", block.id, attachment.key);
        }
        let output = Rc::new(output);
        if !output.pending_images {
            self.cache_output(key, Rc::clone(&output), RENDER_CACHE_BYTES);
        }
        output
    }

    /// Start to lay out one view. `end_layout_pass` keeps every block of it.
    pub(crate) fn begin_layout_pass(&self) {
        self.layout_pass.set(self.layout_pass.get().wrapping_add(1));
    }

    /// Over the limits, drop the blocks that are not in the latest view. The
    /// blocks of that view stay, or each frame would render all of them again.
    pub(crate) fn end_layout_pass(&self) {
        let pass = self.layout_pass.get();
        let mut cache = self.layouts.borrow_mut();
        let bytes: usize = cache
            .values()
            .map(|cached| layout_bytes(&cached.key, &cached.layout))
            .sum();
        if cache.len() > LAYOUT_CACHE_ENTRIES || bytes > LAYOUT_CACHE_BYTES {
            cache.retain(|_, cached| cached.pass == pass);
        }
    }

    /// Cache geometry separately so off-screen blocks need not be rendered.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn layout(
        &self,
        block: &Block,
        width: usize,
        expanded: bool,
        colors: bool,
        ascii: bool,
        workspace: Option<&std::path::Path>,
        session_images: Option<&std::path::Path>,
        native: bool,
        theme: Theme,
    ) -> Rc<BlockLayout> {
        let key = RenderKey {
            id: block.id.clone(),
            content: block.content,
            width,
            expanded,
            colors,
            ascii,
            native,
            workspace: workspace.map(std::path::Path::to_path_buf),
            session_images: session_images.map(std::path::Path::to_path_buf),
        };
        let pass = self.layout_pass.get();
        if let Some(cached) = self.layouts.borrow_mut().get_mut(&key.id)
            && cached.key == key
        {
            cached.pass = pass;
            return Rc::clone(&cached.layout);
        }
        let output = self.render_with_theme(
            block,
            width,
            expanded,
            colors,
            ascii,
            workspace,
            session_images,
            native,
            theme,
        );
        let (starts, rows) = crate::ui::wrapped_starts(&output.lines, width);
        let background_rows = if output.lines.last().is_some_and(|line| line.width() == 0) {
            starts.last().copied().unwrap_or(0)
        } else {
            rows
        };
        let layout = Rc::new(BlockLayout {
            starts,
            rows,
            background_rows,
        });
        // A new streaming revision, width or expansion state replaces the old.
        let cached = CachedLayout {
            key,
            layout: Rc::clone(&layout),
            pass,
        };
        // A failed decode changes the row count, so wait for the result.
        if !output.pending_images {
            self.layouts
                .borrow_mut()
                .insert(cached.key.id.clone(), cached);
        }
        layout
    }

    fn cache_output(&self, key: RenderKey, output: Rc<RenderOutput>, budget: usize) {
        let bytes = output.retained_bytes().saturating_add(key.retained_bytes());
        let mut cache = self.rendered.borrow_mut();
        // A new streaming revision replaces the old payload for this block.
        cache.retain(|entry| entry.key.id != key.id);
        if bytes > budget {
            return;
        }
        let mut retained: usize = cache.iter().map(|entry| entry.bytes).sum();
        while !cache.is_empty()
            && (cache.len() >= MAX_BLOCK_OVERRIDES / 2 || retained.saturating_add(bytes) > budget)
        {
            retained = retained.saturating_sub(cache.pop_front().unwrap().bytes);
        }
        cache.push_back(Rendered { key, output, bytes });
    }

    pub fn cache_usage(&self) -> CacheUsage {
        let rendered = self.rendered.borrow();
        let layouts = self.layouts.borrow();
        CacheUsage {
            render_entries: rendered.len(),
            render_bytes: rendered.iter().map(|entry| entry.bytes).sum(),
            layout_entries: layouts.len(),
            layout_bytes: layouts
                .values()
                .map(|cached| layout_bytes(&cached.key, &cached.layout))
                .sum(),
        }
    }

    /// Toggle one block and return its new expanded state.
    pub fn toggle(&mut self, id: &str, default: bool) -> bool {
        let current = self.expanded(id, default);
        let next = !current;
        if let Some((_, expanded)) = self.overrides.iter_mut().find(|(key, _)| key == id) {
            *expanded = next;
        } else {
            self.overrides.push_back((id.to_owned(), next));
            while self.overrides.len() > MAX_BLOCK_OVERRIDES {
                self.overrides.pop_front();
            }
        }
        next
    }

    /// Forget every per-block choice so a global toggle applies uniformly.
    pub fn clear_overrides(&mut self) {
        self.overrides.clear();
    }

    pub fn overrides(&self) -> usize {
        self.overrides.len()
    }

    pub fn set_hits(&self, mut hits: Vec<BlockHit>) {
        // A header can wrap across several visual rows. The transcript reports
        // the first row with a full-width rect plus a one-column gutter hit for
        // the whole visible block, so extend each header rect over the wrapped
        // rows while never reaching past the block's visible bottom.
        let rendered = self.rendered.borrow();
        let mut bottoms: BTreeMap<String, u16> = BTreeMap::new();
        for hit in &hits {
            if hit.rect.width <= 1 {
                let bottom = hit.rect.y.saturating_add(hit.rect.height);
                let value = bottoms.entry(hit.id.clone()).or_insert(bottom);
                *value = (*value).max(bottom);
            }
        }
        for hit in &mut hits {
            if hit.rect.width <= 1 {
                continue;
            }
            let Some(entry) = rendered
                .iter()
                .rev()
                .find(|entry| entry.key.id == hit.id && entry.key.expanded == hit.expanded)
            else {
                continue;
            };
            let rows = entry.output.header_rows;
            let visible = bottoms.get(&hit.id).map_or(rows, |bottom| {
                rows.min(bottom.saturating_sub(hit.rect.y) as usize)
            });
            if visible > 1 {
                hit.rect.height = u16::try_from(visible).unwrap_or(u16::MAX);
            }
        }
        *self.hits.borrow_mut() = hits;
    }

    pub fn hits(&self) -> Vec<BlockHit> {
        self.hits.borrow().clone()
    }

    /// Remember the block a pointer last touched. Focus is sticky until another
    /// header is focused or the transcript resets.
    pub fn focus(&self, id: &str) {
        *self.focused.borrow_mut() = Some(id.to_owned());
    }

    pub fn focused(&self) -> Option<String> {
        self.focused.borrow().clone()
    }

    pub fn clear_focus(&self) {
        *self.focused.borrow_mut() = None;
    }

    /// Focus the collapsible header under a pointer, if any.
    pub fn focus_at(&self, column: u16, row: u16) -> Option<String> {
        let hit = self.hit_at(column, row)?;
        self.focus(&hit.id);
        Some(hit.id)
    }

    /// Resolve a pointer position to the header that owns it, newest first.
    pub fn hit_at(&self, column: u16, row: u16) -> Option<BlockHit> {
        self.hits
            .borrow()
            .iter()
            .rev()
            .find(|hit| {
                column >= hit.rect.x
                    && column < hit.rect.x.saturating_add(hit.rect.width)
                    && row >= hit.rect.y
                    && row < hit.rect.y.saturating_add(hit.rect.height)
            })
            .cloned()
    }

    /// Toggle the block under a pointer. Returns the new expanded state.
    pub fn toggle_at(&mut self, column: u16, row: u16, default: bool) -> Option<bool> {
        let hit = {
            let hits = self.hits.borrow();
            hits.iter()
                .rev()
                .find(|hit| {
                    column >= hit.rect.x
                        && column < hit.rect.x.saturating_add(hit.rect.width)
                        && row >= hit.rect.y
                        && row < hit.rect.y.saturating_add(hit.rect.height)
                })
                .map(|hit| hit.id.clone())?
        };
        self.focus(&hit);
        Some(self.toggle(&hit, default))
    }
}

fn kind_tag(kind: Kind) -> u8 {
    match kind {
        Kind::User => 0,
        Kind::Assistant => 1,
        Kind::Tool => 2,
        Kind::Error => 3,
        Kind::Skill => 4,
        Kind::Thinking => 5,
        Kind::Notice => 6,
        Kind::Timer => 7,
        Kind::Exec => 8,
        Kind::Command => 9,
        Kind::Job => 10,
    }
}

/// Bounded, deterministic identity for sections without a server event id.
/// The first 512 bytes and the full character count are hashed, so re-renders
/// keep the same key without retaining another copy of the body.
pub fn fingerprint(section: &Section) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut feed = |byte: u8| {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    };
    feed(kind_tag(section.kind));
    for byte in section.text.as_bytes().iter().take(512) {
        feed(*byte);
    }
    for byte in section.text.len().to_le_bytes() {
        feed(byte);
    }
    for byte in section.text.chars().count().to_le_bytes() {
        feed(byte);
    }
    format!("fp:{hash:016x}")
}

/// Disambiguate identical sections while keeping the first occurrence stable.
pub fn unique_id(base: String, seen: &mut BTreeMap<String, usize>) -> String {
    let count = seen.entry(base.clone()).or_default();
    let id = if *count == 0 {
        base
    } else {
        format!("{base}:{count}")
    };
    *count += 1;
    id
}

/// Attach stable content fingerprints to a rendered section list. Callers with
/// a server event id (for example a tool call id) should substitute that id
/// before rendering so per-block collapse survives history reloads.
pub(crate) fn content_hash(section: &Section) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    hash = hash.wrapping_mul(0x0000_0100_0000_01b3) ^ kind_tag(section.kind) as u64;
    for byte in section.text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    for image in &section.images {
        for byte in image.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

pub fn blocks(sections: &[Section]) -> Vec<Block> {
    let mut seen = BTreeMap::new();
    sections
        .iter()
        .filter(|section| section.kind == Kind::Timer || !section.text.trim().is_empty())
        .map(|section| Block {
            content: content_hash(section),
            section: section.clone(),
            id: unique_id(fingerprint(section), &mut seen),
        })
        .collect()
}

/// Visible collapsed marker, transliterated for ASCII-only terminals.
pub fn collapse_marker(ascii: bool) -> &'static str {
    if ascii { "..." } else { "…" }
}

/// One-line hint under a collapsed block. It names every way to reopen it and
/// stays plain text in ASCII and no-color modes.
pub fn collapsed_hint(ascii: bool) -> String {
    if ascii {
        "... retained details: click header / Ctrl+O focused / Ctrl+Shift+O last".into()
    } else {
        "… retained details · click header · Ctrl+O focused · Ctrl+Shift+O last".into()
    }
}
#[allow(unused_assignments)]
pub fn lines(section: &Section, width: usize, expanded: bool, colors: bool) -> Vec<Line<'static>> {
    lines_with_images(section, width, expanded, colors, None, None)
}

/// Render plain block lines with an explicit theme, so callers do not depend
/// on the process `NO_COLOR` or terminal values.
pub fn lines_with_theme(
    section: &Section,
    width: usize,
    expanded: bool,
    theme: Theme,
) -> Vec<Line<'static>> {
    lines_with_images_and_theme(section, width, expanded, theme, None, None)
}

#[allow(unused_assignments)]
pub fn lines_with_images(
    section: &Section,
    width: usize,
    expanded: bool,
    colors: bool,
    workspace: Option<&std::path::Path>,
    session_images: Option<&std::path::Path>,
) -> Vec<Line<'static>> {
    lines_with_images_and_theme(
        section,
        width,
        expanded,
        Theme::current(colors),
        workspace,
        session_images,
    )
}

/// Render block lines with an explicit theme and optional image directories.
#[allow(unused_assignments)]
pub fn lines_with_images_and_theme(
    section: &Section,
    width: usize,
    expanded: bool,
    theme: Theme,
    workspace: Option<&std::path::Path>,
    session_images: Option<&std::path::Path>,
) -> Vec<Line<'static>> {
    render_with_images_and_theme(
        section,
        width,
        expanded,
        workspace,
        session_images,
        false,
        theme,
    )
    .lines
}

#[derive(Default)]
struct RenderHeader {
    body_offset: usize,
    rows: usize,
    hidden: usize,
    diff: bool,
}

struct BlockRenderer<'a> {
    kind: Kind,
    width: usize,
    theme: Theme,
    workspace: Option<&'a std::path::Path>,
    lines: &'a mut Vec<Line<'static>>,
    links: &'a mut Vec<crate::links::RenderedLink>,
    rows: usize,
    shown: usize,
    truncated: bool,
    code: bool,
    joins: &'a mut Vec<usize>,
    table_rows: &'a mut Vec<TableRow>,
}

impl BlockRenderer<'_> {
    fn content_width(&self) -> usize {
        self.width.saturating_sub(2).max(1)
    }

    fn push(&mut self, line: Line<'static>) {
        self.lines.push(gutter_line(
            line,
            gutter_token(self.kind),
            self.theme.color(block_background(self.kind)),
            self.theme,
            self.width,
        ));
    }

    /// Push the rows of one logical line.
    fn push_wrapped(&mut self, parts: impl IntoIterator<Item = Line<'static>>) {
        for (index, part) in parts.into_iter().enumerate() {
            if index > 0 {
                self.joins.push(self.lines.len());
            }
            self.push(part);
        }
    }

    fn header(&mut self, lines: &[String], folded: bool) -> RenderHeader {
        let (label, token) = match self.kind {
            Kind::Tool => ("", Token::Mint),
            Kind::Error => ("ERROR", Token::Error),
            Kind::Skill => ("SKILL", Token::Violet),
            _ => return RenderHeader::default(),
        };
        let first = lines.first().cloned().unwrap_or_default();
        let caption = match self.kind {
            Kind::Tool | Kind::Error => tool_caption(&first),
            Kind::Skill => first.strip_prefix("SKILL ").unwrap_or(&first).to_owned(),
            _ => first,
        };
        let diff = matches!(self.kind, Kind::Tool | Kind::Error) && caption.starts_with("edit ");
        let mut wrapped = wrap_line(
            header_line(self.kind, label, token, caption, self.theme),
            self.content_width(),
        );
        let mut header = RenderHeader {
            body_offset: 1,
            rows: wrapped.len(),
            hidden: 0,
            diff,
        };
        if folded && header.rows > COLLAPSED_HEADER_ROWS {
            header.hidden = header.rows - COLLAPSED_HEADER_ROWS;
            wrapped.truncate(COLLAPSED_HEADER_ROWS);
            header.rows = COLLAPSED_HEADER_ROWS;
        }
        self.push_wrapped(wrapped);
        header
    }

    fn table(&mut self, line: &str, layout: Option<&TableLayout>) -> bool {
        let Some(layout) = layout else {
            return false;
        };
        let Some(cells) = table_cells(line) else {
            return false;
        };
        let (lines, cells) = table_lines(&cells, layout, self.theme);
        if lines.len() > 1 {
            self.table_rows.push(TableRow {
                line: self.lines.len(),
                cells,
            });
        }
        for line in lines {
            self.push(line);
        }
        self.shown = self.shown.saturating_add(1);
        self.rows = self.rows.saturating_sub(1);
        true
    }

    fn diff(&mut self, prepared: &DiffLine) {
        let mut spans = vec![Span::styled(
            prepared.prefix.clone(),
            self.theme.style(prepared.prefix_token),
        )];
        for (text, token) in &prepared.segments {
            spans.push(Span::styled(text.clone(), self.theme.style(*token)));
        }
        let wrapped = wrap_line(Line::from(spans), self.content_width());
        let count = wrapped.len();
        let take = count.min(self.rows);
        self.push_wrapped(wrapped.into_iter().take(take));
        self.rows = self.rows.saturating_sub(take);
        self.shown = self.shown.saturating_add(1);
        self.truncated |= take < count;
    }

    fn body_line(
        &mut self,
        body: &str,
        diff: bool,
        context: &mut InlineContext<'_>,
    ) -> Line<'static> {
        if self.kind == Kind::Assistant {
            return assistant_line(body, &mut self.code, self.theme, context);
        }
        // Write previews stay plain. Only edit previews receive diff colors.
        let token = plain_body_token(self.kind, diff, body);
        if self.kind == Kind::Thinking {
            inline_line(
                body,
                self.theme.style(Token::Grey),
                self.theme.style(Token::Mint),
                self.theme,
            )
        } else {
            highlight_inline(body, self.theme.style(token), self.theme.style(Token::Mint))
        }
    }

    fn plain(&mut self, line: &str, diff: bool) {
        let width = self.content_width();
        let (body, columns, clipped) = clip_to_columns(line, width, self.rows);
        self.truncated |= clipped;
        let consumed = columns.max(1).div_ceil(width).min(self.rows);
        self.rows = self.rows.saturating_sub(consumed);
        self.shown = self.shown.saturating_add(1);
        let mut context = InlineContext {
            workspace: self.workspace,
            links: Vec::new(),
        };
        let line = self.body_line(&body, diff, &mut context);
        self.links.extend(crate::links::wrapped_links(
            &line,
            &context.links,
            width,
            self.lines.len(),
        ));
        self.push_wrapped(wrap_line(line, width));
    }

    fn body(&mut self, lines: &[String], header: &RenderHeader, folded: bool) {
        let layouts = table_layouts(lines, self.theme, self.content_width());
        let diffs = if header.diff {
            diff_highlights(lines, header.body_offset)
        } else {
            vec![None; lines.len()]
        };
        for (index, line) in lines.iter().enumerate().skip(header.body_offset) {
            if self.table(line, layouts.get(index).and_then(Option::as_ref)) {
                continue;
            }
            if folded && line.trim().is_empty() {
                continue;
            }
            if self.rows == 0 {
                self.truncated = true;
                break;
            }
            if let Some(prepared) = diffs.get(index).and_then(Option::as_ref) {
                self.diff(prepared);
            } else {
                self.plain(line, header.diff);
            }
        }
    }

    fn fold_hint(&mut self, hidden_header: usize, body_total: usize, ascii: bool) {
        let hidden = hidden_header.saturating_add(body_total.saturating_sub(self.shown));
        if hidden == 0 && !self.truncated {
            return;
        }
        let count = hidden.max(usize::from(self.truncated));
        let text = fold_hint(count, ascii);
        let wrapped = wrap_line(
            Line::styled(text, self.theme.style(Token::Muted)),
            self.content_width(),
        );
        self.push_wrapped(wrapped);
    }
}

fn exec_lines(
    section: &Section,
    width: usize,
    theme: Theme,
    out: &mut Vec<Line<'static>>,
    joins: &mut Vec<usize>,
) {
    let content_width = width.saturating_sub(2).max(1);
    let gutter = gutter_token(section.kind);
    let background = theme.color(block_background(section.kind));
    // Shell output is literal text, not Markdown or a diff.
    for line in section.text.lines() {
        let line = Line::styled(
            crate::sanitize(line).replace('\t', "    "),
            theme.style(Token::Orange),
        );
        for (index, wrapped) in wrap_line(line, content_width).into_iter().enumerate() {
            if index > 0 {
                joins.push(out.len());
            }
            out.push(gutter_line(wrapped, gutter, background, theme, width));
        }
    }
}

/// Render a section and optionally request native Kitty placements for its
/// image attachments. Native previews reserve blank rows; when decoding fails
/// the portable half-block preview is used instead.
#[allow(unused_assignments, clippy::too_many_arguments)]
pub fn render_with_images(
    section: &Section,
    width: usize,
    expanded: bool,
    colors: bool,
    workspace: Option<&std::path::Path>,
    session_images: Option<&std::path::Path>,
    native: bool,
) -> RenderOutput {
    render_with_images_and_theme(
        section,
        width,
        expanded,
        workspace,
        session_images,
        native,
        Theme::current(colors),
    )
}

/// Render with an explicit theme so tests and embedded clients do not depend on
/// the process `NO_COLOR` or terminal values.
#[allow(unused_assignments, clippy::too_many_arguments)]
pub fn render_with_images_and_theme(
    section: &Section,
    width: usize,
    expanded: bool,
    workspace: Option<&std::path::Path>,
    session_images: Option<&std::path::Path>,
    native: bool,
    theme: Theme,
) -> RenderOutput {
    let ascii = theme.ascii || theme.mode == crate::theme::ColorMode::None;
    let width = width.max(1);
    let content_width = width.saturating_sub(2).max(1);
    let gutter = gutter_token(section.kind);
    let background = theme.color(block_background(section.kind));
    let mut out = Vec::new();
    let mut attachments = Vec::new();
    let mut links = Vec::new();
    let mut joins = Vec::new();
    let mut table_rows = Vec::new();
    let mut pending_images = false;
    if !section.images.is_empty() && section.kind != Kind::User {
        pending_images = push_attachments(
            &mut out,
            &mut attachments,
            section,
            workspace,
            session_images,
            content_width,
            width,
            gutter,
            background,
            theme,
            ascii,
            native,
        );
    }
    if section.kind == Kind::Exec {
        exec_lines(section, width, theme, &mut out, &mut joins);
        return RenderOutput {
            lines: out,
            attachments,
            links,
            header_rows: 0,
            pending_images,
            joins,
            table_rows,
        };
    }
    if section.kind == Kind::Timer {
        out.push(gutter_line(
            Line::styled("[request-timer]", theme.style(Token::Pink)),
            gutter,
            background,
            theme,
            width,
        ));
        out.push(gutter_line(
            Line::styled(crate::sanitize(&section.text), theme.style(Token::Violet)),
            gutter,
            background,
            theme,
            width,
        ));
        return RenderOutput {
            lines: out,
            attachments,
            links,
            header_rows: 0,
            pending_images,
            joins,
            table_rows,
        };
    }
    // History chunks arrive with trailing blank separators, and streamed tool
    // output can begin with a blank line. Those are not content: rendering them
    // as tinted rows made every block look broken into separate bars.
    let text = section.text.trim_matches(|c| c == '\n' || c == '\r');
    let all_lines = text
        .lines()
        .map(|line| {
            crate::sanitize(line)
                .replace('\t', "    ")
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>();
    let body_total = all_lines
        .iter()
        .skip(usize::from(matches!(
            section.kind,
            Kind::Tool | Kind::Error | Kind::Skill
        )))
        .filter(|line| !line.trim().is_empty())
        .count();
    let folded = !expanded && section.kind.collapsible();
    let mut renderer = BlockRenderer {
        kind: section.kind,
        width,
        theme,
        workspace,
        lines: &mut out,
        links: &mut links,
        joins: &mut joins,
        table_rows: &mut table_rows,
        rows: if folded {
            COLLAPSED_BODY_ROWS
        } else {
            usize::MAX
        },
        shown: 0,
        truncated: false,
        code: false,
    };
    let header = renderer.header(&all_lines, folded);
    renderer.body(&all_lines, &header, folded);
    if folded {
        renderer.fold_hint(header.hidden, body_total, ascii);
    }
    // User attachments sit below the prompt so the newest, bottom-anchored
    // viewport shows the image instead of clipping it above the text.
    if !section.images.is_empty() && section.kind == Kind::User {
        pending_images = push_attachments(
            &mut out,
            &mut attachments,
            section,
            workspace,
            session_images,
            content_width,
            width,
            gutter,
            background,
            theme,
            ascii,
            native,
        );
    }
    out.push(Line::raw(""));
    RenderOutput {
        lines: out,
        attachments,
        links,
        header_rows: header.rows,
        pending_images,
        joins,
        table_rows,
    }
}

/// The block header: the label and caption in the block accent. A shell
/// command and a tool's arguments render quietly after the accented prefix.
fn header_line(
    kind: Kind,
    label: &str,
    token: Token,
    caption: String,
    theme: Theme,
) -> Line<'static> {
    let tool = matches!(kind, Kind::Tool | Kind::Error);
    if !tool {
        let text = if label.is_empty() {
            caption
        } else {
            format!("{label} {caption}")
        };
        return Line::styled(text, theme.style(token).add_modifier(Modifier::BOLD));
    }
    let mut spans = Vec::new();
    if !label.is_empty() {
        spans.push(Span::styled(
            format!("{label} "),
            theme.style(token).add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(command) = caption.strip_prefix("$ ") {
        // Keep the block accent on the prompt marker, but render the command
        // itself as quiet, unbolded text. The block color and rail still
        // identify the tool.
        spans.push(Span::styled(
            "$ ",
            theme.style(token).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(command.to_owned(), theme.style(Token::Grey)));
        return Line::from(spans);
    }
    // Non-shell captions lead with the tool name in the block accent and keep
    // the path or arguments quiet, so the header does not read as one uniform
    // accent block.
    let (name, rest) = caption.split_once(' ').unwrap_or((caption.as_str(), ""));
    spans.push(Span::styled(
        name.to_owned(),
        theme.style(token).add_modifier(Modifier::BOLD),
    ));
    if !rest.is_empty() {
        spans.push(Span::styled(format!(" {rest}"), theme.style(Token::Grey)));
    }
    Line::from(spans).style(theme.style(token))
}

/// Cut `line` to the columns that `rows` wrapped rows can hold. Returns the
/// kept text, its width, and whether anything was cut.
fn clip_to_columns(line: &str, content_width: usize, rows: usize) -> (String, usize, bool) {
    let mut body = String::new();
    let mut columns = 0usize;
    let limit = content_width.saturating_mul(rows);
    for c in line.chars() {
        let next = columns.saturating_add(c.width().unwrap_or(0));
        if next > limit {
            return (body, columns, true);
        }
        columns = next;
        body.push(c);
    }
    (body, columns, false)
}

/// Write previews are plain file content: a leading `+` or `-` is text, not a
/// diff marker. Edits get diff colors in both their running and failed forms;
/// other tool and error bodies stay plain.
fn plain_body_token(kind: Kind, diff_body: bool, body: &str) -> Token {
    if diff_body && body.starts_with('+') && !body.starts_with("+++") {
        Token::Mint
    } else if diff_body && body.starts_with('-') && !body.starts_with("---") {
        Token::Error
    } else if diff_body && body.starts_with("@@") {
        Token::Cyan
    } else {
        match kind {
            Kind::Thinking => Token::Grey,
            Kind::Assistant => Token::TextBright,
            Kind::Command => Token::Bg,
            Kind::Job => Token::Warning,
            _ => Token::Text,
        }
    }
}

/// The line that tells how much of a folded block is hidden.
fn fold_hint(count: usize, ascii: bool) -> String {
    match (count == 1, ascii) {
        (true, true) => "... (1 more line, ctrl+o to expand)".to_string(),
        (true, false) => "… (1 more line, Ctrl+O to expand)".to_string(),
        (false, true) => format!("... ({count} more lines, ctrl+o to expand)"),
        (false, false) => format!("… ({count} more lines, Ctrl+O to expand)"),
    }
}

#[allow(clippy::too_many_arguments)]
fn push_attachment_preview(
    out: &mut Vec<Line<'static>>,
    attachments: &mut Vec<NativeAttachment>,
    label: &str,
    workspace: Option<&std::path::Path>,
    session_images: Option<&std::path::Path>,
    content_width: usize,
    width: usize,
    gutter: Token,
    background: ratatui::style::Color,
    theme: Theme,
    ascii: bool,
    native: bool,
) -> bool {
    use crate::attachment_preview::Deferred;
    // A narrow transcript gets the label only; a thumbnail costs at least
    // eight columns to stay legible.
    if content_width < 12 {
        return false;
    }
    let session_label = label.starts_with(crate::attachment_preview::SESSION_PREFIX);
    if workspace.is_none() && !session_label {
        return false;
    }
    let columns = content_width.min(96);
    let workspace = workspace.unwrap_or_else(|| std::path::Path::new(""));
    let reserve = |out: &mut Vec<Line<'static>>, columns: usize, rows: usize| {
        for _ in 0..rows {
            out.push(gutter_line(
                Line::raw(" ".repeat(columns)),
                gutter,
                background,
                theme,
                width,
            ));
        }
    };
    if native {
        let preview = crate::attachment_preview::native_or_defer(
            workspace,
            session_images,
            label,
            columns,
            ATTACHMENT_PREVIEW_ROWS,
        );
        let preview = match preview {
            Deferred::Ready(preview) => preview,
            Deferred::Pending { columns, rows } => {
                reserve(out, columns, rows);
                return true;
            }
        };
        if let Some(preview) = preview {
            let start_line = out.len();
            // Reserve the placement's cells. The image is drawn over the
            // content after the two-column gutter.
            reserve(out, preview.columns, preview.rows);
            attachments.push(NativeAttachment {
                line: start_line,
                key: format!("{label}:{}x{}", preview.width, preview.height),
                columns: preview.columns as u16,
                rows: preview.rows as u16,
                width: preview.width,
                height: preview.height,
                rgba: preview.rgba,
            });
            return false;
        }
    }
    if ascii {
        return false;
    }
    let preview = crate::attachment_preview::preview_or_defer(
        workspace,
        session_images,
        label,
        columns,
        ATTACHMENT_PREVIEW_ROWS,
        background,
    );
    match preview {
        Deferred::Ready(Some(preview)) => {
            for line in preview.lines {
                out.push(gutter_line(line, gutter, background, theme, width));
            }
            false
        }
        Deferred::Ready(None) => false,
        Deferred::Pending { columns, rows } => {
            reserve(out, columns, rows);
            true
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_attachments(
    out: &mut Vec<Line<'static>>,
    attachments: &mut Vec<NativeAttachment>,
    section: &Section,
    workspace: Option<&std::path::Path>,
    session_images: Option<&std::path::Path>,
    content_width: usize,
    width: usize,
    gutter: Token,
    background: ratatui::style::Color,
    theme: Theme,
    ascii: bool,
    native: bool,
) -> bool {
    let mut pending = false;
    for (index, label) in section
        .images
        .iter()
        .take(crate::commands::MAX_ATTACHMENTS)
        .enumerate()
    {
        let name = std::path::Path::new(label)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(label);
        pending |= push_attachment_preview(
            out,
            attachments,
            label,
            workspace,
            session_images,
            content_width,
            width,
            gutter,
            background,
            theme,
            ascii,
            native,
        );
        let caption = format!("[Image {}] {name}", index + 1);
        out.push(gutter_line(
            Line::styled(caption, theme.style(Token::Muted)),
            gutter,
            background,
            theme,
            width,
        ));
    }
    pending
}

/// Tool titles drop the replay label and the status suffix; the block's role
/// and color already carry both. Shell calls read like pig's `$ command`.
fn tool_caption(first: &str) -> String {
    let title = first
        .strip_prefix("TOOL ")
        .or_else(|| first.strip_prefix("ERROR "))
        .unwrap_or(first);
    let title = [" · running", " · completed", " · failed"]
        .iter()
        .find_map(|suffix| title.strip_suffix(suffix))
        .unwrap_or(title);
    if let Some(command) = title.strip_prefix("bash $ ") {
        format!("$ {command}")
    } else {
        title.to_owned()
    }
}

pub(crate) fn block_background(kind: Kind) -> Token {
    match kind {
        Kind::User => Token::UserBlock,
        Kind::Assistant => Token::Bg,
        Kind::Tool | Kind::Exec => Token::ToolBlock,
        Kind::Error => Token::ErrorBlock,
        Kind::Skill => Token::SkillBlock,
        Kind::Thinking => Token::Bg,
        Kind::Timer => Token::TimerBlock,
        Kind::Notice => Token::Surface,
        Kind::Command => Token::Blue,
        Kind::Job => Token::Warning,
    }
}

fn gutter_token(kind: Kind) -> Token {
    use crate::theme::Token;
    match kind {
        Kind::User | Kind::Exec => Token::Orange,
        Kind::Assistant => Token::Bg,
        Kind::Tool => Token::Mint,
        Kind::Error => Token::Error,
        Kind::Skill => Token::Violet,
        Kind::Thinking => Token::Bg,
        Kind::Timer => Token::Pink,
        Kind::Notice => Token::Muted,
        Kind::Command => Token::Cyan,
        Kind::Job => Token::Warning,
    }
}

/// The colored one-cell gutter plus the line's own background. The remaining
/// cells of the block are painted by the transcript renderer. Padding each line
/// to the full width made Ratatui's word wrapper emit an extra blank row for
/// every empty line, which turned paragraph breaks into large gaps.
fn gutter_line(
    line: Line<'static>,
    token: Token,
    background: ratatui::style::Color,
    theme: Theme,
    _width: usize,
) -> Line<'static> {
    let bar = if theme.ascii || theme.mode == crate::theme::ColorMode::None {
        Span::styled("|", theme.style(token).bg(background))
    } else {
        // A full-block glyph, not a background-colored space: Ratatui's word
        // wrapper turns a whitespace-only span into an extra blank row.
        Span::styled("█", Style::default().fg(theme.color(token)).bg(background))
    };
    let mut spans = vec![bar, Span::styled(" ", Style::default().bg(background))];
    spans.extend(line.spans);
    Line::from(spans).style(line.style.bg(background))
}

#[cfg(test)]
mod block_tests {
    use super::*;

    #[test]
    fn tables_stop_at_the_column_cap() {
        let allowed = format!("|{}|", vec!["x"; MAX_TABLE_COLUMNS].join("|"));
        assert_eq!(
            table_cells(&allowed)
                .expect("32 columns stay a table")
                .len(),
            MAX_TABLE_COLUMNS
        );
        let too_wide = format!("|{}|", vec!["x"; MAX_TABLE_COLUMNS + 1].join("|"));
        assert!(table_cells(&too_wide).is_none(), "wider rows stay text");
    }

    #[test]
    fn width_shrinking_keeps_the_widest_columns_fair() {
        let mut widths = vec![10, 9];
        shrink_widths(&mut widths, 10);
        assert_eq!(widths, vec![5, 5]);
        let mut widths = vec![100, 1];
        shrink_widths(&mut widths, 50);
        assert_eq!(widths.iter().sum::<usize>(), 50);
        assert_eq!(widths, vec![49, 1]);
    }

    #[test]
    fn block_overrides_toggle_and_clear() {
        let mut blocks = Blocks::default();
        assert!(!blocks.expanded("tool-1", false));
        assert!(blocks.toggle("tool-1", false));
        assert!(blocks.expanded("tool-1", false));
        assert!(!blocks.toggle("tool-1", false));
        assert_eq!(blocks.overrides(), 1);
        blocks.clear_overrides();
        assert_eq!(blocks.overrides(), 0);
        assert!(!blocks.expanded("tool-1", false));
    }

    #[test]
    fn block_hits_resolve_and_toggle() {
        let blocks = Blocks::default();
        blocks.set_hits(vec![BlockHit {
            id: "tool-1".into(),
            rect: Rect::new(2, 5, 10, 1),
            expanded: false,
        }]);
        assert_eq!(blocks.hit_at(3, 5).unwrap().id, "tool-1");
        assert!(blocks.hit_at(12, 5).is_none());
        let mut blocks = blocks;
        assert_eq!(blocks.toggle_at(3, 5, false), Some(true));
        assert!(blocks.expanded("tool-1", false));
    }

    #[test]
    fn block_identities_are_stable_and_bounded() {
        let sections = vec![
            Section {
                kind: Kind::Tool,
                text: "TOOL run\noutput".into(),
                images: Vec::new(),
            },
            Section {
                kind: Kind::Assistant,
                text: "answer".into(),
                images: Vec::new(),
            },
        ];
        let first = blocks(&sections);
        let second = blocks(&sections);
        assert_eq!(first.len(), 2);
        assert_eq!(
            first.iter().map(|block| &block.id).collect::<Vec<_>>(),
            second.iter().map(|block| &block.id).collect::<Vec<_>>()
        );
        assert_ne!(first[0].id, first[1].id);
    }

    #[test]
    fn collapse_markers_have_ascii_fallbacks() {
        assert_eq!(collapse_marker(false), "…");
        assert_eq!(collapse_marker(true), "...");
        assert!(collapsed_hint(false).contains("Ctrl+Shift+O"));
        assert!(collapsed_hint(true).contains("click"));
    }
}

#[cfg(test)]
mod inline_tests {
    use super::*;

    #[test]
    fn unmatched_openers_render_one_literal_span_each() {
        let theme = Theme::current(false);
        let line = inline_line(&"[".repeat(64), Style::default(), Style::default(), theme);
        assert_eq!(line.spans.len(), 64);
        assert!(line.spans.iter().all(|span| span.content.as_ref() == "["));
    }

    #[test]
    fn matched_delimiters_still_style_their_content() {
        let theme = Theme::current(false);
        let line = inline_line(
            "plain **bold** *italic* `code` [label](https://example.test/a)",
            Style::default(),
            Style::default(),
            theme,
        );
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(
            text,
            "plain bold italic code label (https://example.test/a)"
        );
        assert!(
            line.spans
                .iter()
                .any(|span| span.style.add_modifier.contains(Modifier::BOLD))
        );
        assert!(
            line.spans
                .iter()
                .any(|span| span.style.add_modifier.contains(Modifier::ITALIC))
        );
    }
}
