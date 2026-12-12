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

#[test]
fn approval_notices_omit_secrets_and_bodies_and_have_a_fixed_bound() {
    use ratatui::{Terminal, backend::TestBackend};
    for arguments in [
        json!({"api_key":"synthetic-api-secret", "password":"synthetic-password", "nested":{"token":"nested-secret"}}),
        json!({"content":"body-secret".repeat(10_000)}),
        json!({}),
        json!({"command":"cargo test"}),
    ] {
        let mut state = ClientState::default();
        state.snapshot = json!({"session":"selected"});
        state
            .apply(Event {
                sequence: 1,
                turn_id: Some("turn".into()),
                kind: EventKind::ToolApprovalRequested {
                    request: serde_json::from_value(
                        json!({"session":"selected", "id":"request", "name":"bash",
                "arguments":arguments, "default":"deny", "risk":"high",
                "reasons":["synthetic-api-secret"], "operations":["nested-secret"]}),
                    )
                    .unwrap(),
                },
            })
            .unwrap();
        let notice = state.notes.back().unwrap();
        assert!(notice.chars().count() < 600, "{}", notice.len());
        for secret in [
            "synthetic-api-secret",
            "synthetic-password",
            "nested-secret",
            "body-secret",
        ] {
            assert!(!notice.contains(secret), "{notice}");
        }
        assert!(notice.contains("bash") && notice.contains("Ctrl+Y") && notice.contains("denies"));
        assert!(notice.contains("risk: high"));
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(
                    spore_tui::components::notification(
                        notice,
                        spore_tui::theme::Theme::current(true),
                    ),
                    frame.area(),
                )
            })
            .unwrap();
        assert!(
            state.approval.is_some(),
            "the approval dialog retains the request for review"
        );
    }
}
