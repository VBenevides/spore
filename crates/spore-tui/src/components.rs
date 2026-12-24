//! Shared panel, picker, form, and notification rendering.
use crate::{
    ClientState, Editor,
    commands::{Interaction, LoginAction, LoginHit, Mode, Picker, PickerKind, RailFocus},
    sanitize,
    theme::{self, Theme, Token},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};

/// Find the click action represented by one public login instruction line.
pub fn login_action_for_instruction(line: &str) -> Option<LoginAction> {
    let line = line.trim();
    if let Some(url) = line.strip_prefix("Open: ") {
        return url.starts_with("https://").then_some(LoginAction::Open);
    }
    if let Some(code) = line.strip_prefix("Code: ") {
        return (!code.is_empty()).then_some(LoginAction::CopyCode);
    }
    line.starts_with("https://").then_some(LoginAction::Open)
}

fn wrap_instruction(
    text: &str,
    action: Option<LoginAction>,
    width: usize,
    rows: &mut Vec<(String, Option<LoginAction>)>,
) {
    let mut current = String::new();
    let mut used = 0usize;
    for character in text.chars() {
        if character == '\n' {
            rows.push((std::mem::take(&mut current), action));
            used = 0;
            continue;
        }
        let character_width = unicode_width::UnicodeWidthChar::width(character)
            .unwrap_or(0)
            .min(width);
        if used > 0 && used.saturating_add(character_width) > width {
            rows.push((std::mem::take(&mut current), action));
            used = 0;
        }
        current.push(character);
        used = used.saturating_add(character_width);
        if used >= width {
            rows.push((std::mem::take(&mut current), action));
            used = 0;
        }
    }
    if !current.is_empty() || (text.is_empty() && rows.is_empty()) {
        rows.push((current, action));
    }
}

pub fn login_instruction_rows(
    instructions: &[String],
    width: u16,
) -> Vec<(String, Option<LoginAction>)> {
    let width = usize::from(width.max(1));
    let mut rows = Vec::new();
    for instruction in instructions {
        let text = sanitize(instruction);
        let action = login_action_for_instruction(instruction);
        wrap_instruction(&text, action, width, &mut rows);
    }
    rows
}

pub fn login_instruction_lines(
    instructions: &[String],
    width: u16,
    theme: Theme,
) -> Vec<Line<'static>> {
    let mut rows = login_instruction_rows(instructions, width);
    let has_action = rows.iter().any(|(_, action)| action.is_some());
    if has_action {
        let hint = "Click URL/O to open · Click code/X to copy · Ctrl+O open · Ctrl+X copy";
        for (line, _) in login_instruction_rows(&[hint.to_owned()], width) {
            rows.push((line, None));
        }
    }
    rows.into_iter()
        .map(|(line, action)| {
            if action.is_some() {
                Line::styled(line, theme.style(Token::Cyan))
            } else {
                Line::from(line)
            }
        })
        .collect()
}

/// Register one full-width row per manually wrapped visual line of URL/code
/// guidance. Rendering uses the same wrapper, so the drawn text and pointer
/// map stay in lockstep even for long authorization URLs.
pub fn login_instruction_hits(area: Rect, instructions: &[String]) -> Vec<LoginHit> {
    if area.width == 0 || area.height == 0 {
        return Vec::new();
    }
    let rows = login_instruction_rows(instructions, area.width);
    let mut hits = Vec::new();
    for (offset, (_, action)) in rows.into_iter().enumerate() {
        let Some(action) = action else {
            continue;
        };
        let Some(offset) = u16::try_from(offset).ok() else {
            break;
        };
        if offset >= area.height {
            break;
        }
        hits.push(LoginHit {
            rect: Rect::new(area.x, area.y.saturating_add(offset), area.width, 1),
            action,
        });
    }
    hits
}

/// Register the visible `O open` / `X copy` labels as pointer targets.
pub fn login_hint_hits(area: Rect, hint: &str) -> Vec<LoginHit> {
    let mut hits = Vec::new();
    for (label, action) in [
        ("O open", LoginAction::Open),
        ("X copy", LoginAction::CopyCode),
    ] {
        let Some(offset) = hint.find(label) else {
            continue;
        };
        let offset = u16::try_from(offset).unwrap_or(u16::MAX);
        if offset >= area.width {
            continue;
        }
        let width = u16::try_from(label.len())
            .unwrap_or(u16::MAX)
            .min(area.width.saturating_sub(offset));
        if width > 0 {
            hits.push(LoginHit {
                rect: Rect::new(area.x.saturating_add(offset), area.y, width, 1),
                action,
            });
        }
    }
    hits
}

/// Wrap composer text to `width` display columns the way the composer draws
/// it: at word boundaries and hard-splitting a single word wider than `width`.
/// Tabs expand to four-column stops for display only. The editor keeps the bytes.
pub fn wrap_lines(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    for line in text.split('\n') {
        wrap_logical_line(&expand_tabs(line), width, &mut rows);
    }
    rows
}

fn expand_tabs(text: &str) -> String {
    let mut expanded = String::with_capacity(text.len());
    let mut column = 0usize;
    for character in text.chars() {
        if character == '\t' {
            let spaces = 4 - column % 4;
            expanded.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
        } else {
            expanded.push(character);
            column += unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
        }
    }
    expanded
}

fn wrap_logical_line(line: &str, width: usize, rows: &mut Vec<String>) {
    let mut current = String::new();
    let mut used = 0usize;
    for chunk in line.split_inclusive(' ') {
        // Measure a token once. Never rescan the whole remaining suffix per row.
        let chunk_width = display_width(chunk);
        if chunk_width <= width.saturating_sub(used) {
            current.push_str(chunk);
            used += chunk_width;
            continue;
        }
        if used > 0 {
            rows.push(std::mem::take(&mut current));
            used = 0;
        }
        if chunk_width <= width {
            current.push_str(chunk);
            used = chunk_width;
            continue;
        }
        let token = Line::raw(chunk);
        for grapheme in token.styled_graphemes(ratatui::style::Style::default()) {
            let cells = display_width(grapheme.symbol);
            if used.saturating_add(cells) > width && !current.is_empty() {
                rows.push(std::mem::take(&mut current));
                used = 0;
            }
            current.push_str(grapheme.symbol);
            used = used.saturating_add(cells);
        }
    }
    rows.push(current);
}

fn display_width(text: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(text)
}

/// Screen position of the caret at the end of `text` for a composer `width`
/// display columns wide. When the last line exactly fills the width the caret
/// moves to the start of the following row, so it never sits on the last glyph.
pub fn caret_position(text: &str, width: usize) -> (usize, usize) {
    let width = width.max(1);
    let rows = wrap_lines(text, width);
    let last = rows.len().saturating_sub(1);
    let last_width = rows.last().map_or(0, |row| display_width(row));
    if last_width >= width {
        (last.saturating_add(1), 0)
    } else {
        (last, last_width)
    }
}

pub fn panel(frame: &mut Frame, rect: Rect, title: &str, theme: Theme, border: Token) -> Rect {
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .title(format!(" {} ", sanitize(title)))
        .title_style(theme.style(border).add_modifier(Modifier::BOLD))
        .borders(Borders::ALL)
        .style(theme.surface())
        .border_style(theme.style(border));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    inner
}
pub fn picker_mouse_index(
    screen: Rect,
    selected: usize,
    visible_len: usize,
    row: u16,
) -> Option<usize> {
    if screen.width == 0 || screen.height == 0 || visible_len == 0 {
        return None;
    }
    let panel = theme::panel_below(screen, 22, theme::MODAL_RESERVED_TOP);
    let inner = Rect::new(
        panel.x.saturating_add(1),
        panel.y.saturating_add(1),
        panel.width.saturating_sub(2),
        panel.height.saturating_sub(2),
    );
    if inner.width == 0 || inner.height == 0 {
        return None;
    }
    let rows0_height = inner.height.saturating_sub(5);
    if rows0_height == 0 {
        return None;
    }
    let capacity = usize::from(rows0_height.saturating_sub(1).max(1));
    let selected = selected.min(visible_len.saturating_sub(1));
    let start = selected.saturating_sub(capacity - 1);
    let first = inner.y.saturating_add(1);
    let offset = usize::from(row.checked_sub(first)?);
    if offset >= capacity {
        return None;
    }
    let index = start + offset;
    (index < visible_len).then_some(index)
}
pub fn picker_rows(picker: &Picker, capacity: usize, theme: Theme) -> Vec<Line<'static>> {
    picker_rows_with(picker, capacity, theme, true)
}

/// Picker rows. `header` false skips the "n/m | title" line, for a caller that
/// already draws a title or a tab bar.
pub fn picker_rows_with(
    picker: &Picker,
    capacity: usize,
    theme: Theme,
    header: bool,
) -> Vec<Line<'static>> {
    let visible = picker.visible();
    let selected = picker.selected.min(visible.len().saturating_sub(1));
    let mut rows = if header {
        vec![Line::styled(
            format!(
                "{}/{} | {}",
                if visible.is_empty() { 0 } else { selected + 1 },
                visible.len(),
                sanitize(&picker.title)
            ),
            theme.style(Token::Cyan),
        )]
    } else {
        Vec::new()
    };
    if visible.is_empty() {
        rows.push(Line::from("No matching entries"));
        return rows;
    }
    let count = if header {
        capacity.saturating_sub(1).max(1)
    } else {
        capacity.max(1)
    };
    let start = selected.saturating_sub(count - 1);
    for (index, item) in visible.iter().enumerate().skip(start).take(count) {
        let chosen = index == selected;
        let entry = &picker.items[*item];
        // Only a model that the workspace catalog holds has a delete action.
        let saved = picker.kind == PickerKind::Models
            && entry.model.as_ref().is_some_and(|meta| meta.catalog);
        let marker = if saved { " · saved" } else { "" };
        rows.push(Line::styled(
            format!(
                "{} {}{marker}",
                if chosen { theme.marker() } else { " " },
                sanitize(&entry.label)
            ),
            if chosen {
                theme.selected()
            } else {
                theme.style(Token::Text)
            },
        ));
    }
    rows
}
pub fn notification(text: &str, theme: Theme) -> Paragraph<'static> {
    Paragraph::new(Line::from(vec![
        Span::styled("[notice] ", theme.style(Token::Cyan)),
        Span::raw(sanitize(text)),
    ]))
    .wrap(Wrap { trim: false })
}
/// Most argument rows the approval modal shows before it clips.
const APPROVAL_ARGUMENT_ROWS: usize = 6;

fn approval_argument_rows(arguments: &serde_json::Value, width: usize) -> Vec<String> {
    let Some(fields) = arguments.as_object() else {
        return vec!["No named arguments".into()];
    };
    let mut keys: Vec<_> = fields.keys().collect();
    keys.sort_by_key(|key| {
        (
            match key.as_str() {
                "command" => 0,
                "path" => 1,
                _ => 2,
            },
            *key,
        )
    });
    keys.into_iter()
        .flat_map(|key| {
            let value = &fields[key];
            let lower = key.to_ascii_lowercase();
            let display = if [
                "password",
                "token",
                "secret",
                "api_key",
                "authorization",
                "credential",
            ]
            .iter()
            .any(|word| lower.contains(word))
            {
                "[redacted]".into()
            } else if matches!(key.as_str(), "content" | "old_text" | "new_text") {
                format!("{} bytes", value.as_str().map_or(0, str::len))
            } else if let Some(text) = value.as_str() {
                sanitize(text)
            } else if value.is_object() || value.is_array() {
                "[structured value]".into()
            } else {
                value.to_string()
            };
            wrap_lines(&format!("{}: {display}", sanitize(key)), width)
        })
        .collect()
}

/// Centered rectangle of the approval modal. The height follows the wrapped
/// arguments, and the choice rows always sit at the bottom.
pub fn approval_modal_rect(screen: Rect, request: &spore_protocol::ApprovalRequest) -> Rect {
    let width = theme::modal_width(screen.width).min(90).min(screen.width);
    let inner = usize::from(width.saturating_sub(4).max(1));
    let argument_rows = approval_argument_rows(&request.arguments, inner)
        .len()
        .clamp(1, APPROVAL_ARGUMENT_ROWS);
    // Borders, tool row, label row, arguments, gap, three choices, hint.
    let rows = u16::try_from(argument_rows).unwrap_or(1).saturating_add(9);
    let height = rows.min(screen.height);
    Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + (screen.height - height) / 2,
        width,
        height,
    )
}

/// Draws the approval modal and returns its rectangle for click hit-testing.
pub fn draw_approval(
    frame: &mut Frame,
    request: &spore_protocol::ApprovalRequest,
    cursor: usize,
    theme: Theme,
) -> Rect {
    let rect = approval_modal_rect(frame.area(), request);
    let inner = panel(frame, rect, "Approval required", theme, Token::Cyan);
    if inner.width == 0 || inner.height == 0 {
        return rect;
    }
    let width = usize::from(inner.width);
    let text = theme.style(Token::Text);
    let muted = theme.style(Token::Muted);
    let mut lines = vec![Line::from(vec![
        Span::styled("Tool  ", muted),
        Span::styled(
            ellipsize(&request.name, width.saturating_sub(6), theme.ascii),
            text,
        ),
    ])];
    lines.push(Line::styled("Arguments", muted));
    let mut rows = approval_argument_rows(&request.arguments, width);
    let budget = APPROVAL_ARGUMENT_ROWS.min(usize::from(inner.height.saturating_sub(7)));
    if rows.len() > budget {
        let shown = budget.saturating_sub(1);
        let hidden = rows.len() - shown;
        rows.truncate(shown);
        if budget > 0 {
            rows.push(ellipsize(
                &format!("… {hidden} rows hidden"),
                width,
                theme.ascii,
            ));
        }
    }
    lines.extend(rows.into_iter().map(|row| Line::styled(row, text)));
    frame.render_widget(Paragraph::new(lines), inner);
    for (index, label) in crate::APPROVAL_CHOICES.iter().enumerate() {
        let Some(row) = approval_choice_rect(rect, index) else {
            continue;
        };
        let chosen = index == cursor;
        let marker = if chosen { theme.marker() } else { " " };
        let line = Line::styled(
            ellipsize(&format!("{marker} {label}"), width, theme.ascii),
            if chosen { theme.selected() } else { text },
        );
        frame.render_widget(Paragraph::new(line), row);
    }
    let hint = Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1);
    frame.render_widget(
        Paragraph::new(ellipsize(
            "Up/Down choose | Enter confirm | Esc deny",
            width,
            theme.ascii,
        ))
        .style(muted),
        hint,
    );
    rect
}

/// One-row rectangle of a choice inside the approval modal `rect`. The three
/// choices sit directly above the hint row at the bottom of the modal.
pub fn approval_choice_rect(rect: Rect, index: usize) -> Option<Rect> {
    let count = crate::APPROVAL_CHOICES.len();
    if index >= count || rect.width < 3 || rect.height < 6 {
        return None;
    }
    let inner_bottom = rect.bottom().saturating_sub(1);
    let y = inner_bottom.checked_sub(u16::try_from(count + 1 - index).ok()?)?;
    Some(Rect::new(
        rect.x.saturating_add(1),
        y,
        rect.width.saturating_sub(2),
        1,
    ))
}

/// Maps a click to the choice row under the pointer inside the modal `rect`.
pub fn approval_choice_at(rect: Rect, column: u16, row: u16) -> Option<usize> {
    (0..crate::APPROVAL_CHOICES.len()).find(|index| {
        approval_choice_rect(rect, *index)
            .is_some_and(|choice| column >= choice.x && column < choice.right() && row == choice.y)
    })
}
/// Clip display text to a cell budget with an ellipsis. The returned string is
/// never wider than `width`, including ASCII mode and one-cell panes.
pub(crate) fn ellipsize(text: &str, width: usize, ascii: bool) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let width = width.max(1);
    let text = sanitize(text);
    if text.width() <= width {
        return text;
    }
    let ellipsis = if width == 1 {
        if ascii { "." } else { "…" }
    } else if ascii {
        "..."
    } else {
        "…"
    };
    let budget = width.saturating_sub(ellipsis.width());
    let mut clipped = String::new();
    let mut used = 0usize;
    for character in text.chars() {
        let character_width = character.width().unwrap_or(0);
        if used.saturating_add(character_width) > budget {
            break;
        }
        clipped.push(character);
        used = used.saturating_add(character_width);
    }
    clipped.push_str(ellipsis);
    clipped
}

fn current_marker(theme: Theme) -> &'static str {
    if theme.ascii { "*" } else { "●" }
}

fn rail_lines(picker: &Picker, capacity: usize, width: usize, theme: Theme) -> Vec<Line<'static>> {
    let rows = picker.rail_rows();
    if rows.is_empty() || capacity == 0 || width == 0 {
        return Vec::new();
    }
    let selected = picker.rail.selected.min(rows.len() - 1);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut selected_line = 0;
    let mut section = None;
    for (index, row) in rows.iter().enumerate() {
        if row.section != section {
            section = row.section;
            if let Some(name) = section {
                lines.push(Line::styled(
                    ellipsize(&format!("{name}:"), width, theme.ascii),
                    theme.style(Token::Muted),
                ));
            }
        }
        let chosen = index == selected;
        if chosen {
            selected_line = lines.len();
        }
        lines.push(provider_row_line(
            row,
            chosen && picker.focus == RailFocus::Providers,
            width,
            theme,
        ));
    }
    let start = selected_line.saturating_sub(capacity.max(1) - 1);
    lines.into_iter().skip(start).take(capacity).collect()
}

fn provider_row_line(
    row: &crate::commands::ProviderRow,
    focused: bool,
    width: usize,
    theme: Theme,
) -> Line<'static> {
    let marker = if focused { theme.marker() } else { " " };
    let current = if row.current {
        current_marker(theme)
    } else {
        " "
    };
    let text = ellipsize(
        &format!(
            "{marker}{current} {} ({}){}",
            row.label,
            row.count,
            if row.active { " [A]" } else { "" }
        ),
        width,
        theme.ascii,
    );
    let style = if focused {
        theme.selected()
    } else if row.current {
        theme.style(Token::Cyan)
    } else {
        theme.style(Token::Text)
    };
    Line::styled(text, style)
}

fn model_lines(
    picker: &Picker,
    capacity: usize,
    width: usize,
    theme: Theme,
    searching: bool,
) -> Vec<Line<'static>> {
    let visible = picker.visible();
    if capacity == 0 || width == 0 {
        return Vec::new();
    }
    if visible.is_empty() {
        return vec![Line::styled(
            ellipsize("No matching entries", width, theme.ascii),
            theme.style(Token::Muted),
        )];
    }
    let selected = picker.selected.min(visible.len() - 1);
    let count = capacity.max(1);
    let start = selected.saturating_sub(count - 1);
    visible
        .iter()
        .enumerate()
        .skip(start)
        .take(count)
        .map(|(index, item)| {
            let choice = &picker.items[*item];
            model_row_line(
                choice,
                index == selected && picker.focus == RailFocus::Models,
                searching,
                width,
                theme,
            )
        })
        .collect()
}

fn model_row_line(
    choice: &crate::commands::Choice,
    focused: bool,
    searching: bool,
    width: usize,
    theme: Theme,
) -> Line<'static> {
    let marker = if focused { theme.marker() } else { " " };
    let current = if choice.model.as_ref().is_some_and(|model| model.current) {
        current_marker(theme)
    } else {
        " "
    };
    let label = if searching {
        match &choice.model {
            Some(model) => format!("{} · {}", model.provider, choice.label),
            None => choice.label.clone(),
        }
    } else {
        choice.label.clone()
    };
    let detail = choice
        .model
        .as_ref()
        .map(|model| model.detail())
        .unwrap_or_default();
    let text = if detail.is_empty() {
        format!("{marker}{current} {label}")
    } else {
        format!("{marker}{current} {label} · {detail}")
    };
    let style = if focused {
        theme.selected()
    } else {
        theme.style(Token::Text)
    };
    Line::styled(ellipsize(&text, width, theme.ascii), style)
}

/// Two-pane model picker: provider rail on the left, models on the right.
/// Search hides the rail, spans every provider, and prefixes each row with its
/// provider so the flat result list is unambiguous.
fn draw_model_picker(frame: &mut Frame, area: Rect, picker: &Picker, theme: Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let searching = picker.is_searching_all();
    let visible = picker.visible();
    let selected = if visible.is_empty() {
        0
    } else {
        picker.selected.min(visible.len() - 1) + 1
    };
    let rail = picker.rail_rows();
    let header = if searching {
        format!(
            "{selected}/{} · {} results · all providers",
            visible.len(),
            visible.len()
        )
    } else {
        let provider = rail
            .get(picker.rail.selected)
            .map(|row| row.label.as_str())
            .unwrap_or("All");
        format!(
            "{selected}/{} · {} models · {provider}",
            visible.len(),
            visible.len()
        )
    };
    let header = Line::styled(
        ellipsize(&header, usize::from(area.width), theme.ascii),
        theme.style(Token::Cyan),
    );
    frame.render_widget(
        Paragraph::new(header),
        Rect {
            height: 1.min(area.height),
            ..area
        },
    );
    if area.height < 2 {
        return;
    }
    let body = Rect {
        y: area.y.saturating_add(1),
        height: area.height.saturating_sub(1),
        ..area
    };
    if searching {
        frame.render_widget(
            Paragraph::new(model_lines(
                picker,
                usize::from(body.height),
                usize::from(body.width),
                theme,
                true,
            )),
            body,
        );
        return;
    }
    let rail_width = (body.width / 4)
        .clamp(10, 28)
        .min(body.width.saturating_sub(10))
        .max(1);
    let panes = Layout::horizontal([
        Constraint::Length(rail_width),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .split(body);
    frame.render_widget(
        Paragraph::new(rail_lines(
            picker,
            usize::from(panes[0].height),
            usize::from(panes[0].width),
            theme,
        )),
        panes[0],
    );
    frame.render_widget(
        Paragraph::new(model_lines(
            picker,
            usize::from(panes[2].height),
            usize::from(panes[2].width),
            theme,
            false,
        )),
        panes[2],
    );
}

/// Draw the permission menu: a fixed tab bar on its own line, then the rows of
/// the open list. The bar never scrolls, and each tab name is a click target.
fn draw_permissions_menu(
    frame: &mut Frame,
    interaction: &Interaction,
    rows: &[Rect],
    picker: &Picker,
    theme: Theme,
) -> (String, &'static str) {
    let area = rows[0];
    interaction.permission_tab_hits.borrow_mut().clear();
    let Some(menu) = &interaction.permissions else {
        return draw_picker_body(frame, rows, picker, theme);
    };
    let input = format!("Search: {}", sanitize(&picker.filter));
    if area.height == 0 || area.width == 0 {
        return (input, picker_hint(picker.kind, area.width));
    }
    let mut spans = Vec::new();
    let mut column = area.x;
    for (index, list) in crate::commands::permissions::List::ALL.iter().enumerate() {
        let label = if index == menu.list_index() {
            format!("[{}]", list.tab())
        } else {
            format!(" {} ", list.tab())
        };
        let width = label.chars().count() as u16;
        if column >= area.x.saturating_add(area.width) {
            break;
        }
        let visible = width.min(area.x.saturating_add(area.width) - column);
        interaction
            .permission_tab_hits
            .borrow_mut()
            .push((Rect::new(column, area.y, visible, 1), index));
        // The active list reads as a filled chip while the rows own the keys.
        // With the prompt open the input owns focus, so the chip drops its fill
        // and keeps only the accent color.
        let style = if index != menu.list_index() {
            theme.style(Token::Muted)
        } else if menu.prompt_open() {
            theme.accent()
        } else {
            theme
                .style(Token::Bg)
                .bg(theme.color(Token::Emerald))
                .add_modifier(Modifier::BOLD)
        };
        let style = if menu.has_conflict(*list)
            && theme.color(Token::Error) != ratatui::style::Color::Reset
        {
            style
                .bg(ratatui::style::Color::Red)
                .fg(ratatui::style::Color::Black)
        } else {
            style
        };
        spans.push(Span::styled(sanitize(&label), style));
        column = column.saturating_add(width);
        if index + 1 < crate::commands::permissions::List::ALL.len()
            && column < area.x.saturating_add(area.width)
        {
            spans.push(Span::styled("│", theme.style(Token::Muted)));
            column = column.saturating_add(1);
        }
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect { height: 1, ..area },
    );
    // The counter has its own line, because the panel title already names the
    // menu and a second copy would duplicate it.
    let visible = picker.visible();
    let selected = picker.selected.min(visible.len().saturating_sub(1));
    let counter = format!(
        "{}/{}",
        if visible.is_empty() { 0 } else { selected + 1 },
        visible.len()
    );
    if area.height >= 2 {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw(" "),
                Span::styled(counter, theme.style(Token::Cyan)),
            ])),
            Rect {
                y: area.y.saturating_add(1),
                height: 1,
                ..area
            },
        );
    }
    if area.height >= 3 {
        let list_area = Rect {
            y: area.y.saturating_add(2),
            height: area.height.saturating_sub(2),
            ..area
        };
        let capacity = usize::from(list_area.height);
        let mut lines = crate::components::picker_rows_with(picker, capacity, theme, false);
        let start = selected.saturating_sub(capacity.max(1) - 1);
        for (line, item) in lines.iter_mut().zip(visible.iter().skip(start)) {
            if let Some((winner, _)) = menu.display_conflict(*item)
                && theme.color(Token::Error) != ratatui::style::Color::Reset
            {
                let background = if winner {
                    ratatui::style::Color::Yellow
                } else {
                    ratatui::style::Color::LightRed
                };
                line.style = line.style.bg(background).fg(ratatui::style::Color::Black);
            }
        }
        frame.render_widget(Paragraph::new(lines), list_area);
    }
    (input, picker_hint(picker.kind, rows[3].width))
}

/// Draw the rows of a picker and return its input line and key hint.
fn draw_picker_body(
    frame: &mut Frame,
    rows: &[Rect],
    p: &Picker,
    theme: Theme,
) -> (String, &'static str) {
    if p.kind == PickerKind::Models {
        draw_model_picker(frame, rows[0], p, theme);
    } else if p.kind == PickerKind::Goals && p.expanded {
        let panes = Layout::vertical([
            Constraint::Percentage(55),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(rows[0]);
        frame.render_widget(
            Paragraph::new(picker_rows(p, usize::from(panes[0].height), theme)),
            panes[0],
        );
        if let Some(objective) = p
            .visible()
            .get(p.selected)
            .and_then(|index| p.items[*index].goal_objective())
        {
            frame.render_widget(
                Paragraph::new(format!("Objective: {}", sanitize(objective)))
                    .wrap(Wrap { trim: false })
                    .style(theme.style(Token::Muted)),
                panes[2],
            );
        }
    } else if p.kind == PickerKind::Profiling && rows[0].width >= 76 {
        let columns = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(rows[0]);
        frame.render_widget(
            Paragraph::new(picker_rows(p, usize::from(columns[0].height), theme)),
            columns[0],
        );
        if let Some(details) = p
            .visible()
            .get(p.selected)
            .and_then(|index| p.items[*index].startup_details())
        {
            frame.render_widget(Paragraph::new(details.join("\n")), columns[1]);
        }
    } else {
        frame.render_widget(
            Paragraph::new(picker_rows(p, usize::from(rows[0].height), theme)),
            rows[0],
        );
    }
    let input = if p.kind == PickerKind::Profiling {
        "Last 20 startup attempts".into()
    } else {
        format!("Search: {}", sanitize(&p.filter))
    };
    (input, picker_hint(p.kind, rows[3].width))
}

fn picker_hint(kind: PickerKind, width: u16) -> &'static str {
    match kind {
        PickerKind::Profiling => "Up/Down select · Enter show all timings · Esc close",
        PickerKind::Accounts => "Enter switch · Alt+Up/Down reorder · X logout · Esc back",
        PickerKind::Tree | PickerKind::Rewind => "Up/Down · Enter switch/resume · Esc close",
        PickerKind::Goals => {
            "Enter select · Space expand · a save current · e edit · d delete · Esc back"
        }
        PickerKind::Permissions => {
            "Tab/click switch list · ↑/↓ move · a add · e edit · d delete · r reset · Esc back"
        }
        PickerKind::Models if width >= 73 => {
            "←/→ providers · ↑↓ models · Enter select · / search · + add · d delete · Esc back"
        }
        PickerKind::Models => "←/→ · ↑↓ · Enter select · / search · d delete · Esc back",
        _ => "Esc back | Enter select | arrows | / search",
    }
}

/// Rows needed by the branch confirmation. A short prompt needs five rows:
/// one prompt row, two explanations, and two border rows.
pub fn confirmation_rows(prompt: &str, screen_width: u16) -> u16 {
    let width = usize::from(theme::modal_width(screen_width))
        .saturating_sub(2)
        .max(1);
    let rows: usize = sanitize(prompt)
        .lines()
        .map(|line| line.chars().count().saturating_add(width - 1) / width)
        .map(|rows| rows.max(1))
        .sum();
    u16::try_from(rows.max(1) + 4).unwrap_or(u16::MAX)
}

fn draw_branch_confirmation(frame: &mut Frame, prompt: &str, theme: Theme) {
    let rows = confirmation_rows(prompt, frame.area().width);
    let rect = theme::content_modal_below(frame.area(), rows, theme::MODAL_RESERVED_TOP);
    let inner = panel(frame, rect, "Confirm branch", theme, Token::Warning);
    if inner.width < 16 || inner.height < 3 {
        frame.render_widget(
            Paragraph::new("Resize terminal. Esc cancels.").wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }
    let rows = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(inner);
    frame.render_widget(
        Paragraph::new(sanitize(prompt)).wrap(Wrap { trim: false }),
        rows[0],
    );
    frame.render_widget(
        Paragraph::new("The original session is retained. Confirm to fork.")
            .style(theme.style(Token::Muted)),
        rows[1],
    );
    frame.render_widget(
        Paragraph::new("Enter/y confirm · Esc/n cancel").style(theme.style(Token::Cyan)),
        rows[2],
    );
}

fn draw_mode_body(
    frame: &mut Frame,
    interaction: &Interaction,
    editor: &Editor,
    rows: &[Rect],
    theme: Theme,
) -> (String, &'static str) {
    match &interaction.mode {
        Mode::Picker(p) if p.kind == PickerKind::Permissions => {
            draw_permissions_menu(frame, interaction, rows, p, theme)
        }
        Mode::Picker(p) => draw_picker_body(frame, rows, p, theme),
        Mode::Waiting(message) => {
            frame.render_widget(
                Paragraph::new(sanitize(message)).wrap(Wrap { trim: false }),
                rows[0],
            );
            (
                "Request pending. No selection has been confirmed.".into(),
                "Esc back",
            )
        }
        Mode::Login {
            provider,
            url,
            automatic,
            ..
        } => {
            let visible_endpoint = provider == "openai-compatible" && *automatic && url.is_none();
            let instructions = interaction.instructions();
            frame.render_widget(
                Paragraph::new(login_instruction_lines(&instructions, rows[0].width, theme)),
                rows[0],
            );
            interaction.add_login_hits(login_instruction_hits(rows[0], &instructions));
            let hint = if url.is_some() {
                "O open · X copy · Esc cancel"
            } else {
                "Enter submits · Esc cancel"
            };
            interaction.add_login_hits(login_hint_hits(rows[3], hint));
            let input = if visible_endpoint {
                sanitize(&editor.text())
            } else {
                "*".repeat(editor.text().chars().count().min(128))
            };
            (format!("> {input}"), hint)
        }
        _ => {
            frame.render_widget(
                Paragraph::new(
                    interaction
                        .instructions()
                        .into_iter()
                        .map(|s| Line::from(sanitize(&s)))
                        .collect::<Vec<_>>(),
                )
                .wrap(Wrap { trim: false }),
                rows[0],
            );
            let input = if interaction.masked() {
                "*".repeat(editor.text().chars().count().min(128))
            } else {
                sanitize(&editor.text())
            };
            (format!("> {input}"), "Esc back | Enter submits")
        }
    }
}

fn draw_mode_cursor(frame: &mut Frame, interaction: &Interaction, editor: &Editor, area: Rect) {
    use unicode_width::UnicodeWidthStr;
    let cursor = match &interaction.mode {
        Mode::Picker(p) if p.searching => Some(8 + p.filter.width()),
        Mode::Login {
            provider,
            url: None,
            automatic: true,
            ..
        } if provider == "openai-compatible" => Some(2 + editor.before_cursor().width()),
        Mode::Login { .. } => Some(2 + editor.before_cursor().chars().count().min(128)),
        Mode::ModelInput { .. } => Some(2 + editor.before_cursor().width()),
        _ => None,
    };
    if let Some(columns) = cursor
        && area.width > 0
        && area.height > 0
    {
        let width = usize::from(area.width);
        frame.set_cursor_position((
            area.x + (columns % width) as u16,
            area.y + (columns / width).min(usize::from(area.height - 1)) as u16,
        ));
    }
}

pub fn draw(frame: &mut Frame, interaction: &Interaction, editor: &Editor, state: &ClientState) {
    interaction.clear_login_hits();
    interaction.clear_ops_hits();
    let theme = Theme::current(state.preferences.colors);
    if let Some(confirmation) = &interaction.confirmation {
        draw_branch_confirmation(frame, &confirmation.prompt, theme);
        return;
    }
    if let Some(panel) = &interaction.ops_panel {
        let hits = crate::task_panel::draw_ops_panel(frame, panel, theme);
        interaction.add_ops_hits(hits);
        return;
    }
    if interaction.agent_view.is_some() {
        return;
    }
    if let Some(status) = &state.proxy_status {
        crate::proxy_panel::draw(
            frame,
            status,
            state.snapshot["provider"].as_str(),
            state.proxy_scroll,
            theme,
        );
        return;
    }
    if let Mode::Picker(picker) = &interaction.mode
        && picker.kind == PickerKind::Usage
    {
        crate::usage_panel::draw(frame, picker, theme);
        return;
    }
    if !interaction.mode_panel_visible() {
        return;
    }
    let rect = if matches!(
        interaction.mode,
        Mode::Login { .. } | Mode::ModelInput { .. }
    ) {
        // Login needs its full instruction block; the centered panel leaves
        // the footer hint visible on a 24-row terminal.
        theme::panel(frame.area(), 22)
    } else {
        theme::panel_below(frame.area(), 22, theme::MODAL_RESERVED_TOP)
    };
    let title = match &interaction.mode {
        Mode::Picker(p) => p.title.as_str(),
        Mode::Login { .. } => "Authentication",
        Mode::ModelInput { .. } => "Add model",
        Mode::Waiting(_) => "Request pending",
        Mode::Chat => unreachable!(),
    };
    // A permission prompt owns the keys, so its panel border and title carry the
    // accent color. A grey title reads as inert text and hides the open editor.
    let prompt_open = matches!(&interaction.mode, Mode::Picker(picker) if picker.kind == PickerKind::Permissions)
        && interaction
            .permissions
            .as_ref()
            .is_some_and(|menu| menu.prompt_open());
    let border = if prompt_open {
        Token::Emerald
    } else {
        Token::Border
    };
    let inner = panel(frame, rect, title, theme, border);
    if inner.width < 16 || inner.height < 5 {
        frame.render_widget(
            Paragraph::new("Resize terminal. Esc back.").wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }
    let rows = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(2),
        Constraint::Length(2),
        Constraint::Length(1),
    ])
    .split(inner);
    let (input, hint) = draw_mode_body(frame, interaction, editor, &rows, theme);
    if let Some(note) = state.notes.back() {
        frame.render_widget(notification(note, theme), rows[1]);
    }
    draw_mode_cursor(frame, interaction, editor, rows[2]);
    frame.render_widget(
        Paragraph::new(input)
            .style(theme.selected())
            .wrap(Wrap { trim: false }),
        rows[2],
    );
    frame.render_widget(
        Paragraph::new(hint).style(theme.style(Token::Muted)),
        rows[3],
    );
}
