//! Portable half-block rendering of the user's Spore icon. Never executes ANSI.
use crate::{ClientState, sanitize};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};
use unicode_width::UnicodeWidthChar;
const PIXELS: &[u8; 16 * 14 * 4] = include_bytes!("../data/greeting.rgba");
const LOGO_WIDTH: usize = 16;
const LOGO_ROWS: usize = 7;
const LOGO_GAP: usize = 3;
/// Columns reserved to the left of the greeting text when it sits beside the
/// 16-cell native image, including the three-column gap.
pub const NATIVE_TEXT_INDENT: u16 = (LOGO_WIDTH + LOGO_GAP) as u16;
// Render the small asset at its native cell size, without scaling or smoothing.
fn pixel(x: usize, y: usize, background: Color) -> Color {
    let Color::Rgb(red, green, blue) = background else {
        return background;
    };
    let p = &PIXELS[(y * 16 + x) * 4..][..4];
    let alpha = u32::from(p[3]);
    composite(
        [
            u32::from(p[0]) * alpha,
            u32::from(p[1]) * alpha,
            u32::from(p[2]) * alpha,
        ],
        alpha,
        1,
        [red, green, blue],
    )
}
fn composite(channels: [u32; 3], alpha: u32, count: u32, background: [u8; 3]) -> Color {
    let denominator = 255 * count;
    let channel =
        |i| ((channels[i] + u32::from(background[i]) * (denominator - alpha)) / denominator) as u8;
    Color::Rgb(channel(0), channel(1), channel(2))
}
pub struct Placement {
    pub logo: Option<Rect>,
    pub text: Rect,
}
pub fn placement(area: Rect, enabled: bool) -> Placement {
    placement_with_graphics(area, enabled, false)
}
pub fn placement_with_graphics(area: Rect, enabled: bool, native: bool) -> Placement {
    let rows = if native { 8 } else { 7 };
    let (width, height, gap) = if enabled && area.width >= 50 && area.height >= rows {
        (16, rows, 19)
    } else if enabled && area.width >= 32 && area.height >= rows + 6 {
        return Placement {
            logo: Some(Rect::new(area.x + (area.width - 16) / 2, area.y, 16, rows)),
            text: Rect::new(
                area.x,
                area.y + rows + 1,
                area.width,
                area.height - rows - 1,
            ),
        };
    } else {
        return Placement {
            logo: None,
            text: area,
        };
    };
    let top = (height - 4) / 2;
    Placement {
        logo: Some(Rect::new(area.x, area.y, width, height)),
        text: Rect::new(
            area.x + gap,
            area.y + top,
            area.width - gap,
            area.height - top,
        ),
    }
}
fn images_enabled_with_theme(theme: crate::theme::Theme) -> bool {
    !theme.ascii
        && theme.mode != crate::theme::ColorMode::None
        && std::env::var_os("SPORE_NO_IMAGES").is_none()
}

fn images_enabled(state: &ClientState) -> bool {
    images_enabled_with_theme(crate::theme::Theme::current(state.preferences.colors))
}

/// Rectangle the native greeting would occupy, if images and native placement
/// are available in this area.
pub fn native_logo(area: Rect, state: &ClientState) -> Option<Rect> {
    placement_with_graphics(area, images_enabled(state), true).logo
}

pub fn native_logo_with_theme(
    area: Rect,
    _state: &ClientState,
    theme: crate::theme::Theme,
) -> Option<Rect> {
    placement_with_graphics(area, images_enabled_with_theme(theme), true).logo
}
fn logo_span(x: usize, row: usize, background: Color) -> Span<'static> {
    let fg = pixel(x, row * 2, background);
    let bg = pixel(x, row * 2 + 1, background);
    let glyph = if fg == background && bg == background {
        " "
    } else {
        "▀"
    };
    Span::styled(glyph, Style::default().fg(fg).bg(bg))
}
fn logo_row(row: usize, background: Color) -> Vec<Span<'static>> {
    (0..LOGO_WIDTH)
        .map(|x| logo_span(x, row, background))
        .collect()
}
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut used = 0;
    for c in text.chars() {
        let next = c.width().unwrap_or(0);
        if used > 0 && used + next > width {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        row.push(c);
        used += next;
    }
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows
}
fn greeting_rows(state: &ClientState) -> Vec<(String, Style)> {
    let theme = crate::theme::Theme::current(state.preferences.colors);
    let text = theme.style(crate::theme::Token::Text);
    let session = sanitize(
        state.snapshot["session"]
            .as_str()
            .unwrap_or("initializing..."),
    );
    vec![
        (
            format!("Spore - v{}", env!("CARGO_PKG_VERSION")),
            theme
                .style(crate::theme::Token::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        (format!("Session: {session}"), text),
        ("/ commands".into(), text),
        ("/new  /resume  /login  /model  /settings".into(), text),
    ]
}
fn wrapped_greeting(state: &ClientState, width: usize) -> Vec<(String, Style)> {
    greeting_rows(state)
        .into_iter()
        .flat_map(|(text, style)| {
            wrap_text(&text, width)
                .into_iter()
                .map(move |text| (text, style))
        })
        .collect()
}
/// The greeting belongs at the top of the first page, including resumed sessions.
/// Later pages and later chunks of the first page must not repeat it.
pub fn first_page(state: &ClientState) -> bool {
    state.pages.offset == 0
        && match state.pages.index {
            Some(index) => index == 0,
            None => state.pages.total <= 1,
        }
}
/// Native transcript placement for page one at the top of an unscrolled viewport.
/// Returns `None` whenever the caller must use the inline half-block greeting.
pub fn transcript_native(
    area: Rect,
    state: &ClientState,
    native: bool,
    at_top: bool,
) -> Option<Rect> {
    transcript_native_with_theme(
        area,
        state,
        native,
        at_top,
        crate::theme::Theme::current(state.preferences.colors),
    )
}

pub fn transcript_native_with_theme(
    area: Rect,
    state: &ClientState,
    native: bool,
    at_top: bool,
    theme: crate::theme::Theme,
) -> Option<Rect> {
    (native
        && first_page(state)
        && at_top
        && images_enabled_with_theme(theme)
        && area.width >= 16
        && area.height >= 8)
        .then_some(Rect::new(area.x, area.y, 16, 8))
}
/// Greeting text used beside the native image or when images are unavailable.
/// The half-block mark is intentionally omitted so the native placement is not duplicated.
pub fn transcript_text_lines(state: &ClientState, width: u16) -> Vec<Line<'static>> {
    let width = usize::from(width.max(1));
    let mut lines = wrapped_greeting(state, width)
        .into_iter()
        .map(|(text, style)| Line::styled(text, style))
        .collect::<Vec<_>>();
    lines.push(Line::raw(""));
    lines
}
/// Greeting text for the native transcript: the image owns the first eight
/// rows, so text starts beside it after one blank row. Returns nine rows so the
/// conversation always begins below the image. Narrow terminals keep the
/// stacked image-then-text arrangement.
pub fn transcript_native_lines(state: &ClientState, width: u16, indent: u16) -> Vec<Line<'static>> {
    let width = width.max(1);
    let indent = indent.min(width);
    if width < 40 || width <= indent {
        let mut lines = vec![Line::raw(""); 9];
        lines.extend(transcript_text_lines(state, width));
        return lines;
    }
    let mut lines = vec![Line::raw("")];
    for (text, style) in wrapped_greeting(state, usize::from(width - indent)) {
        if lines.len() == 9 {
            break;
        }
        lines.push(Line::styled(
            format!("{}{text}", " ".repeat(usize::from(indent))),
            style,
        ));
    }
    lines.resize(9, Line::raw(""));
    lines
}
/// Inline transcript greeting used when the native placement is unavailable.
/// It always uses the bounded half-block asset or text only.
pub fn transcript_lines(state: &ClientState, width: u16) -> Vec<Line<'static>> {
    let width = usize::from(width.max(1));
    let mut lines = if images_enabled(state) && width >= 32 {
        logo_transcript_lines(state, width)
    } else {
        text_transcript_lines(state, width)
    };
    // Keep the first transcript section separated from the help text.
    lines.push(Line::raw(""));
    lines
}
/// Greeting rows with the half-block logo beside or above the text.
fn logo_transcript_lines(state: &ClientState, width: usize) -> Vec<Line<'static>> {
    let background = crate::theme::Theme::new(crate::theme::ColorMode::TrueColor, false)
        .color(crate::theme::Token::Bg);
    if width >= 50 {
        return logo_beside_text(state, width, background);
    }
    let mut lines: Vec<Line<'static>> = (0..LOGO_ROWS)
        .map(|row| Line::from(logo_row(row, background)))
        .collect();
    lines.push(Line::raw(""));
    lines.extend(
        wrapped_greeting(state, width)
            .into_iter()
            .map(|(text, style)| Line::styled(text, style)),
    );
    lines
}
/// Logo on the left and the greeting text on the right.
fn logo_beside_text(
    state: &ClientState,
    width: usize,
    background: ratatui::style::Color,
) -> Vec<Line<'static>> {
    let rows = wrapped_greeting(state, width - LOGO_WIDTH - LOGO_GAP);
    let count = (LOGO_ROWS + 1).max(rows.len() + 1);
    (0..count)
        .map(|row| Line::from(logo_and_text_row(row, &rows, background)))
        .collect()
}
/// One row that pairs a logo line with a greeting line.
fn logo_and_text_row(
    row: usize,
    rows: &[(String, ratatui::style::Style)],
    background: ratatui::style::Color,
) -> Vec<Span<'static>> {
    let mut spans = if row < LOGO_ROWS {
        logo_row(row, background)
    } else {
        vec![Span::raw(" ".repeat(LOGO_WIDTH))]
    };
    if let Some((text, style)) = row.checked_sub(1).and_then(|index| rows.get(index)) {
        spans.push(Span::raw(" ".repeat(LOGO_GAP)));
        spans.push(Span::styled(text.clone(), *style));
    }
    spans
}
/// Greeting rows without a logo.
fn text_transcript_lines(state: &ClientState, width: usize) -> Vec<Line<'static>> {
    wrapped_greeting(state, width)
        .into_iter()
        .map(|(text, style)| Line::styled(text, style))
        .collect()
}
pub fn draw(frame: &mut Frame, area: Rect, state: &ClientState) {
    draw_with_graphics(frame, area, state, false);
}
pub fn draw_with_graphics(
    frame: &mut Frame,
    area: Rect,
    state: &ClientState,
    requested_native: bool,
) -> Option<Rect> {
    draw_with_graphics_theme(
        frame,
        area,
        state,
        requested_native,
        crate::theme::Theme::current(state.preferences.colors),
    )
}

pub fn draw_with_graphics_theme(
    frame: &mut Frame,
    area: Rect,
    state: &ClientState,
    requested_native: bool,
    theme: crate::theme::Theme,
) -> Option<Rect> {
    frame.render_widget(ratatui::widgets::Clear, area);
    frame.render_widget(
        ratatui::widgets::Block::default().style(theme.canvas()),
        area,
    );
    // Notes belong to the bottom notice strip in ui.rs. Nothing may render
    // above the icon here, and the greeting always starts at area.y.
    let native = requested_native && placement_with_graphics(area, true, true).logo.is_some();
    let layout = placement_with_graphics(area, images_enabled_with_theme(theme), native);
    if let Some(logo) = layout.logo.filter(|_| !native) {
        let background = crate::theme::Theme::new(crate::theme::ColorMode::TrueColor, false)
            .color(crate::theme::Token::Bg);
        for row in 0..usize::from(logo.height) {
            let spans = (0..usize::from(logo.width))
                .map(|x| logo_span(x, row, background))
                .collect::<Vec<_>>();
            frame.render_widget(
                Paragraph::new(Line::from(spans)),
                Rect::new(logo.x, logo.y + row as u16, logo.width, 1),
            );
        }
    }
    let session = sanitize(
        state.snapshot["session"]
            .as_str()
            .unwrap_or("initializing..."),
    );
    let prefix = "";
    let color = theme.color(crate::theme::Token::Cyan);
    let lines = vec![
        Line::styled(
            format!("{prefix}Spore - v{}", env!("CARGO_PKG_VERSION")),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Line::raw(format!("{prefix}Session: {session}")),
        Line::raw(format!("{prefix}/ commands")),
        Line::raw(format!("{prefix}/new  /resume  /login  /model  /settings")),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .style(theme.style(crate::theme::Token::Text))
            .wrap(Wrap { trim: false }),
        layout.text,
    );
    // Use the painted text extent so wrapped session names and help remain above the prompt.
    let buffer = frame.buffer_mut();
    let text_bottom = (layout.text.y..layout.text.bottom())
        .rev()
        .find(|y| {
            (layout.text.x..layout.text.right())
                .any(|x| !buffer[(x, *y)].symbol().trim().is_empty())
        })
        .map_or(layout.text.y, |y| y + 1);
    let prompt_y = layout
        .logo
        .map_or(text_bottom, |logo| logo.bottom().max(text_bottom))
        .saturating_add(1);
    if prompt_y < area.bottom() {
        frame.render_widget(
            Paragraph::new("What would you like to work on?")
                .style(theme.style(crate::theme::Token::Muted))
                .wrap(Wrap { trim: false }),
            Rect::new(area.x, prompt_y, area.width, area.bottom() - prompt_y),
        );
    }
    layout.logo.filter(|_| native)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn line_text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }
    #[test]
    fn native_transcript_lines_reserve_the_image_and_place_text_beside_it() {
        let state = ClientState {
            snapshot: serde_json::json!({"session":"acorn-blue-coral-dawn-elm"}),
            ..Default::default()
        };
        let lines = transcript_native_lines(&state, 80, NATIVE_TEXT_INDENT);
        assert_eq!(lines.len(), 9, "the native image reserves nine rows");
        assert!(line_text(&lines[0]).is_empty(), "row zero stays blank");
        let title = line_text(&lines[1]);
        assert!(
            title.starts_with(&" ".repeat(19)),
            "greeting text starts after the image and gap: {title:?}"
        );
        assert!(title.contains(concat!("Spore - v", env!("CARGO_PKG_VERSION"))));
        assert!(line_text(&lines[2]).contains("Session:"));
    }
    #[test]
    fn native_transcript_lines_stack_text_below_the_image_on_narrow_terminals() {
        let state = ClientState {
            snapshot: serde_json::json!({"session":"acorn-blue-coral-dawn-elm"}),
            ..Default::default()
        };
        let lines = transcript_native_lines(&state, 39, NATIVE_TEXT_INDENT);
        assert!(lines.len() > 9, "narrow terminals keep the stacked layout");
        assert!(
            lines[..9].iter().all(|line| line_text(line).is_empty()),
            "the text fallback starts under the image"
        );
        assert!(line_text(&lines[9]).contains(concat!("Spore - v", env!("CARGO_PKG_VERSION"))));
    }
    #[test]
    fn half_block_transcript_greeting_does_not_repeat_the_title() {
        let state = ClientState::default();
        let lines = transcript_lines(&state, 80);
        let title = concat!("Spore - v", env!("CARGO_PKG_VERSION"));
        assert_eq!(
            lines
                .iter()
                .filter(|line| line_text(line).contains(title))
                .count(),
            1,
            "the greeting text must appear once beside the logo"
        );
        if images_enabled(&state) {
            assert!(
                !line_text(&lines[0]).contains(title),
                "logo row zero carries no greeting text"
            );
            assert!(
                line_text(&lines[1]).contains(title),
                "greeting text begins beside logo row one"
            );
        }
    }
    #[test]
    fn faint_particles_blend_into_the_canvas_instead_of_being_discarded() {
        assert_eq!(
            composite([0, 220 * 24, 180 * 24], 24, 1, [6, 12, 16]),
            Color::Rgb(5, 31, 31)
        );
        assert_eq!(composite([0; 3], 0, 1, [6, 12, 16]), Color::Rgb(6, 12, 16));
        assert_eq!(
            composite([0, 220 * 255, 180 * 255], 255, 1, [6, 12, 16]),
            Color::Rgb(0, 220, 180)
        );
    }
}
