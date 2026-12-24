use crate::{
    ClientState, Editor,
    commands::{Interaction, Mode, PickerKind},
    completion::{self, Completion},
    sanitize,
};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    text::{Line, Text},
    widgets::{Paragraph, Wrap},
};

/// Visual row starts for every logical line under the same word wrapping as the
/// transcript paragraph. Width-only ceiling math undercounts rows when a long
/// word wraps early, which shifts later block backgrounds and hit targets down
/// onto separator rows.
pub(crate) fn wrapped_starts(lines: &[Line<'_>], width: usize) -> (Vec<usize>, usize) {
    let width = width.max(1).min(u16::MAX as usize) as u16;
    let mut starts = Vec::with_capacity(lines.len());
    let mut total = 0usize;
    for line in lines {
        starts.push(total);
        let rows = Paragraph::new(Text::from(vec![line.clone()]))
            .wrap(Wrap { trim: false })
            .line_count(width)
            .max(1);
        total = total.saturating_add(rows);
    }
    (starts, total)
}

/// Native placements requested by one rendered frame.
#[derive(Default)]
pub struct Overlays {
    pub greeting: Option<Rect>,
    pub attachments: Vec<crate::attachment_graphics::NativeImage>,
}

/// Half-open rectangles overlap only when they share at least one cell.
fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// Floating hint shown while the reader is scrolled away from the last line.
///
/// It covers the bottom transcript row, horizontally centered and just above
/// the working strip, so the way back stays visible without spending a row of
/// the conversation. Panels keep the rows they cover.
fn draw_scroll_hint(
    frame: &mut Frame,
    state: &ClientState,
    area: Rect,
    theme: crate::theme::Theme,
    panels: &[Rect],
    alternate_view: bool,
) {
    // Every frame republishes the hit rect, so a hint that disappears can never
    // keep swallowing clicks meant for the block underneath.
    state.scroll_hint.set(None);
    if alternate_view || area.height == 0 || state.scrolled_back() == 0 {
        return;
    }
    let separator = if theme.ascii { "|" } else { "·" };
    let label = if state.pages.follow_latest {
        "Jump to latest message"
    } else {
        "Jump to end of page"
    };
    let arrow = if theme.ascii { "" } else { "↓ " };
    let text = format!("{arrow}{label} {separator} Ctrl+End");
    let width = (text.chars().count() as u16)
        .saturating_add(4)
        .min(area.width);
    let pill = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.bottom() - 1,
        width,
        height: 1,
    };
    if panels.iter().any(|panel| overlaps(pill, *panel)) {
        return;
    }
    state.scroll_hint.set(Some(pill));
    frame.render_widget(
        Paragraph::new(format!("  {text}  "))
            .alignment(Alignment::Center)
            .style(
                theme
                    .style(crate::theme::Token::Text)
                    .bg(theme.color(crate::theme::Token::SurfaceRaised)),
            ),
        pill,
    );
}

/// Centered modal used by the tasks and agents overlays.
fn centered_modal(screen: Rect, max_rows: u16) -> Rect {
    crate::theme::panel(screen, max_rows)
}

/// Rectangles painted after the base chat layer by the panels in this file.
/// Text overlays naturally cover the buffer cells they draw, but native kitty
/// placements live above the cell grid, so the greeting needs this explicit
/// overlap check. Keep these formulas in sync with the matching draw calls.
fn overlay_panels(screen: Rect, interaction: &Interaction, state: &ClientState) -> Vec<Rect> {
    let mut panels = Vec::new();
    if interaction.settings.is_some() {
        let rows = screen.height.saturating_sub(16).clamp(18, 30);
        panels.push(crate::theme::panel_below(
            screen,
            rows,
            crate::theme::MODAL_RESERVED_TOP,
        ));
    }
    // Same precedence as components::draw.
    if let Some(confirmation) = &interaction.confirmation {
        let rows = crate::components::confirmation_rows(&confirmation.prompt, screen.width);
        panels.push(crate::theme::content_modal_below(
            screen,
            rows,
            crate::theme::MODAL_RESERVED_TOP,
        ));
    } else if let Some(panel) = &interaction.ops_panel {
        let rows = crate::task_panel::ops_panel_rows(panel.visible().len());
        panels.push(crate::theme::content_modal_below(
            screen,
            rows,
            crate::theme::MODAL_RESERVED_TOP,
        ));
    } else if interaction.mode_panel_visible() {
        if matches!(&interaction.mode, Mode::Picker(picker) if picker.kind == PickerKind::Usage) {
            if matches!(&interaction.mode, Mode::Picker(picker) if picker.usage.is_some()) {
                panels.push(crate::theme::panel_below(
                    screen,
                    16,
                    crate::theme::MODAL_RESERVED_TOP,
                ));
            }
        } else if matches!(
            interaction.mode,
            Mode::Login { .. } | Mode::ModelInput { .. }
        ) {
            panels.push(crate::theme::panel(screen, 22));
        } else {
            panels.push(crate::theme::panel_below(
                screen,
                22,
                crate::theme::MODAL_RESERVED_TOP,
            ));
        }
    }
    if state.show_tasks && state.tasks.is_some() {
        panels.push(centered_modal(screen, 28));
    }
    if state.show_agents {
        panels.push(centered_modal(screen, 26));
    }
    if state.proxy_status.is_some() {
        panels.push(centered_modal(screen, 24));
    }
    if state.help_scroll.is_some() && !interaction.blocking_modal_open() {
        let width = crate::theme::modal_width(screen.width);
        let rows = crate::components::wrap_lines(
            crate::help::TEXT,
            usize::from(width.saturating_sub(2).max(1)),
        );
        panels.push(crate::theme::content_modal(screen, rows.len()));
    }
    panels
}

/// Preview pending attachments above the composer so a paste is visible
/// before the prompt is sent. The user block repeats the thumbnail after send.
/// With `native`, the image is returned as a Kitty placement and its rows are
/// reserved as blank cells; otherwise the portable half-block lines are drawn.
fn draw_pending_attachments(
    frame: &mut Frame,
    area: Rect,
    interaction: &Interaction,
    state: &ClientState,
    theme: crate::theme::Theme,
    native: bool,
) -> Option<crate::attachment_graphics::NativeImage> {
    use crate::theme::Token;
    frame.render_widget(
        ratatui::widgets::Block::default().style(theme.surface()),
        area,
    );
    if area.width == 0 || area.height == 0 {
        return None;
    }
    let labels = interaction.pending_attachments();
    let label = labels.last()?;
    let name = std::path::Path::new(label)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(label);
    let mut lines = Vec::new();
    let mut image = None;
    let session_images = state.session_images_dir();
    let workspace = state.snapshot["workspace"]
        .as_str()
        .map(std::path::Path::new)
        .or_else(|| {
            label
                .starts_with(crate::attachment_preview::SESSION_PREFIX)
                .then(|| std::path::Path::new(""))
        });
    let max_columns = area.width.min(64) as usize;
    let max_rows = area.height.saturating_sub(1).min(10) as usize;
    if native
        && let Some(workspace) = workspace
        && let Some(preview) = state.pending_native_preview(
            workspace,
            session_images.as_deref(),
            label,
            max_columns,
            max_rows,
        )
    {
        let columns = preview.columns as u16;
        let rows = preview.rows as u16;
        lines.extend((0..rows).map(|_| Line::raw("")));
        image = Some(crate::attachment_graphics::NativeImage {
            key: format!("{label}:{}x{}", preview.width, preview.height),
            area: Rect::new(area.x, area.y, columns, rows),
            width: preview.width,
            height: preview.height,
            rgba: preview.rgba,
        });
    } else if !native
        && let Some(workspace) = workspace
        && let crate::attachment_preview::Deferred::Ready(Some(preview)) =
            crate::attachment_preview::preview_or_defer(
                workspace,
                session_images.as_deref(),
                label,
                max_columns,
                max_rows,
                theme.color(Token::Surface),
            )
    {
        lines.extend(preview.lines);
    }
    lines.push(Line::styled(
        format!("[Image {}] {name} · {} pending", labels.len(), labels.len()),
        theme.style(Token::Muted),
    ));
    frame.render_widget(Paragraph::new(Text::from(lines)), area);
    image
}

pub fn draw(frame: &mut Frame, state: &ClientState, editor: &Editor, scroll_back: u16) {
    draw_interactive(frame, state, editor, scroll_back, &Interaction::default());
}

pub fn draw_interactive(
    frame: &mut Frame,
    state: &ClientState,
    editor: &Editor,
    scroll_back: u16,
    interaction: &Interaction,
) {
    draw_with_graphics(frame, state, editor, scroll_back, interaction, false);
}

/// Draw with an explicit theme, so tests and embedded clients do not depend on
/// the process `NO_COLOR`, `TERM`, or saved palette.
pub fn draw_interactive_with_theme(
    frame: &mut Frame,
    state: &ClientState,
    editor: &Editor,
    scroll_back: u16,
    interaction: &Interaction,
    theme: crate::theme::Theme,
) {
    render_with_theme(
        frame,
        state,
        editor,
        scroll_back,
        interaction,
        false,
        None,
        theme,
    );
}

pub fn draw_with_graphics(
    frame: &mut Frame,
    state: &ClientState,
    editor: &Editor,
    scroll_back: u16,
    interaction: &Interaction,
    native: bool,
) -> Option<Rect> {
    draw_with_graphics_theme(
        frame,
        state,
        editor,
        scroll_back,
        interaction,
        native,
        crate::theme::Theme::current(state.preferences.colors),
    )
}

pub fn draw_with_graphics_theme(
    frame: &mut Frame,
    state: &ClientState,
    editor: &Editor,
    scroll_back: u16,
    interaction: &Interaction,
    native: bool,
    theme: crate::theme::Theme,
) -> Option<Rect> {
    render_with_theme(
        frame,
        state,
        editor,
        scroll_back,
        interaction,
        native,
        None,
        theme,
    )
    .greeting
}

#[allow(clippy::too_many_arguments)]
pub fn draw_with_completion(
    frame: &mut Frame,
    state: &ClientState,
    editor: &Editor,
    scroll_back: u16,
    interaction: &Interaction,
    completion: &Completion,
    native: bool,
) -> Option<Rect> {
    render_with_theme(
        frame,
        state,
        editor,
        scroll_back,
        interaction,
        native,
        Some(completion),
        crate::theme::Theme::current(state.preferences.colors),
    )
    .greeting
}

#[allow(clippy::too_many_arguments)]
pub fn draw_with_completion_theme(
    frame: &mut Frame,
    state: &ClientState,
    editor: &Editor,
    scroll_back: u16,
    interaction: &Interaction,
    completion: &Completion,
    native: bool,
    theme: crate::theme::Theme,
) -> Option<Rect> {
    render_with_theme(
        frame,
        state,
        editor,
        scroll_back,
        interaction,
        native,
        Some(completion),
        theme,
    )
    .greeting
}

/// Full-frame render that also returns pending attachment placements for the
/// live TUI. The older wrappers keep returning only the greeting rectangle.
#[allow(clippy::too_many_arguments)]
pub fn draw_with_completion_native(
    frame: &mut Frame,
    state: &ClientState,
    editor: &Editor,
    scroll_back: u16,
    interaction: &Interaction,
    completion: &Completion,
    native: bool,
) -> Overlays {
    render_with_theme(
        frame,
        state,
        editor,
        scroll_back,
        interaction,
        native,
        Some(completion),
        crate::theme::Theme::current(state.preferences.colors),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn draw_with_completion_native_theme(
    frame: &mut Frame,
    state: &ClientState,
    editor: &Editor,
    scroll_back: u16,
    interaction: &Interaction,
    completion: &Completion,
    native: bool,
    theme: crate::theme::Theme,
) -> Overlays {
    render_with_theme(
        frame,
        state,
        editor,
        scroll_back,
        interaction,
        native,
        Some(completion),
        theme,
    )
}

const ASCII_BORDER: ratatui::symbols::border::Set = ratatui::symbols::border::Set {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};

/// Draw a one-cell box around a pane and return the area inside it. The focused
/// pane uses the accent color. A pane too small for a box is left unframed.
fn pane_border(frame: &mut Frame, outer: Rect, focused: bool, theme: crate::theme::Theme) -> Rect {
    use ratatui::widgets::{Block, BorderType, Borders};
    if outer.width < 3 || outer.height < 3 {
        return outer;
    }
    let style = if focused {
        theme.accent()
    } else {
        theme.style(crate::theme::Token::Muted)
    };
    let block = Block::default().borders(Borders::ALL).border_style(style);
    let block = if theme.ascii {
        block.border_set(ASCII_BORDER)
    } else {
        block.border_type(BorderType::Rounded)
    };
    let inner = block.inner(outer);
    frame.render_widget(block, outer);
    inner
}

/// Logical lines keep one number across soft-wrapped continuation rows.
fn composer_gutter_width(input: &str, width: u16, enabled: bool) -> u16 {
    if !enabled {
        return 0;
    }
    let lines = input.bytes().filter(|c| *c == b'\n').count() + 1;
    let gutter = lines.to_string().len() as u16 + 1;
    if width > gutter + 1 { gutter } else { 0 }
}

fn draw_composer(
    frame: &mut Frame,
    state: &ClientState,
    editor: &Editor,
    composer: Rect,
    theme: crate::theme::Theme,
) {
    frame.render_widget(
        ratatui::widgets::Block::default().style(theme.surface()),
        composer,
    );
    let mut area = pane_border(frame, composer, !state.transcript_focused, theme);
    if state.preferences.vim && composer.width > 14 && composer.height >= 3 {
        let label = if let Some(command) = &state.vim_command {
            format!(" :{command} ")
        } else {
            format!(" {} ", state.vim_mode.get().label())
        };
        frame.render_widget(
            Paragraph::new(label).style(theme.accent()),
            Rect::new(
                composer.x + 2,
                composer.y,
                composer.width.saturating_sub(4),
                1,
            ),
        );
    }
    let input = editor.display_input();
    let gutter_width =
        composer_gutter_width(&input, area.width, state.preferences.composer_line_numbers);
    let gutter = Rect::new(area.x, area.y, gutter_width, area.height);
    state.composer_gutter.set(gutter_width);
    area.x += gutter_width;
    area.width = area.width.saturating_sub(gutter_width);
    let overflow = editor
        .wrapped_input(usize::from(area.width.max(1)))
        .rows
        .len()
        > usize::from(area.height);
    let track = overflow && area.width > 1 && area.height > 0;
    if track {
        area.width -= 1;
    }
    let inner_width = area.width.max(1) as usize;
    let layout = editor.wrapped_input(inner_width);
    let rows = &layout.rows;
    let max_scroll = rows.len().saturating_sub(usize::from(area.height));
    state.composer_max_scroll.set(max_scroll);
    let (cursor_row, cursor_column) = editor.wrapped_caret(inner_width);
    let follow = cursor_row.saturating_sub(area.height.saturating_sub(1) as usize);
    let scroll = state
        .composer_manual_scroll
        .get()
        .unwrap_or(follow)
        .min(max_scroll)
        .min(u16::MAX as usize) as u16;
    if track {
        let height = usize::from(area.height);
        let thumb = (height * height / rows.len().max(1)).max(1).min(height);
        let top = usize::from(scroll) * (height - thumb) / max_scroll.max(1);
        for row in 0..height {
            let symbol = if row >= top && row < top + thumb {
                if theme.ascii { "#" } else { "█" }
            } else if theme.ascii {
                "|"
            } else {
                "│"
            };
            frame.buffer_mut()[(area.right(), area.y + row as u16)]
                .set_symbol(symbol)
                .set_style(theme.style(crate::theme::Token::Muted));
        }
    }
    if gutter_width > 0 {
        for (index, &row) in layout.logical_starts.iter().enumerate() {
            if row >= usize::from(scroll) && row < usize::from(scroll) + usize::from(area.height) {
                let number = format!(
                    "{:>width$} ",
                    index + 1,
                    width = usize::from(gutter_width - 1)
                );
                frame.render_widget(
                    Paragraph::new(number).style(theme.style(crate::theme::Token::Grey)),
                    Rect::new(
                        gutter.x,
                        gutter.y + (row - usize::from(scroll)) as u16,
                        gutter_width,
                        1,
                    ),
                );
            }
        }
    }
    state.composer_area.set(Some(area));
    state.composer_scroll.set(usize::from(scroll));
    let visible: Vec<Line<'_>> = rows
        .iter()
        .skip(usize::from(scroll))
        .take(usize::from(area.height))
        .map(|row| Line::raw(row.as_str()))
        .collect();
    frame.render_widget(Paragraph::new(visible), area);
    // Selection and caret use the same wrapper and scroll offset.
    let selection = if state.preferences.vim && state.vim_mode.get() == crate::vim::Mode::Visual {
        editor.anchor.map(|anchor| {
            (
                anchor.min(editor.cursor),
                (anchor.max(editor.cursor) + 1).min(editor.buffer.len()),
            )
        })
    } else {
        editor.selection()
    };
    if let Some((start, end)) = selection {
        paint_composer_selection(frame, area, &input, (start, end), scroll, theme);
    }
    if area.width > 0
        && area.height > 0
        && state.approval.is_none()
        && cursor_row >= usize::from(scroll)
        && cursor_row < usize::from(scroll) + usize::from(area.height)
    {
        frame.set_cursor_position((
            area.x.saturating_add(cursor_column as u16),
            area.y
                + (cursor_row.saturating_sub(scroll as usize))
                    .min(area.height.saturating_sub(1) as usize) as u16,
        ));
    }
}

fn draw_status_strip(
    frame: &mut Frame,
    state: &ClientState,
    area: Rect,
    theme: crate::theme::Theme,
) {
    use crate::theme::Token;
    let strip = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(area);
    if state.busy || state.is_compacting() {
        frame.render_widget(
            Paragraph::new(theme.separator().repeat(strip[0].width as usize))
                .style(theme.style(Token::Divider)),
            strip[0],
        );
        frame.render_widget(
            Paragraph::new(sanitize(&state.working_status(std::time::Instant::now())))
                .style(theme.style(Token::Cyan)),
            strip[1],
        );
    }
    if let Some(note) = state.notes.back() {
        frame.render_widget(crate::components::notification(note, theme), strip[2]);
    }
}

fn draw_footer_rows(
    frame: &mut Frame,
    state: &ClientState,
    area: Rect,
    theme: crate::theme::Theme,
) {
    let rows = crate::footer::styled_rows(state, area.width as usize, std::time::Instant::now());
    for (index, row) in rows.iter().enumerate() {
        let Ok(offset) = u16::try_from(index) else {
            break;
        };
        if offset >= area.height {
            break;
        }
        let row_area = Rect {
            y: area.y.saturating_add(offset),
            height: 1,
            ..area
        };
        frame.render_widget(
            Paragraph::new(row.clone()).style(theme.style(crate::theme::Token::Muted)),
            row_area,
        );
    }
}

fn footer_hint(
    state: &ClientState,
    interaction: &Interaction,
    width: usize,
    ascii: bool,
) -> String {
    let hint = if interaction.agent_view.as_ref().is_some_and(|view| view.job) {
        "↑↓ scroll · End follows · Esc back to jobs".to_string()
    } else if interaction.agent_view.is_some() {
        "Ctrl+B main · ↑↓ scroll · Esc close".to_string()
    } else if matches!(&interaction.mode, Mode::Picker(picker) if picker.kind == PickerKind::Usage)
    {
        "↑↓ scroll · Space details · Esc close".to_string()
    } else {
        crate::footer::hint(state, interaction, width)
    };
    if ascii {
        hint.replace('·', "|")
            .replace("↑↓", "arrows")
            .replace('←', "Left")
            .replace('→', "Right")
    } else {
        hint
    }
}

fn draw_pane_focus(frame: &mut Frame, state: &ClientState, theme: crate::theme::Theme) {
    if state.transcript_focused
        && let Some(body) = state.transcript_area.get()
    {
        let buffer = frame.buffer_mut();
        if let Some((x, y)) = state
            .transcript_caret
            .and_then(|cell| state.transcript_screen(cell))
            && x < body.right()
            && let Some(cell) = buffer.cell_mut((x, y))
        {
            cell.set_style(theme.selection());
        }
    }
}

fn draw_session_panels(
    frame: &mut Frame,
    state: &ClientState,
    composer_area: Rect,
    theme: crate::theme::Theme,
) {
    if state.show_tasks
        && let Some(board) = &state.tasks
    {
        crate::task_panel::draw(frame, board, state.task_scroll, theme);
    }
    if state.show_agents {
        crate::task_panel::draw_agents(frame, &state.agents, state.agent_scroll, theme);
    }
    if let Some(question) = &state.question {
        state.question_area.set(Some(composer_area));
        crate::question::draw(frame, question, theme, composer_area);
    }
    if let Some(approval) = &state.approval {
        let rect = crate::components::draw_approval(frame, approval, state.approval_cursor, theme);
        state.approval_area.set(Some(rect));
    }
}

fn draw_input_overlays(
    frame: &mut Frame,
    state: &ClientState,
    completion: Option<&Completion>,
    composer: Option<Rect>,
    theme: crate::theme::Theme,
) {
    if let Some(c) = completion
        && c.is_open()
        && let Some(composer) = composer
    {
        let area = completion::popup_rect(frame.area(), composer, c.popup_height());
        completion::draw(frame, c, area, state.preferences.colors);
    }
    if let Some(selection) = state.selection {
        paint_screen_selection(frame, selection, theme);
    }
    // Convert content cells to screen cells without changing the selection.
    if let Some(selection) = state.transcript_selection {
        paint_transcript_selection(frame, state, selection, theme);
    }
    draw_pane_focus(frame, state, theme);
}

#[allow(clippy::too_many_arguments)]
fn render_with_theme(
    frame: &mut Frame,
    state: &ClientState,
    editor: &Editor,
    scroll_back: u16,
    interaction: &Interaction,
    native: bool,
    completion: Option<&Completion>,
    theme: crate::theme::Theme,
) -> Overlays {
    state.question_area.set(None);
    state.approval_area.set(None);
    state.link_hits.borrow_mut().clear();
    let mut attachments = Vec::new();
    let plan = layout_plan(state, interaction, completion, editor, frame.area());
    let preview_area = plan.preview_area;
    let queue_area = plan.queue_area;
    let transcript_frame = plan.transcript_area;
    let status_area = plan.status_area;
    let composer_area = plan.composer_area;
    let composer_rect = (state.question.is_none()
        && !interaction.mode_panel_visible()
        && interaction.settings.is_none()
        && interaction.agent_view.is_none())
    .then(|| crate::theme::composer(composer_area));
    let footer_area = plan.footer_area;
    let hint_area = plan.hint_area;
    let native_attachments = native && !plan.overlay_active;
    if preview_area.is_none() || !native_attachments {
        state.clear_pending_preview();
    }
    let alternate_view = plan.alternate_view;
    use crate::theme::Token;
    frame.render_widget(
        ratatui::widgets::Block::default().style(theme.canvas()),
        frame.area(),
    );
    let transcript_area = pane_border(frame, transcript_frame, state.transcript_focused, theme);
    let muted = theme.style(Token::Muted);
    if let Some(area) = preview_area {
        // Native placements must disappear while a modal or alternate view
        // covers the preview. The portable lines stay as the base layer.
        attachments.extend(draw_pending_attachments(
            frame,
            area,
            interaction,
            state,
            theme,
            native_attachments,
        ));
    }
    if let Some(area) = queue_area {
        draw_queue(frame, area, state, theme);
    }
    // Page chrome is part of the base chat layer. Overlays paint after this
    // row, so they still cover it where they actually overlap.
    frame.render_widget(
        Paragraph::new(crate::header::line_at(
            &state.pages,
            theme,
            plan.header_area.width,
        ))
        .style(
            theme
                .style(Token::Text)
                .bg(theme.color(Token::SurfaceRaised)),
        ),
        plan.header_area,
    );

    // The base layer is chosen from chat content only. Menus are overlays and
    // must never replace the conversation behind them with command output.
    // Precedence: an explicitly selected page, then any transcript content,
    // then the greeting. The greeting itself is not a conversation base, so
    // opaque panels still suppress it (and its native placement).
    let page_selected = state.page_selected();
    let show_transcript =
        page_selected || !state.entries.is_empty() || !state.pages.sections.is_empty();
    // Menus and settings are overlays over the chat base, not alternate views.
    // A job or agent detail is also a modal, so keep the chat or greeting behind it.
    let show_greeter = !show_transcript;
    let mut panels = overlay_panels(frame.area(), interaction, state);
    if let Some(completion) = completion.filter(|completion| completion.is_open())
        && let Some(composer) = composer_rect
    {
        panels.push(completion::popup_rect(
            frame.area(),
            composer,
            completion.popup_height(),
        ));
    }
    let native_logo = native
        && !alternate_view
        && crate::greeting::native_logo_with_theme(transcript_area, state, theme)
            .is_some_and(|rect| !panels.iter().any(|panel| overlaps(rect, *panel)));
    state.blocks.set_hits(Vec::new());
    let mut image = if show_greeter {
        crate::greeting::draw_with_graphics_theme(frame, transcript_area, state, native_logo, theme)
    } else {
        let viewport = crate::viewport::draw(
            frame,
            state,
            transcript_area,
            theme,
            &panels,
            native,
            alternate_view,
            native_attachments,
            scroll_back,
        );
        attachments.extend(viewport.attachments);
        viewport.greeting
    };
    if let Some(view) = &interaction.agent_view {
        crate::task_panel::draw_agent_view(frame, transcript_area, view, theme);
    }
    // The reader sits away from the newest content: keep the way back visible on
    // the last transcript row, above the working strip.
    if interaction.agent_view.is_none() {
        draw_scroll_hint(
            frame,
            state,
            transcript_area,
            theme,
            &panels,
            alternate_view,
        );
    }
    frame.render_widget(
        ratatui::widgets::Block::default().style(theme.surface()),
        composer_area,
    );
    draw_status_strip(frame, state, status_area, theme);

    if let Some(composer) = composer_rect {
        draw_composer(frame, state, editor, composer, theme);
    }
    draw_footer_rows(frame, state, footer_area, theme);
    let hint = footer_hint(state, interaction, hint_area.width as usize, theme.ascii);
    frame.render_widget(Paragraph::new(sanitize(&hint)).style(muted), hint_area);
    if let Some(window) = &interaction.settings {
        crate::settings::draw_with_state(frame, window, state);
    }
    crate::components::draw(frame, interaction, editor, state);
    if matches!(interaction.mode, Mode::Login { .. }) {
        interaction.add_login_hits(crate::components::login_hint_hits(hint_area, &hint));
    }
    draw_session_panels(frame, state, composer_area, theme);
    draw_input_overlays(frame, state, completion, composer_rect, theme);
    if let Some(report) = state
        .overlay_text
        .as_deref()
        .filter(|_| state.approval.is_none() && state.question.is_none())
    {
        draw_text_panel(frame, state, report, theme);
    } else if let Some(scroll) = state.help_scroll.filter(|_| {
        state.approval.is_none() && state.question.is_none() && !interaction.blocking_modal_open()
    }) {
        use ratatui::widgets::{
            Block, Borders, Clear, Scrollbar, ScrollbarOrientation, ScrollbarState,
        };
        let text = crate::help::TEXT;
        let area = frame.area();
        let width = crate::theme::modal_width(area.width);
        let rows = crate::components::wrap_lines(text, usize::from(width.saturating_sub(2).max(1)));
        let area = crate::theme::content_modal(area, rows.len());
        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .title(
                state
                    .help_search
                    .as_ref()
                    .map(|query| format!("Help · /{query} · Enter finish · Esc cancel"))
                    .unwrap_or("Help · / find · Wheel/Up/Down scroll · Esc close".into()),
            )
            .style(theme.canvas());
        let mut inner = block.inner(area);
        inner.width = inner.width.saturating_sub(1);
        let max = rows.len().saturating_sub(usize::from(inner.height));
        let max = max.min(usize::from(u16::MAX)) as u16;
        state.help_max_scroll.set(max);
        let offset = scroll.min(max);
        frame.render_widget(block, area);
        let query: Vec<char> = state
            .help_search
            .as_ref()
            .or(state.help_match.as_ref())
            .map(|q| q.chars().collect())
            .unwrap_or_default();
        let lines: Vec<ratatui::text::Line> = rows
            .iter()
            .map(|row| {
                let chars: Vec<char> = row.chars().collect();
                let mut marked = vec![false; chars.len()];
                if !query.is_empty() {
                    for (start, chunk) in chars.windows(query.len()).enumerate() {
                        if chunk
                            .iter()
                            .zip(&query)
                            .all(|(a, b)| a.eq_ignore_ascii_case(b))
                        {
                            marked[start..start + query.len()].fill(true);
                        }
                    }
                }
                ratatui::text::Line::from(
                    chars
                        .iter()
                        .enumerate()
                        .map(|(i, ch)| {
                            let style = if marked[i] {
                                ratatui::style::Style::default()
                                    .fg(ratatui::style::Color::Black)
                                    .bg(ratatui::style::Color::Yellow)
                            } else {
                                theme.canvas()
                            };
                            ratatui::text::Span::styled(ch.to_string(), style)
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        frame.render_widget(Paragraph::new(lines).scroll((offset, 0)), inner);
        if max > 0 {
            frame.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight),
                area,
                &mut ScrollbarState::new(rows.len())
                    .position(usize::from(offset))
                    .viewport_content_length(usize::from(inner.height)),
            );
        }
        image = None;
        attachments.clear();
    }
    // Convert RGB colors only after the selection overlay so ANSI/256-color
    // terminals receive the final selected foreground and background too.
    let preview = interaction
        .settings
        .as_ref()
        .filter(|_| {
            state.help_scroll.is_none()
                && state.approval.is_none()
                && state.question.is_none()
                && matches!(interaction.mode, Mode::Chat)
        })
        .and_then(|window| {
            window
                .preview_area
                .get()
                .map(|area| (area, window.preview_preferences(&state.preferences).theme()))
        });
    theme.finish_with_override(frame.buffer_mut(), preview);
    Overlays {
        greeting: image,
        attachments,
    }
}

/// The fixed rows of the terminal reserved for chrome and the optional popup.
#[derive(Clone, Copy)]
struct LayoutPlan {
    alternate_view: bool,
    overlay_active: bool,
    header_area: Rect,
    transcript_area: Rect,
    preview_area: Option<Rect>,
    queue_area: Option<Rect>,
    status_area: Rect,
    composer_area: Rect,
    footer_area: Rect,
    hint_area: Rect,
}

/// Compute the rows of the terminal UI. Native attachments stay suppressed
/// while a panel is open: unlike the greeting, their placement would need its
/// own overlap check. The base chat layer, including the page header, always
/// renders. The completion popup is drawn from the composer upward, so the
/// order of bands is preview, popup, composer.
fn layout_plan(
    state: &ClientState,
    interaction: &Interaction,
    completion: Option<&Completion>,
    editor: &Editor,
    area: Rect,
) -> LayoutPlan {
    let alternate_view = interaction.agent_view.is_some();
    let overlay_active = !interaction.is_chat()
        || state.question.is_some()
        || state.approval.is_some()
        || state.show_tasks
        || state.show_agents
        || state.proxy_status.is_some();
    let input = editor.display_input();
    let inner = area.width.saturating_sub(2);
    let gutter = composer_gutter_width(&input, inner, state.preferences.composer_line_numbers);
    let width = usize::from(inner.saturating_sub(gutter).max(1));
    let input_rows = editor.wrapped_input(width).end.0.saturating_add(1);
    let composer_height = if let Some(question) = &state.question {
        let rows = 3u16
            .saturating_add(question.question.options.len() as u16)
            .saturating_add(u16::from(question.question.allow_custom));
        rows.clamp(4, 13)
    } else {
        input_rows.clamp(1, 8) as u16 + 2
    };
    let queue_height =
        if interaction.is_chat() && state.question.is_none() && !state.queued.is_empty() {
            1u16.saturating_add(state.queued.len().min(3) as u16)
        } else {
            0
        };
    // The pending preview is part of the fixed chrome. On short terminals it
    // shrinks so the header, composer, footer, and at least one transcript row
    // still fit; a zero budget hides it instead of pushing the composer away.
    let footer_rows = crate::footer::data_rows_at(state, area.height);
    let fixed_rows = 1u16
        .saturating_add(3)
        .saturating_add(queue_height)
        .saturating_add(composer_height)
        .saturating_add(footer_rows)
        .saturating_add(1);
    let preview_height = if interaction.pending_attachments().is_empty() {
        0
    } else {
        area.height
            .saturating_sub(fixed_rows)
            .saturating_sub(1)
            .min(12)
    };
    let popup_height = completion
        .filter(|completion| completion.is_open())
        .map_or(0, |completion| completion.popup_height());
    let composer_top = area
        .bottom()
        .saturating_sub(1)
        .saturating_sub(footer_rows)
        .saturating_sub(composer_height);
    let popup_spacer = if preview_height == 0 || composer_top < popup_height {
        0
    } else {
        let transcript_room = area
            .height
            .saturating_sub(fixed_rows)
            .saturating_sub(preview_height);
        popup_height
            .saturating_sub(3 + queue_height)
            .min(transcript_room.saturating_sub(1))
    };
    let mut constraints = vec![Constraint::Length(1), Constraint::Min(0)];
    if preview_height > 0 {
        constraints.push(Constraint::Length(preview_height));
    }
    if popup_spacer > 0 {
        constraints.push(Constraint::Length(popup_spacer));
    }
    if queue_height > 0 {
        constraints.push(Constraint::Length(queue_height));
    }
    constraints.extend([
        Constraint::Length(3),
        Constraint::Length(composer_height),
        Constraint::Length(0),
        Constraint::Length(footer_rows),
        Constraint::Length(1),
    ]);
    let areas = Layout::vertical(constraints).split(area);
    let offset = usize::from(preview_height > 0);
    let spacer = usize::from(popup_spacer > 0);
    let base = 2 + offset + spacer + usize::from(queue_height > 0);
    LayoutPlan {
        alternate_view,
        overlay_active,
        header_area: areas[0],
        transcript_area: areas[1],
        preview_area: (preview_height > 0).then(|| areas[2]),
        queue_area: (queue_height > 0).then(|| areas[2 + offset + spacer]),
        status_area: areas[base],
        composer_area: areas[base + 1],
        footer_area: areas[base + 3],
        hint_area: areas[base + 4],
    }
}

fn draw_queue(frame: &mut Frame, area: Rect, state: &ClientState, theme: crate::theme::Theme) {
    use crate::theme::Token;
    let count = state.queued.len();
    let separator = if theme.ascii { "|" } else { "·" };
    let mut lines = Vec::with_capacity(1 + count.min(3));
    let header = format!("Queue ({count}) {separator} Alt+Up recalls the last");
    lines.push(Line::styled(
        crate::components::ellipsize(&header, area.width as usize, theme.ascii),
        theme.style(Token::Muted),
    ));
    let start = count.saturating_sub(3);
    for (offset, queued) in state.queued.iter().skip(start).enumerate() {
        let message = queued.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let line = format!("[{}/{}] {message}", start + offset + 1, count);
        lines.push(Line::styled(
            crate::components::ellipsize(&line, area.width as usize, theme.ascii),
            theme.style(Token::Cyan),
        ));
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), area);
}

fn selection_columns(
    row: usize,
    (start_row, start_column): (usize, usize),
    (end_row, end_column): (usize, usize),
    width: usize,
) -> std::ops::Range<usize> {
    let from = if row == start_row { start_column } else { 0 };
    let to = if row != end_row {
        width
    } else if end_column == 0 && row > start_row {
        // A wrap point owns no cell on the next row.
        0
    } else {
        end_column
    };
    from..to
}

/// Highlight the composer selection. Both ends use the same wrapper as the
/// caret, so wrapped rows and the scroll offset line up with the rendered text.
fn paint_composer_selection(
    frame: &mut Frame,
    area: Rect,
    text: &str,
    (start, end): (usize, usize),
    scroll: u16,
    theme: crate::theme::Theme,
) {
    let inner_width = area.width.max(1) as usize;
    let characters: Vec<char> = text.chars().collect();
    let start = start.min(characters.len());
    let end = end.min(characters.len());
    let head: String = characters[..start].iter().collect();
    let tail: String = characters[..end].iter().collect();
    let (start_row, start_column) = crate::components::caret_position(&head, inner_width);
    let (end_row, end_column) = crate::components::caret_position(&tail, inner_width);
    let buffer = frame.buffer_mut();
    for row in start_row..=end_row {
        if row < scroll as usize {
            continue;
        }
        let screen_row = area.y + (row - scroll as usize) as u16;
        if screen_row >= area.bottom() {
            break;
        }
        for column in selection_columns(
            row,
            (start_row, start_column),
            (end_row, end_column),
            inner_width,
        ) {
            let x = area.x.saturating_add(column as u16);
            if x >= area.right() {
                break;
            }
            buffer[(x, screen_row)].set_style(theme.selection());
        }
    }
}

type Cell = (u16, u16);

fn ordered<T: Ord + Copy>(selection: ((u16, T), (u16, T))) -> ((u16, T), (u16, T)) {
    let ((sx, sy), (ex, ey)) = selection;
    if (sy, sx) <= (ey, ex) {
        ((sx, sy), (ex, ey))
    } else {
        ((ex, ey), (sx, sy))
    }
}

fn paint_screen_selection(frame: &mut Frame, selection: (Cell, Cell), theme: crate::theme::Theme) {
    let (start, end) = ordered(selection);
    let buffer = frame.buffer_mut();
    let area = buffer.area;
    for y in start.1..=end.1.min(area.bottom().saturating_sub(1)) {
        let first = if y == start.1 { start.0 } else { area.x };
        let last = if y == end.1 {
            end.0
        } else {
            area.right().saturating_sub(1)
        };
        for x in first..=last.min(area.right().saturating_sub(1)) {
            if x >= area.x && y >= area.y {
                buffer[(x, y)].set_style(theme.selection());
            }
        }
    }
}

fn paint_transcript_selection(
    frame: &mut Frame,
    state: &ClientState,
    selection: ((u16, usize), (u16, usize)),
    theme: crate::theme::Theme,
) {
    let (start, end) = ordered(selection);
    let Some(body) = state.transcript_area.get() else {
        return;
    };
    let buffer = frame.buffer_mut();
    let frame_area = buffer.area;
    for row in start.1..=end.1 {
        // Only the first row starts at the anchor column; later rows run from
        // the left edge, like a stream selection in a text editor.
        let from = if row == start.1 { start.0 } else { 0 };
        let Some((first, y)) = state.transcript_screen((from, row)) else {
            continue;
        };
        let last = if row == end.1 {
            state
                .transcript_screen((end.0, row))
                .map(|(x, _)| x)
                .unwrap_or(first)
        } else {
            body.right().saturating_sub(1)
        };
        if y >= frame_area.bottom() {
            continue;
        }
        for x in first..=last.min(frame_area.right().saturating_sub(1)) {
            if x >= body.x && x < body.right() && y >= body.y && y < body.bottom() {
                buffer[(x, y)].set_style(theme.selection());
            }
        }
    }
}

/// Scrollable report in the same panel as `/usage`: shared border, surface,
/// and one column of padding.
fn draw_text_panel(frame: &mut Frame, state: &ClientState, text: &str, theme: crate::theme::Theme) {
    use ratatui::widgets::{Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState};
    let rect = crate::theme::panel_below(
        frame.area(),
        (frame.area().height / 2).max(12),
        crate::theme::MODAL_RESERVED_TOP,
    );
    let inner = crate::components::panel(
        frame,
        rect,
        "Memory · Wheel/Up/Down scroll · Esc close",
        theme,
        crate::theme::Token::Cyan,
    );
    let width = usize::from(inner.width.saturating_sub(2).max(1));
    let rows = crate::components::wrap_lines(text, width);
    let max = rows.len().saturating_sub(usize::from(inner.height));
    let max = u16::try_from(max).unwrap_or(u16::MAX);
    state.help_max_scroll.set(max);
    let offset = state.help_scroll.unwrap_or(0).min(max);
    let body = Rect {
        x: inner.x + 1,
        y: inner.y,
        width: inner.width.saturating_sub(2),
        height: inner.height,
    };
    let lines: Vec<ratatui::text::Line> = rows
        .iter()
        .map(|row| ratatui::text::Line::raw(row.clone()))
        .collect();
    frame.render_widget(
        Paragraph::new(lines)
            .style(theme.surface())
            .scroll((offset, 0)),
        body,
    );
    if max > 0 {
        let mut bar = ScrollbarState::new(usize::from(max)).position(usize::from(offset));
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .style(theme.style(crate::theme::Token::Muted))
                .begin_symbol(None)
                .end_symbol(None),
            Rect {
                x: rect.right().saturating_sub(1),
                y: rect.y + 1,
                width: 1,
                height: rect.height.saturating_sub(2),
            },
            &mut bar,
        );
    }
}
