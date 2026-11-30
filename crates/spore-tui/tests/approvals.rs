use serde_json::json;
use spore_protocol::{Event, EventKind};
use spore_tui::ClientState;
#[test]
fn approval_requests_are_session_scoped_and_do_not_allow_implicitly() {
    let mut state = ClientState::default();
    state.snapshot = json!({"session":"selected"});
    state.busy = true;
    for (sequence, session) in [(1, "other"), (2, "selected")] {
        state.apply(Event {sequence,turn_id:Some("turn".into()),kind:EventKind::ToolApprovalRequested {request:serde_json::from_value(json!({"session":session,"id":"request","name":"write","arguments":{"path":"file"},"default":"deny"})).unwrap()}}).unwrap();
        assert_eq!(state.approval.is_some(), session == "selected");
        assert!(state.busy);
    }
    assert!(state.notes.back().unwrap().contains("Ctrl+Y"));
    assert!(state.notes.back().unwrap().contains("denies"));
}
