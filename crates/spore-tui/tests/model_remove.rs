use serde_json::json;
use spore_protocol::Command;
use spore_tui::{
    ClientState,
    commands::{Interaction, Mode, Pending},
};

fn models(ui: &mut Interaction, state: &mut ClientState, items: serde_json::Value) {
    let action = ui.submit("/model", state).unwrap().unwrap();
    ui.track("models".into(), action.pending);
    ui.receive(&json!({"id":"models","result":{"models":items}}), state);
}

#[test]
fn a_saved_model_asks_for_confirmation_before_it_is_removed() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    models(
        &mut ui,
        &mut state,
        json!([
            {"provider":"codex","id":"kept","label":"Codex kept"},
            {"provider":"codex","id":"saved","label":"Codex saved","catalog":true}
        ]),
    );
    ui.move_selection(1);
    ui.remove_selected_model().unwrap();
    let confirmation = ui.confirmation.as_ref().expect("a confirmation is shown");
    assert!(
        confirmation.prompt.contains("Codex saved"),
        "{}",
        confirmation.prompt
    );
    assert!(matches!(
        &confirmation.action.command,
        Command::RemoveModel { provider, model } if provider == "codex" && model == "saved"
    ));
    assert!(matches!(confirmation.action.pending, Pending::Models));
}

#[test]
fn a_discovered_model_has_no_delete_action() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    models(
        &mut ui,
        &mut state,
        json!([{"provider":"codex","id":"known","label":"Codex known"}]),
    );
    let error = ui.remove_selected_model().unwrap_err();
    assert_eq!(error, "Only a model you added can be removed.");
    assert!(
        ui.confirmation.is_none(),
        "E2: a discovered model sends no remove command"
    );
}

#[test]
fn the_delete_action_needs_a_visible_model_row() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert_eq!(
        ui.remove_selected_model().unwrap_err(),
        "No model is selected."
    );
    models(
        &mut ui,
        &mut state,
        json!([{"provider":"codex","id":"saved","label":"Codex saved","catalog":true}]),
    );
    ui.picker_text('/');
    ui.picker_text('s');
    assert_eq!(
        ui.remove_selected_model().unwrap_err(),
        "No model is selected.",
        "search typing suppresses the delete key"
    );
    assert!(matches!(&ui.mode, Mode::Picker(picker) if picker.searching));
}

fn draw(width: u16, height: u16, ui: &Interaction, state: &ClientState) -> String {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(frame, state, &spore_tui::Editor::default(), 0, ui);
        })
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    let area = buffer.area;
    (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| {
                    buffer
                        .cell((x, y))
                        .map(|cell| cell.symbol())
                        .unwrap_or(" ")
                        .to_owned()
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_model_picker_hint_names_the_delete_key_at_both_widths() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    models(
        &mut ui,
        &mut state,
        json!([{"provider":"codex","id":"saved","label":"Codex saved","catalog":true}]),
    );
    for width in [100u16, 60] {
        let text = draw(width, 24, &ui, &state);
        assert!(
            text.contains("d delete"),
            "E1: width {width} lost the delete key: {text}"
        );
    }
}

#[test]
fn only_a_saved_model_row_carries_the_saved_marker() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    models(
        &mut ui,
        &mut state,
        json!([
            {"provider":"codex","id":"kept","label":"Codex kept"},
            {"provider":"codex","id":"saved","label":"Codex saved","catalog":true}
        ]),
    );
    let text = draw(100, 24, &ui, &state);
    let Mode::Picker(picker) = &ui.mode else {
        panic!("the model picker stays open");
    };
    let rows =
        spore_tui::components::picker_rows(picker, 10, spore_tui::theme::Theme::current(false))
            .iter()
            .map(|row| row.to_string())
            .collect::<Vec<_>>()
            .join("\n");
    assert_eq!(
        rows.matches("· saved").count(),
        1,
        "E2: only the catalog row carries the marker: {rows}\n{text}"
    );
    ui.picker_text('/');
    ui.picker_text('s');
    ui.picker_text('a');
    let Mode::Picker(picker) = &ui.mode else {
        panic!("the model picker stays open");
    };
    let filtered =
        spore_tui::components::picker_rows(picker, 10, spore_tui::theme::Theme::current(false))
            .iter()
            .map(|row| row.to_string())
            .collect::<Vec<_>>()
            .join("\n");
    assert!(
        filtered.contains("· saved"),
        "E4: the marker survives a filter change: {filtered}"
    );
}
