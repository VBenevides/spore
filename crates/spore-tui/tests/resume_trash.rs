use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_protocol::Command;
use spore_tui::{
    ClientState, Editor,
    commands::{Interaction, Mode, Pending},
};

fn open() -> (Interaction, ClientState) {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.snapshot = json!({"session":"owner"});
    let action = ui.submit("/resume", &mut state).unwrap().unwrap();
    ui.track("list".into(), action.pending);
    ui.receive(
        &json!({"id":"list","result":{"sessions":[
            {"id":"selected","preview":"Saved work"},
            {"id":"owner","preview":"Current work","current":true}
        ]}}),
        &mut state,
    );
    (ui, state)
}
fn rows(ui: &Interaction) -> usize {
    let Mode::Picker(p) = &ui.mode else {
        panic!("picker expected")
    };
    p.items.len()
}
fn start(ui: &mut Interaction, state: &ClientState) {
    assert!(ui.delete_selected_session(state));
    let action = ui.confirm(true).unwrap();
    assert!(
        matches!(action.command, Command::DeleteSession {session, target: Some(target)}
        if session == "owner" && target == "selected")
    );
    assert!(matches!(action.pending, Pending::DeletePickedSession));
    ui.track("delete".into(), action.pending);
}
#[test]
fn expected_confirmed_trash_removes_only_the_selected_row() {
    let (mut ui, mut state) = open();
    start(&mut ui, &state);
    ui.receive(
        &json!({"id":"delete","result":{"session":"owner","trashed":"selected"}}),
        &mut state,
    );
    assert_eq!(rows(&ui), 1);
    assert!(
        ui.instructions()
            .iter()
            .any(|line| line.contains("Current work"))
    );
    assert!(state.notes.iter().any(|note| note.contains("trash")));
}
#[test]
fn e1_empty_invalid_selection_and_last_row_are_safe() {
    for invalid in [false, true] {
        let (mut ui, state) = open();
        let Mode::Picker(p) = &mut ui.mode else {
            unreachable!()
        };
        if invalid {
            p.selected = usize::MAX;
        } else {
            p.items.clear();
        }
        assert!(!ui.delete_selected_session(&state));
        assert!(!ui.confirming());
    }
    let (mut ui, mut state) = open();
    let Mode::Picker(p) = &mut ui.mode else {
        unreachable!()
    };
    p.items.truncate(1);
    start(&mut ui, &state);
    ui.receive(
        &json!({"id":"delete","result":{"session":"owner","trashed":"selected"}}),
        &mut state,
    );
    assert_eq!(rows(&ui), 0);
    assert!(!ui.delete_selected_session(&state));
    assert!(ui.choose().is_none());
}
#[test]
fn e2_current_selection_and_refusals_preserve_identity_and_rows() {
    let (mut ui, mut state) = open();
    ui.move_selection(1);
    assert!(ui.delete_selected_session(&state));
    let action = ui.confirm(true).unwrap();
    assert!(
        matches!(action.command, Command::DeleteSession {session, target: Some(target)}
        if session == "owner" && target == "owner")
    );
    ui.track("delete".into(), action.pending);
    ui.receive(&json!({"id":"delete","error":{"message":"finish the active turn before deleting a session"}}), &mut state);
    assert_eq!(rows(&ui), 2);
    assert_eq!(state.snapshot["session"], "owner");
}
#[test]
fn e3_cancellation_errors_malformed_and_stale_replies_do_not_remove_rows() {
    let (mut ui, state) = open();
    assert!(ui.delete_selected_session(&state));
    assert!(ui.confirm(false).is_none());
    assert_eq!(rows(&ui), 2);
    assert!(ui.delete_selected_session(&state));
    ui.confirm(false);
    for reply in [
        json!({"error":{"message":"storage failure"}}),
        json!({"result":{}}),
    ] {
        let (mut ui, mut state) = open();
        start(&mut ui, &state);
        let mut reply = reply;
        reply["id"] = json!("delete");
        ui.receive(&reply, &mut state);
        assert_eq!(rows(&ui), 2);
    }
    let (mut ui, mut state) = open();
    start(&mut ui, &state);
    state.snapshot["session"] = json!("another");
    ui.mode = Mode::Chat;
    ui.receive(
        &json!({"id":"delete","result":{"trashed":"selected"}}),
        &mut state,
    );
    assert!(matches!(ui.mode, Mode::Chat));
    assert_eq!(state.snapshot["session"], "another");
}
#[test]
fn e4_repeated_presses_cannot_retarget_a_pending_deletion() {
    let (mut ui, mut state) = open();
    assert!(ui.delete_selected_session(&state));
    ui.move_selection(1);
    assert!(!ui.delete_selected_session(&state));
    let action = ui.confirm(true).unwrap();
    assert!(
        matches!(action.command, Command::DeleteSession {target: Some(target), ..} if target == "selected")
    );
    ui.track("delete".into(), action.pending);
    assert!(!ui.delete_selected_session(&state));
    ui.receive(
        &json!({"id":"other","result":{"trashed":"owner"}}),
        &mut state,
    );
    assert_eq!(rows(&ui), 2);
    ui.receive(
        &json!({"id":"delete","result":{"trashed":"selected"}}),
        &mut state,
    );
    assert_eq!(rows(&ui), 1);
    ui.receive(
        &json!({"id":"delete","result":{"trashed":"owner"}}),
        &mut state,
    );
    assert_eq!(rows(&ui), 1);
}
#[test]
fn e5_search_and_trash_rows_never_delete_and_narrow_confirmation_renders() {
    let (mut ui, mut state) = open();
    let Mode::Picker(p) = &mut ui.mode else {
        unreachable!()
    };
    p.searching = true;
    assert!(!ui.delete_selected_session(&state));
    ui.picker_text('x');
    let Mode::Picker(p) = &mut ui.mode else {
        unreachable!()
    };
    assert!(p.filter.contains('x'));
    p.searching = false;
    p.filter.clear();
    assert!(ui.delete_selected_session(&state));
    for (width, height) in [(20, 8), (80, 24)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                spore_tui::ui::draw_interactive(frame, &state, &Editor::default(), 0, &ui)
            })
            .unwrap();
    }
    ui.confirm(false);
    let action = ui.submit("/session trash", &mut state).unwrap().unwrap();
    ui.track("trash".into(), action.pending);
    ui.receive(
        &json!({"id":"trash","result":{"sessions":[{"id":"old","deleted_at":123}]}}),
        &mut state,
    );
    assert!(!ui.delete_selected_session(&state));
}
