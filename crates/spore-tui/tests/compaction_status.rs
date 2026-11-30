use spore_protocol::{Event, EventKind};
use spore_tui::ClientState;

fn apply(state: &mut ClientState, sequence: u64, turn: &str, kind: EventKind) {
    state
        .apply(Event {
            sequence,
            turn_id: Some(turn.into()),
            kind,
        })
        .unwrap();
}

#[test]
fn compaction_updates_activity_without_adding_transcript_entries() {
    let mut state = ClientState::default();
    apply(&mut state, 1, "main", EventKind::TurnStarted);
    let entries = state.entries.len();
    apply(
        &mut state,
        2,
        "main",
        EventKind::ContextCompaction { active: true },
    );
    assert_eq!(state.status, "Compacting context");
    assert!(state.busy);
    assert_eq!(state.entries.len(), entries);
    apply(
        &mut state,
        3,
        "main",
        EventKind::ContextCompaction { active: false },
    );
    assert_eq!(state.status, "Waiting for model");
    assert!(state.busy);
    assert_eq!(state.entries.len(), entries);
}

#[test]
fn side_compaction_does_not_replace_primary_activity() {
    let mut state = ClientState::default();
    apply(&mut state, 1, "main", EventKind::TurnStarted);
    let previous = state.status.clone();
    apply(
        &mut state,
        2,
        "side",
        EventKind::ContextCompaction { active: true },
    );
    assert_eq!(state.status, previous);
    apply(
        &mut state,
        3,
        "side",
        EventKind::ContextCompaction { active: false },
    );
    assert_eq!(state.status, previous);
}

#[test]
fn delayed_compaction_events_do_not_replace_a_finished_status() {
    let mut state = ClientState::default();
    apply(&mut state, 1, "main", EventKind::TurnStarted);
    apply(
        &mut state,
        2,
        "main",
        EventKind::TurnFinished {
            text: String::new(),
            status: "failed".into(),
            prompt_id: None,
            elapsed_ms: None,
        },
    );
    apply(
        &mut state,
        3,
        "main",
        EventKind::ContextCompaction { active: false },
    );
    assert_eq!(state.status, "failed");
    assert!(!state.busy);
}
