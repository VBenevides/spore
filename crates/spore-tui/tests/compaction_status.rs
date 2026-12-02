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
    assert!(state.is_compacting());
    assert!(
        state
            .working_status(std::time::Instant::now())
            .contains("Compacting Context - 00h 00m 00s")
    );
    assert!(state.busy);
    assert_eq!(state.entries.len(), entries);
    apply(
        &mut state,
        3,
        "main",
        EventKind::ContextCompaction { active: false },
    );
    assert_eq!(state.status, "Waiting for model");
    assert!(!state.is_compacting());
    assert!(state.busy);
    assert_eq!(state.entries.len(), entries);
}

#[test]
fn manual_compaction_renders_a_live_strip_without_starting_a_turn() {
    use ratatui::{Terminal, backend::TestBackend};
    use std::time::{Duration, Instant};
    let mut state = ClientState::default();
    let entries = state.entries.len();
    apply(
        &mut state,
        1,
        "",
        EventKind::ContextCompaction { active: true },
    );
    assert!(!state.busy);
    assert!(state.active_turn.is_none());
    let later = Instant::now() + Duration::from_secs(3);
    assert!(
        state
            .working_status(later)
            .contains("Compacting Context - 00h 00m 03s")
    );
    apply(
        &mut state,
        2,
        "",
        EventKind::ContextCompaction { active: true },
    );
    assert!(
        state
            .working_status(later)
            .contains("Compacting Context - 00h 00m 03s"),
        "duplicate start must not reset the clock"
    );
    let editor = spore_tui::Editor::default();
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw(frame, &state, &editor, 0))
        .unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert_eq!(text.matches("Compacting Context -").count(), 1, "{text}");
    assert!(!text.contains("Working -"));
    assert_eq!(state.entries.len(), entries);
    apply(
        &mut state,
        3,
        "",
        EventKind::ContextCompaction { active: false },
    );
    assert!(!state.is_compacting());
    assert!(!state.busy);
    assert_eq!(state.status, "Ready");
    terminal
        .draw(|frame| spore_tui::ui::draw(frame, &state, &editor, 0))
        .unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(!text.contains("Compacting Context"));
}

#[test]
fn compaction_snapshot_restores_activity_and_disconnect_clears_it() {
    let mut state = ClientState::default();
    state.accept_snapshot(serde_json::json!({"session":"main","compacting":true}));
    assert!(state.is_compacting());
    assert!(!state.busy);
    state.disconnected();
    assert!(!state.is_compacting());
    assert_eq!(
        state.working_status(std::time::Instant::now()),
        "Disconnected"
    );
    state.accept_snapshot(serde_json::json!({"session":"main","compacting":true}));
    state.accept_snapshot(serde_json::json!({"session":"main","compacting":false}));
    assert!(!state.is_compacting());
}

#[test]
fn committed_context_size_replaces_old_usage_and_is_marked_as_estimated() {
    let mut state = ClientState::default();
    state.snapshot = serde_json::json!({"context_limit":500_000,"context_used":300_000});
    state.context_tokens = 300_000;
    apply(&mut state, 1, "main", EventKind::TurnStarted);
    apply(
        &mut state,
        2,
        "main",
        EventKind::ContextSize {
            tokens: 3_000,
            estimated: true,
        },
    );
    assert_eq!(state.context_tokens, 3_000);
    let footer = spore_tui::footer::rows(&state, 160, std::time::Instant::now()).join("\n");
    assert!(footer.contains("ctx ~3k/500k"), "{footer}");
    apply(
        &mut state,
        3,
        "side",
        EventKind::ContextSize {
            tokens: 90_000,
            estimated: true,
        },
    );
    assert_eq!(
        state.context_tokens, 3_000,
        "side context must not change the primary meter"
    );
    apply(
        &mut state,
        4,
        "main",
        EventKind::Usage {
            input_tokens: 4_000,
            output_tokens: 10,
            cache_read_tokens: 200,
            cache_write_tokens: 0,
        },
    );
    assert_eq!(state.context_tokens, 4_200);
    assert_eq!(state.snapshot["context_estimated"], false);
    state.accept_snapshot(
        serde_json::json!({"context_limit":500_000,"context_used":2_000,"context_estimated":true}),
    );
    assert_eq!(state.context_tokens, 2_000);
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
