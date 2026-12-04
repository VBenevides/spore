use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, text::Line, widgets::Paragraph};
use serde_json::json;
use spore_protocol::settings::{Setting, Snapshot};
use spore_tui::{
    ClientState, footer,
    settings::Window,
    theme::{ThemeName, Token},
};
use std::time::Instant;

fn window() -> Window {
    let entries = [
        ("interface.colors", json!(true)),
        ("interface.theme", json!("dark")),
        ("interface.footer_details", json!(true)),
        ("interface.status_preset", json!("compact")),
        ("interface.status_segments", json!(["model", "ctx"])),
    ]
    .into_iter()
    .enumerate()
    .map(|(order, (key, value))| Setting {
        key: key.into(),
        group: "Interface".into(),
        value: value.clone(),
        default: value,
        saved: None,
        source: "saved".into(),
        scope: "user default".into(),
        application: "immediate".into(),
        restriction: None,
        choices: vec![],
        confirmation: None,
        kind: spore_protocol::settings::kind(key).into(),
        description: String::new(),
        max_length: 256,
        order: order as _,
    })
    .collect();
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 1,
        entries,
    });
    window.open_group(0);
    window.select_section("Interface");
    window
}

fn state() -> ClientState {
    let mut state = ClientState::default();
    state.snapshot = json!({
        "provider": "live-provider", "model": "live-model", "workspace": "/preview-workspace",
        "session": "preview-session", "mode": "act", "context_limit": 200_000,
        "context_used": 500, "adhd": true,
    });
    state.context_tokens = 40_000;
    state.cache_read_tokens = 12_000;
    state.input_tokens = 18_000;
    state.output_tokens = 600;
    state
}

fn assert_footer_preview(window: &Window, state: &ClientState, width: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, 50)).unwrap();
    terminal
        .draw(|frame| spore_tui::settings::draw_with_state(frame, window, state))
        .unwrap();
    let actual = terminal.backend().buffer();
    let area = window
        .preview_area
        .get()
        .expect("Interface preview was drawn");
    let preferences = window.preview_preferences(&state.preferences);
    let theme = preferences.theme();
    let mut lines = vec![Line::styled("Preview", theme.style(Token::Muted))];
    lines.extend(footer::preview_rows(
        state,
        &preferences,
        usize::from(area.width),
        Instant::now(),
    ));
    let mut expected_terminal = Terminal::new(TestBackend::new(width, 50)).unwrap();
    expected_terminal
        .draw(|frame| {
            frame.render_widget(Paragraph::new(lines).style(theme.canvas()), area);
        })
        .unwrap();
    let expected = expected_terminal.backend().buffer();
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            assert_eq!(
                actual[(x, y)],
                expected[(x, y)],
                "preview cell {x},{y} at width {width}"
            );
        }
    }
    actual.clone()
}

#[test]
fn preview_can_enable_colors_without_enabling_them_in_the_live_ui() {
    let mut state = state();
    state.preferences.colors = false;
    let mut window = window();
    window.drafts.insert("interface.colors".into(), json!(true));
    window
        .drafts
        .insert("interface.theme".into(), json!("light"));
    let mut interaction = spore_tui::commands::Interaction::default();
    interaction.settings = Some(window);
    let mut terminal = Terminal::new(TestBackend::new(160, 50)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(
                frame,
                &state,
                &spore_tui::Editor::default(),
                0,
                &interaction,
            );
        })
        .unwrap();
    let window = interaction.settings.as_ref().unwrap();
    let area = window.preview_area.get().unwrap();
    let theme = window.preview_preferences(&state.preferences).theme();
    assert_eq!(
        terminal.backend().buffer()[(area.x, area.y)].fg,
        theme.color(Token::Muted)
    );
    assert_eq!(
        terminal.backend().buffer()[(area.x, area.y)].bg,
        theme.color(Token::Bg)
    );
    assert!(!state.preferences.colors);
}

#[test]
fn preview_uses_live_footer_rendering_at_wide_and_narrow_widths() {
    let mut window = window();
    // Startup settings must not replace the session route shown by the footer.
    window
        .drafts
        .insert("model".into(), json!("startup-only-model"));
    let state = state();
    for width in [56, 100, 160] {
        let screen = assert_footer_preview(&window, &state, width);
        let text = screen
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(!text.contains("startup-only-model"));
        if width == 160 {
            assert!(text.contains("live-provider/live-model"));
            assert!(text.contains("ctx 40k/200k"));
        }
    }
}

#[test]
fn unsaved_theme_color_detail_and_segment_choices_drive_the_preview_only() {
    let mut window = window();
    let state = state();
    window
        .drafts
        .insert("interface.theme".into(), json!("light"));
    window
        .drafts
        .insert("interface.status_preset".into(), json!("custom"));
    window
        .drafts
        .insert("interface.status_segments".into(), json!(["ctx"]));
    let preferences = window.preview_preferences(&state.preferences);
    assert_eq!(preferences.theme, ThemeName::Light);
    let rows = footer::preview_rows(&state, &preferences, 120, Instant::now());
    let metric = rows[1]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    assert!(metric.contains("ctx 40k/200k"), "{metric}");
    assert!(!metric.contains("live-model"), "{metric}");
    assert_footer_preview(&window, &state, 160);

    window
        .drafts
        .insert("interface.colors".into(), json!(false));
    window
        .drafts
        .insert("interface.footer_details".into(), json!(false));
    let preferences = window.preview_preferences(&state.preferences);
    assert!(!preferences.colors);
    assert!(!preferences.footer_details);
    assert_eq!(
        footer::preview_rows(&state, &preferences, 120, Instant::now()).len(),
        2
    );
    assert_footer_preview(&window, &state, 160);

    // Draft rendering must not mutate the saved preferences or require Save.
    assert!(state.preferences.colors);
    assert!(state.preferences.footer_details);
    assert_eq!(state.preferences.theme, ThemeName::Dark);
    assert_eq!(window.snapshot.as_ref().unwrap().entries[1].value, "dark");
}
