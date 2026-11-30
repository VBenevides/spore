use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_protocol::Command;
use spore_tui::{
    ClientState, Editor,
    commands::{Interaction, Mode},
};

#[test]
fn full_catalog_keeps_late_entries_searchable_and_shows_scroll_position() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    ui.track("models".into(), action.pending);
    let models:Vec<_>=(0..400).map(|index|json!({"provider":"codex","id":format!("model-{index:03}"),"label":format!("Codex model-{index:03}"),"current":index==0})).collect();
    ui.receive(
        &json!({"id":"models","result":{"models":models}}),
        &mut state,
    );
    assert!(matches!(&ui.mode,Mode::Picker(p) if p.visible().len()==400));
    ui.move_selection(isize::MAX);
    let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw_interactive(frame, &state, &Editor::default(), 0, &ui))
        .unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(text.contains("400/400"));
    assert!(text.contains("model-399"));
    ui.picker_text('/');
    for c in "model-399".chars() {
        ui.picker_text(c);
    }
    assert!(matches!(&ui.mode,Mode::Picker(p) if p.visible().len()==1));
    assert!(
        matches!(ui.choose().unwrap().command,Command::SelectModel{model,..} if model=="model-399")
    );
}
