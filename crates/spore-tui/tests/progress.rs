use serde_json::json;
use spore_protocol::*;
use spore_tui::ClientState;

#[test]
fn unrelated_errors_and_snapshots_do_not_end_active_progress() {
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: Some("turn".into()),
            kind: EventKind::TurnStarted,
        })
        .unwrap();
    state
        .apply(Event {
            sequence: 2,
            turn_id: Some("turn".into()),
            kind: EventKind::TextDelta {
                text: "working".into(),
            },
        })
        .unwrap();
    state.handle(json!({"jsonrpc":"2.0","id":"3","error":{"code":-32000,"message":"no pending approvals"}})).unwrap();
    assert!(state.busy);
    state
        .handle(json!({"jsonrpc":"2.0","id":"4","result":{"session":"session","messages":[]}}))
        .unwrap();
    assert!(state.display().contains("working"));
}
