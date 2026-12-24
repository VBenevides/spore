use ratatui::{Terminal, backend::TestBackend};
use spore_tui::{
    ClientState, Editor,
    commands::Interaction,
    theme::{Theme, Token},
};

#[test]
fn long_command_results_stay_in_the_transcript() {
    let mut state = ClientState::default();
    state.preferences.colors = true;
    state.command_note("First line\nSecond line");
    assert!(state.help_scroll.is_none());
    assert_eq!(state.entries.len(), 1);
    assert_eq!(state.entries[0].role, "command");
    assert_eq!(state.entries[0].text, "First line\nSecond line");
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
    assert!(screen.contains("Second line"), "{screen}");
    assert!(!screen.contains("Command result"), "{screen}");
    let blue = Theme::current(true).color(Token::Blue);
    assert!(
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .any(|cell| cell.bg == blue),
        "the command block must use the blue background"
    );
}

#[test]
fn help_uses_a_content_bounded_modal_over_the_chat() {
    for (width, height) in [(100u16, 40u16), (60, 20)] {
        let mut state = ClientState::default();
        let mut interaction = Interaction::default();
        interaction.submit("/help", &mut state).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                spore_tui::ui::draw_interactive(frame, &state, &Editor::default(), 0, &interaction);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let border = buffer
            .content
            .iter()
            .any(|cell| matches!(cell.symbol(), "┌" | "╭"));
        assert!(border, "help modal border");
        assert!(
            !matches!(buffer.cell((0, 0)).unwrap().symbol(), "┌" | "╭"),
            "the modal must not clear the full screen"
        );
    }
}

#[test]
fn e5_the_branch_confirmation_uses_only_the_rows_its_prompt_needs() {
    use spore_tui::components::confirmation_rows;
    assert_eq!(confirmation_rows("Fork this session?", 100), 5);
    assert_eq!(confirmation_rows("Fork this session?", 60), 5);
    assert_eq!(confirmation_rows(&"x".repeat(500), 100), 11);
    let long = confirmation_rows(&"x".repeat(5_000), 100);
    assert_eq!(long, 69);
    assert!(spore_tui::theme::panel(ratatui::layout::Rect::new(0, 0, 100, 40), long).height <= 32);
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
