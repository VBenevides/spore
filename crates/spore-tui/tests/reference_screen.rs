use ratatui::{Terminal, backend::TestBackend};
use spore_tui::{
    ClientState, Editor,
    theme::{ColorMode, Theme, Token},
};

fn render(width: u16, height: u16) -> Vec<String> {
    render_state(width, height, ClientState::default())
}

fn render_state(width: u16, height: u16, mut state: ClientState) -> Vec<String> {
    state.submitted("write a small function");
    let mut editor = Editor::default();
    for c in "draft a reply".chars() {
        editor.insert(c);
    }
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw(frame, &state, &editor, 0))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

#[test]
fn the_reference_screen_stays_readable_at_each_supported_width() {
    for (width, height) in [(80, 24), (100, 30), (160, 40)] {
        let rows = render(width, height);
        let all = rows.join("\n");
        assert!(all.contains("write a small function"), "width {width}");
        assert!(all.contains("draft a reply"), "width {width}");
        assert!(all.contains("ASK"), "width {width}");
        assert!(
            rows.iter().any(|row| row.starts_with('╭')),
            "pane border at width {width}"
        );
    }
}

#[test]
fn the_transcript_uses_the_full_terminal_width() {
    for width in [80u16, 100, 160] {
        let rows = render(width, 40);
        let transcript = rows
            .iter()
            .find(|row| row.contains("write a small function"))
            .unwrap();
        let start = transcript
            .chars()
            .take_while(|c| *c == '\u{2502}' || *c == ' ')
            .count();
        assert!(start <= 5, "content stays left-aligned at width {width}");
        assert_eq!(
            transcript.chars().count(),
            usize::from(width),
            "the transcript row spans the full width at {width}"
        );
    }
}

#[test]
fn scrolled_history_shows_a_return_hint_and_keeps_the_composer() {
    let mut state = ClientState::default();
    state.transcript_scroll = 6;
    let rows = render_state(100, 30, state);
    let all = rows.join("\n");
    assert!(all.contains("PgDn latest"));
    assert!(all.contains("draft a reply"));
}

#[test]
fn status_segments_use_one_separator_and_keep_isolation_first() {
    let rows = render(100, 30);
    let metrics = rows
        .iter()
        .find(|row| row.contains("no model selected"))
        .expect("metrics row");
    assert!(
        !metrics.contains("ASK"),
        "mode moved off metrics: {metrics}"
    );
    let status = rows
        .iter()
        .find(|row| row.contains("Sub-agents"))
        .expect("status row");
    assert!(status.contains("ASK"), "mode stays visible: {status}");
    assert!(status.contains(" · "), "one separator style: {status}");
    assert!(!status.contains(" | "), "no pipe separators: {status}");
}

#[test]
fn unsandboxed_state_stays_visible_at_every_supported_width() {
    for (width, height) in [(80, 24), (100, 30), (160, 40)] {
        let mut state = ClientState::default();
        state.snapshot = serde_json::json!({
            "isolation":{"backend":"none","filesystem":false,"network":false}
        });
        let rows = render_state(width, height, state);
        assert!(
            rows.iter().any(|row| row.contains("UNSANDBOXED")),
            "warning missing at width {width}"
        );
        assert!(
            rows.iter().any(|row| row.contains("ASK")),
            "mode must stay visible at width {width}"
        );
    }
}

#[test]
fn reduced_color_modes_keep_semantic_states_distinct() {
    use spore_tui::theme::{ColorMode, Theme, Token};
    let ansi = Theme::new(ColorMode::Ansi16, false);
    let accent = ansi.color(Token::Emerald);
    let warning = ansi.color(Token::Warning);
    let error = ansi.color(Token::Error);
    assert_ne!(accent, warning);
    assert_ne!(warning, error);
    assert_ne!(accent, error);
    let none = Theme::new(ColorMode::None, true);
    assert_eq!(none.color(Token::Text), ratatui::style::Color::Reset);
    assert!(none.ascii);
    let light = Theme::new(ColorMode::Ansi256, false).light(true);
    assert_ne!(ansi.color(Token::Text), light.color(Token::Text));
}

#[test]
fn light_and_dark_palettes_keep_contrasting_text_and_accents() {
    let dark = Theme::new(ColorMode::TrueColor, false);
    let light = dark.light(true);
    assert_ne!(dark.color(Token::Text), light.color(Token::Text));
    assert_ne!(dark.color(Token::Bg), light.color(Token::Bg));
    assert_ne!(dark.color(Token::Emerald), light.color(Token::Emerald));
    assert_eq!(
        Theme::new(ColorMode::None, false).color(Token::Text),
        ratatui::style::Color::Reset
    );
    assert!(light.badge().bg.is_some());
    assert!(
        light
            .title()
            .add_modifier
            .contains(ratatui::style::Modifier::BOLD)
    );
}
