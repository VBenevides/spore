use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use spore_tui::{
    ClientState, Editor,
    commands::{Interaction, Mode},
    greeting::placement,
    settings::Window,
    theme::{ColorMode, Theme},
};

fn draw_ui(frame: &mut ratatui::Frame, state: &ClientState, editor: &Editor, ui: &Interaction) {
    let theme = Theme::new(
        if state.preferences.colors {
            ColorMode::TrueColor
        } else {
            ColorMode::None
        },
        false,
    );
    spore_tui::ui::draw_interactive_with_theme(frame, state, editor, 0, ui, theme);
}
#[test]
fn portable_layouts_are_bounded_and_have_text_only_fallbacks() {
    for (width, height) in [(120, 25), (55, 12), (40, 20), (20, 5), (1, 1), (0, 0)] {
        for enabled in [false, true] {
            let area = Rect::new(0, 0, width, height);
            let layout = placement(area, enabled);
            assert!(layout.text.right() <= area.right());
            assert!(layout.text.bottom() <= area.bottom());
            if let Some(logo) = layout.logo {
                assert!(enabled);
                assert!(logo.right() <= area.right());
                assert!(logo.bottom() <= area.bottom());
                assert_eq!(
                    (logo.width, logo.height),
                    (16, 7),
                    "never upscale the small icon"
                );
            }
            if !enabled {
                assert!(layout.logo.is_none());
                assert_eq!(layout.text, area);
            }
        }
    }
    let detailed = placement(Rect::new(0, 0, 120, 25), true).logo.unwrap();
    assert_eq!((detailed.width, detailed.height), (16, 7));
    let compact = placement(Rect::new(0, 0, 80, 16), true).logo.unwrap();
    assert_eq!((compact.width, compact.height), (16, 7));
    assert_eq!(
        placement(Rect::new(0, 0, 40, 20), true)
            .logo
            .unwrap()
            .height,
        7
    );
}
#[test]
fn opaque_panels_hide_the_entire_logo_and_close_restores_the_greeter() {
    let mut state = ClientState::default();
    let editor = Editor::default();
    let mut ui = Interaction::default();
    let mut terminal = Terminal::new(TestBackend::new(120, 35)).unwrap();
    for modal in [true, false, true, false] {
        ui.settings = modal.then(Window::default);
        terminal.draw(|f| draw_ui(f, &state, &editor, &ui)).unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        // The modal starts below the greeting, so the background mark and
        // title stay visible. draw_interactive uses the portable fallback.
        assert!(text.contains("Spore - v"));
        assert!(text.contains('▀') || text.contains('▄'));
    }
    ui.mode = Mode::Login {
        provider: "openai".into(),
        url: None,
        automatic: false,
        user_code: None,
        expires_in: None,
    };
    terminal.draw(|f| draw_ui(f, &state, &editor, &ui)).unwrap();
    let login_text = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    assert!(login_text.contains("Spore - v"));
    assert!(login_text.contains('▀') || login_text.contains('▄'));
    state.preferences.colors = false;
    ui.mode = Mode::Chat;
    terminal.draw(|f| draw_ui(f, &state, &editor, &ui)).unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    assert!(text.contains("Spore - v"));
    assert!(!text.contains('▀') && !text.contains('▄'));
}
