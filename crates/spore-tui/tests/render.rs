use ratatui::{Terminal, backend::TestBackend};
use spore_tui::{ClientState, Editor};

#[test]
fn rendering_shows_isolation_and_handles_small_terminals() {
    let mut state = ClientState::default();
    state.accept_snapshot(serde_json::json!({"model":"test","mode":"act","isolation":{"backend":"none","filesystem":false},"messages":[]}));
    let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw(frame, &state, &Editor::default(), 0))
        .unwrap();
    let content = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(content.contains("UNSANDBOXED"));
    let mut tiny = Terminal::new(TestBackend::new(2, 2)).unwrap();
    tiny.draw(|frame| spore_tui::ui::draw(frame, &state, &Editor::default(), 0))
        .unwrap();
}
