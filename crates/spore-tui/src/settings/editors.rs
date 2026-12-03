//! Inline value editors and their drawing helpers.
//!
//! The editor holds draft text only. It never reads or stores credential
//! values, and every rendered line is sanitized.

use crate::Editor;
use crate::sanitize;
use crate::settings::Window;
use crate::theme::{Theme, Token};
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Value line for the inline editor. The returned column is relative to the
/// panel's inner area and points at the cursor cell.
fn editor_value_line(
    text: &str,
    before_cursor: &str,
    theme: Theme,
    width: u16,
) -> (Line<'static>, u16) {
    const LABEL: &str = "Value: ";
    let available = usize::from(width).saturating_sub(LABEL.width());
    if available == 0 {
        return (Line::default(), 0);
    }
    let characters = text.chars().collect::<Vec<_>>();
    let cursor = before_cursor.chars().count().min(characters.len());
    let mut start = 0;
    // Keep the cursor on screen by dropping leading characters when the value
    // is wider than the panel.
    while start < cursor {
        let used = characters[start..cursor]
            .iter()
            .map(|c| UnicodeWidthChar::width(*c).unwrap_or(0))
            .sum::<usize>();
        if used < available {
            break;
        }
        start += 1;
    }
    let before_width = characters[start..cursor]
        .iter()
        .map(|c| UnicodeWidthChar::width(*c).unwrap_or(0))
        .sum::<usize>();
    let mut cursor_char = characters
        .get(cursor)
        .copied()
        .filter(|c| !c.is_control())
        .unwrap_or(' ');
    let mut cursor_width = UnicodeWidthChar::width(cursor_char).unwrap_or(0).max(1);
    if before_width + cursor_width > available {
        cursor_char = ' ';
        cursor_width = 1;
    }
    let mut after = String::new();
    let mut used = before_width + cursor_width;
    for &character in characters.iter().skip(cursor + 1) {
        let width = UnicodeWidthChar::width(character).unwrap_or(0);
        if used + width > available {
            break;
        }
        if !character.is_control() {
            after.push(character);
        }
        used += width;
    }
    let before = characters[start..cursor]
        .iter()
        .filter(|c| !c.is_control())
        .collect::<String>();
    let line = Line::from(vec![
        Span::styled(LABEL, theme.style(Token::Muted)),
        Span::styled(before, theme.style(Token::TextBright)),
        Span::styled(cursor_char.to_string(), theme.selected()),
        Span::styled(after, theme.style(Token::TextBright)),
    ]);
    (
        line,
        u16::try_from(LABEL.width() + before_width).unwrap_or(u16::MAX),
    )
}

fn draw_path_suggestions(frame: &mut Frame, window: &Window, theme: Theme, area: Rect) {
    let total = window.path_suggestions.len();
    if total == 0 || area.width == 0 || area.height == 0 {
        return;
    }
    let visible = usize::from(area.height).min(3).min(total);
    let active = window.path_suggestion % total;
    // Keep the active suggestion visible when there are more than three.
    let start = active
        .saturating_sub(visible.saturating_sub(1))
        .min(total - visible);
    for slot in 0..visible {
        let index = start + slot;
        let path = sanitize(&window.path_suggestions[index]);
        let count = format!("  {}/{}", index + 1, total);
        let line = if index == active {
            Line::from(vec![
                Span::styled(format!("{} ", theme.marker()), theme.selected()),
                Span::styled(path, theme.selected()),
                Span::styled(count, theme.style(Token::Muted)),
            ])
        } else {
            Line::from(Span::styled(
                format!("  {path}{count}"),
                theme.style(Token::Muted),
            ))
        };
        frame.render_widget(
            Paragraph::new(line),
            Rect::new(area.x, area.y + slot as u16, area.width, 1),
        );
    }
}

pub(super) fn draw_editor(
    frame: &mut Frame,
    window: &Window,
    theme: Theme,
    area: Rect,
    key: &str,
    editor: &Editor,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .title(Line::from(Span::styled(
            format!(" Edit {} ", spore_protocol::settings::title(key)),
            theme.accent(),
        )))
        .border_style(theme.accent());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let (value, cursor_column) =
        editor_value_line(&editor.text(), &editor.before_cursor(), theme, inner.width);
    frame.render_widget(
        Paragraph::new(value),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    frame.set_cursor_position((
        inner
            .x
            .saturating_add(cursor_column)
            .min(inner.right().saturating_sub(1)),
        inner.y,
    ));
    if inner.height < 2 {
        return;
    }
    let hint = if key == "read_only_roots" {
        "Tab next · comma-separated · Enter save · Esc cancel"
    } else {
        "Enter save · Esc cancel"
    };
    frame.render_widget(
        Paragraph::new(hint).style(theme.style(Token::Muted)),
        Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1),
    );
    if !window.message.is_empty() && inner.height > 2 {
        frame.render_widget(
            Paragraph::new(sanitize(&window.message))
                .style(theme.style(Token::Warning))
                .wrap(Wrap { trim: false }),
            Rect::new(
                inner.x,
                inner.y + 1,
                inner.width,
                inner.height.saturating_sub(2),
            ),
        );
    } else if key == "read_only_roots" && inner.height > 2 {
        draw_path_suggestions(
            frame,
            window,
            theme,
            Rect::new(
                inner.x,
                inner.y + 1,
                inner.width,
                inner.height.saturating_sub(2),
            ),
        );
    }
}
