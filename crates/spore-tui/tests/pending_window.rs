use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_tui::{
    ClientState, Editor,
    commands::{Interaction, Mode, Pending},
};
use std::time::Duration;

fn render(interaction: &Interaction) -> String {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(
                frame,
                &ClientState::default(),
                &Editor::default(),
                0,
                interaction,
            )
        })
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn pending_window_appears_only_after_two_seconds() {
    let mut interaction = Interaction::default();
    interaction.track("thinking".into(), Pending::Thinking);
    let deadline = interaction.pending_window_deadline().unwrap();
    assert!(matches!(interaction.mode, Mode::Waiting(_)));
    assert!(!interaction.reveal_pending_window(deadline - Duration::from_millis(1)));
    assert!(!render(&interaction).contains("Request pending"));
    assert!(interaction.reveal_pending_window(deadline));
    assert!(render(&interaction).contains("Request pending"));
    assert!(interaction.pending_window_deadline().is_none());
    assert!(!interaction.reveal_pending_window(deadline + Duration::from_secs(1)));
}

#[test]
fn fast_replies_and_dismissal_cancel_the_pending_window() {
    for failed in [false, true] {
        let mut interaction = Interaction::default();
        interaction.track("thinking".into(), Pending::Thinking);
        let deadline = interaction.pending_window_deadline().unwrap();
        let response = if failed {
            json!({"id":"thinking", "error":{"message":"unsupported level"}})
        } else {
            json!({"id":"thinking", "result":{"reasoning_effort":"high"}})
        };
        interaction.receive(&response, &mut ClientState::default());
        assert!(interaction.pending_window_deadline().is_none());
        assert!(!interaction.reveal_pending_window(deadline));
        assert!(!render(&interaction).contains("Request pending"));
    }
    let mut interaction = Interaction::default();
    interaction.track("models".into(), Pending::Models);
    let deadline = interaction.pending_window_deadline().unwrap();
    interaction.cancel();
    assert!(interaction.pending_window_deadline().is_none());
    assert!(!interaction.reveal_pending_window(deadline));
}

#[test]
fn replacement_requests_get_a_new_delay_and_pickers_still_render() {
    let mut interaction = Interaction::default();
    interaction.track("models".into(), Pending::Models);
    let deadline = interaction.pending_window_deadline().unwrap();
    assert!(interaction.reveal_pending_window(deadline));
    interaction.track("thinking".into(), Pending::Thinking);
    assert!(interaction.pending_window_deadline().is_some());
    assert!(!render(&interaction).contains("Request pending"));
    interaction.track("models".into(), Pending::Models);
    interaction.receive(
        &json!({"id":"models","result":{"models":[{"provider":"codex","id":"gpt-6.1-sol"}]}}),
        &mut ClientState::default(),
    );
    assert!(interaction.pending_window_deadline().is_none());
    assert!(matches!(interaction.mode, Mode::Picker(_)));
    assert!(interaction.mode_panel_visible());
    assert!(!render(&interaction).contains("Request pending"));
}
