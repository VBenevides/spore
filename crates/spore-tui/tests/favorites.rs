use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_tui::{ClientState, Editor, commands::Interaction};
#[test]
fn save_waits_for_confirmation_and_rejects_repeats_and_stale_replies() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({"session":"one","messages":[],"page_count":1,"page":{"index":0,"prompt_id":2,"archived":false,"favorite":false}}));
    let mut ui = Interaction::default();
    let action = ui.favorite_action(&mut state).unwrap();
    assert_eq!(
        state.notes.back().map(String::as_str),
        Some("Saving favorite...")
    );
    assert!(state.entries.is_empty());
    ui.track("save".into(), action.pending);
    assert!(!state.pages.favorite);
    assert!(state.pages.favorite_pending);
    assert!(ui.favorite_action(&mut state).is_err());
    ui.receive(&json!({"id":"save","result":{"session_id":"one","page":{"index":0,"prompt_id":2,"archived":false,"favorite":true}}}),&mut state);
    assert!(state.pages.favorite);
    assert!(!state.pages.favorite_pending);
    assert_eq!(
        state.notes.back().map(String::as_str),
        Some("Favorite saved.")
    );
    assert!(state.entries.is_empty());
    let action = ui.favorite_action(&mut state).unwrap();
    ui.track("remove".into(), action.pending);
    ui.receive(
        &json!({"id":"remove","error":{"message":"disk full"}}),
        &mut state,
    );
    assert!(state.pages.favorite);
    assert!(state.notes.back().unwrap().contains("disk full"));
    assert!(
        state.command_note.is_none(),
        "a hard error supersedes the transient saving result"
    );
    let action = ui.favorite_action(&mut state).unwrap();
    ui.track("stale".into(), action.pending);
    state.accept_snapshot(json!({"session":"two","messages":[],"page_count":0}));
    ui.receive(&json!({"id":"stale","result":{"session_id":"one","page":{"index":0,"prompt_id":2,"archived":false,"favorite":false}}}),&mut state);
    assert_eq!(state.snapshot["session"], "two");
    assert_eq!(state.pages.prompt_id, None);
}
#[test]
fn empty_and_unconfirmed_pages_cannot_be_favorited() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    assert!(ui.favorite_action(&mut state).is_err());
    state.accept_snapshot(json!({"session":"one","messages":[],"page_count":0}));
    state.submitted("new prompt");
    assert!(ui.favorite_action(&mut state).is_err());
}

#[test]
fn favorite_feedback_renders_once_above_the_composer() {
    let mut state = ClientState::default();
    state.note("Favorite saved.");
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
    let rows = terminal
        .backend()
        .buffer()
        .content
        .chunks(80)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>();
    let command = rows
        .iter()
        .filter(|row| row.contains("Favorite saved."))
        .count();
    assert_eq!(command, 1);
    assert!(state.entries.is_empty());
    assert_eq!(state.notes.len(), 1);
    let notice_row = rows
        .iter()
        .position(|row| row.contains("Favorite saved."))
        .unwrap();
    assert_eq!(
        notice_row + 2,
        usize::from(state.composer_area.get().unwrap().y)
    );
    assert!(state.sections().is_empty());
    assert!(!state.display().contains("Favorite saved."));
}
