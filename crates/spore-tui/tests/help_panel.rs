use ratatui::{Terminal, backend::TestBackend};
use spore_tui::{ClientState, Editor, commands::Interaction};

#[test]
fn command_results_open_a_modal_and_help_replaces_it() {
    let mut state = ClientState::default();
    state.command_note("First line\nSecond line");
    assert_eq!(
        state.command_panel.as_deref(),
        Some("First line\nSecond line")
    );
    assert_eq!(state.help_scroll, Some(0));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(
                frame,
                &state,
                &Editor::default(),
                0,
                &Interaction::default(),
            );
        })
        .unwrap();
    let screen = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(screen.contains("Command result"));
    assert!(screen.contains("Second line"));
    Interaction::default().submit("/help", &mut state).unwrap();
    assert!(state.command_panel.is_none());
}

#[test]
fn slash_help_wraps_and_exposes_the_focus_keys() {
    for width in [80u16, 100, 160] {
        let mut state = ClientState::default();
        let mut interaction = Interaction::default();
        interaction.submit("/help", &mut state).unwrap();
        assert_eq!(state.help_scroll, Some(0));
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        let mut screens = String::new();
        for offset in (0..600).step_by(10) {
            state.help_scroll = Some(offset);
            terminal
                .draw(|frame| {
                    spore_tui::ui::draw_interactive(
                        frame,
                        &state,
                        &Editor::default(),
                        0,
                        &interaction,
                    );
                })
                .unwrap();
            for row in terminal
                .backend()
                .buffer()
                .content
                .chunks(usize::from(width))
            {
                screens.push_str(&row.iter().map(|cell| cell.symbol()).collect::<String>());
                screens.push('\n');
            }
        }
        assert!(screens.contains("KEYS"), "width {width}");
        assert!(
            screens.contains("Ctrl+Alt+Up, Ctrl+Alt+Down"),
            "width {width}"
        );
    }
}
