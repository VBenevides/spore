use serde_json::json;
use spore_tui::ClientState;

#[test]
fn session_selection_updates_context_without_a_usage_event() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({
        "session": "old", "context_used": 8000, "model": "old-model",
        "context_limit": 32000, "approval_policy": "strict"
    }));
    assert_eq!(state.context_tokens, 8000);
    state.interaction_context_start = 8000;
    state.accept_snapshot(json!({
        "session": "new", "model": "new-model",
        "context_limit": 64000, "approval_policy": "lax"
    }));
    assert_eq!(state.context_tokens, 0);
    assert_eq!(state.interaction_context_start, 0);
    assert_eq!(state.snapshot["model"], "new-model");
    assert_eq!(state.snapshot["context_limit"], 64000);
    assert_eq!(state.snapshot["approval_policy"], "lax");
    state.accept_snapshot(json!({"session": "old", "context_used": 8000}));
    assert_eq!(state.context_tokens, 8000);
}

#[test]
fn stale_state_event_cannot_restore_previous_session_values() {
    use spore_protocol::{Event, EventKind};
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::State {
                snapshot: json!({"session": "old", "context_used": 8000}).into(),
            },
        })
        .unwrap();
    state.accept_snapshot(json!({"session": "new"}));
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::State {
                snapshot: json!({"session": "old", "context_used": 8000}).into(),
            },
        })
        .unwrap();
    assert_eq!(state.snapshot["session"], "new");
    assert_eq!(state.context_tokens, 0);
}
