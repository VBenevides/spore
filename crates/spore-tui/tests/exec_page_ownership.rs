use serde_json::json;
use spore_protocol::{Event, EventKind};
use spore_tui::{ClientState, commands::Interaction};

fn page(state: &mut ClientState, index: usize) {
    state
        .pages
        .load(
            &json!({"index": index, "total": 3, "text": format!("page {index}"), "offset": 0, "blocks": []}),
            false,
        )
        .unwrap();
}

fn event(state: &mut ClientState, sequence: u64, kind: EventKind) {
    state
        .apply(Event {
            sequence,
            turn_id: None,
            kind,
        })
        .unwrap();
}

fn start(state: &mut ClientState) {
    event(
        state,
        1,
        EventKind::ExecStarted {
            id: "shell".into(),
            command: "pwd".into(),
        },
    );
}

fn finish(state: &mut ClientState) {
    event(
        state,
        2,
        EventKind::ExecFinished {
            id: "shell".into(),
            output: "origin-output".into(),
            is_error: false,
        },
    );
}

#[test]
fn live_exec_is_hidden_on_other_pages_even_when_it_finishes_there() {
    let mut state = ClientState::default();
    state.submitted("origin prompt");
    start(&mut state);
    assert!(state.display().contains("exec $ pwd"));
    page(&mut state, 0);
    assert!(!state.display().contains("exec $ pwd"));
    finish(&mut state);
    assert!(!state.display().contains("origin-output"));
    assert!(state.execs[0].text.contains("origin-output"));
}

#[test]
fn saved_page_exec_completion_stays_on_its_start_page() {
    let mut state = ClientState::default();
    page(&mut state, 0);
    start(&mut state);
    page(&mut state, 1);
    finish(&mut state);
    assert!(!state.display().contains("exec $ pwd"));
    assert!(!state.display().contains("origin-output"));
    page(&mut state, 0);
    assert!(state.display().contains("origin-output"));
}

#[test]
fn exec_from_latest_loaded_page_does_not_follow_the_latest_route() {
    let mut state = ClientState::default();
    state.capabilities.insert("exec".into());
    page(&mut state, 2);
    assert!(state.pages.follow_latest);
    Interaction::default()
        .submit("!pwd", &mut state)
        .unwrap()
        .unwrap();
    page(&mut state, 0);
    start(&mut state);
    finish(&mut state);
    assert_eq!(state.execs[0].page.as_ref().unwrap().index, 2);
    assert!(!state.display().contains("origin-output"));
    page(&mut state, 2);
    assert!(state.display().contains("origin-output"));
}

#[test]
fn detached_submission_keeps_its_session_when_start_arrives_on_main_page() {
    let mut state = ClientState::default();
    state.capabilities.insert("exec".into());
    state
        .pages
        .load_from(
            &json!({"index": 0, "total": 1, "text": "side page", "offset": 0, "blocks": []}),
            false,
            Some("side-session".into()),
        )
        .unwrap();
    Interaction::default()
        .submit("/exec pwd", &mut state)
        .unwrap()
        .unwrap();
    page(&mut state, 0);
    start(&mut state);
    finish(&mut state);
    assert_eq!(
        state.execs[0].page.as_ref().unwrap().session.as_deref(),
        Some("side-session")
    );
    assert!(!state.display().contains("origin-output"));
    state
        .pages
        .load_from(
            &json!({"index": 0, "total": 1, "text": "side page", "offset": 0, "blocks": []}),
            false,
            Some("side-session".into()),
        )
        .unwrap();
    assert!(state.display().contains("origin-output"));
}

#[test]
fn live_submission_is_not_claimed_by_page_selected_before_start() {
    let mut state = ClientState::default();
    state.capabilities.insert("exec".into());
    state.submitted("origin prompt");
    Interaction::default()
        .submit("!pwd", &mut state)
        .unwrap()
        .unwrap();
    page(&mut state, 0);
    start(&mut state);
    finish(&mut state);
    assert!(state.execs[0].page.is_none());
    assert!(!state.display().contains("origin-output"));
    state.pages.text = None;
    assert!(state.display().contains("origin-output"));
}

#[test]
fn exec_submitted_before_switch_is_owned_by_the_submission_page() {
    let mut state = ClientState::default();
    state.capabilities.insert("exec".into());
    page(&mut state, 0);
    Interaction::default()
        .submit("!pwd", &mut state)
        .unwrap()
        .unwrap();
    page(&mut state, 1);
    start(&mut state);
    finish(&mut state);
    assert!(!state.display().contains("exec $ pwd"));
    page(&mut state, 0);
    assert!(state.display().contains("origin-output"));
}
