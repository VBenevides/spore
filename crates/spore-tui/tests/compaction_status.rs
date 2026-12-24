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
        EventKind::ContextCompaction {
            active: true,
            stage: None,
        },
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
        EventKind::ContextCompaction {
            active: false,
            stage: None,
        },
    );
    assert_eq!(state.status, "Waiting for model");
    assert!(!state.is_compacting());
    assert!(state.busy);
    assert_eq!(state.entries.len(), entries);
}

#[test]
fn compaction_report_keeps_timing_and_usage_out_of_the_transcript() {
    let mut state = ClientState::default();
    apply(&mut state, 1, "main", EventKind::TurnStarted);
    let entries = state.entries.len();
    apply(
        &mut state,
        2,
        "main",
        EventKind::CompactionReport {
            elapsed_ms: 1_500,
            input_tokens: 120,
            output_tokens: 30,
            cache_read_tokens: 80,
            reused: false,
            fallback: true,
            discarded: false,
        },
    );
    let note = state.notes.back().unwrap();
    assert!(note.contains("00h 00m 01s"), "{note}");
    assert!(note.contains("120 in / 30 out"), "{note}");
    assert!(note.contains("cache read 80"), "{note}");
    assert!(note.contains("bounded fallback"), "{note}");
    assert_eq!(state.entries.len(), entries);

    apply(
        &mut state,
        3,
        "main",
        EventKind::CompactionReport {
            elapsed_ms: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            reused: true,
            fallback: false,
            discarded: false,
        },
    );
    assert_eq!(
        state.notes.back().map(String::as_str),
        Some("Applied a prepared context summary.")
    );
    apply(
        &mut state,
        4,
        "main",
        EventKind::CompactionReport {
            elapsed_ms: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            reused: false,
            fallback: false,
            discarded: true,
        },
    );
    assert_eq!(
        state.notes.back().map(String::as_str),
        Some("Discarded a stale prepared context summary.")
    );
    assert_eq!(state.entries.len(), entries);
}

#[test]
fn section_progress_updates_do_not_restart_the_compaction_clock() {
    let mut state = ClientState::default();
    apply(&mut state, 1, "main", EventKind::TurnStarted);
    apply(
        &mut state,
        2,
        "main",
        EventKind::ContextCompaction {
            active: true,
            stage: Some("preparing".into()),
        },
    );
    let later = std::time::Instant::now() + std::time::Duration::from_secs(60);
    assert!(state.working_status(later).contains("00h 01m 00s"));
    apply(
        &mut state,
        3,
        "main",
        EventKind::ContextCompaction {
            active: true,
            stage: Some("summarizing section 2 of ~4 · 25% complete".into()),
        },
    );
    let status = state.working_status(later);
    assert!(status.contains("section 2 of ~4"), "{status}");
    assert!(
        status.contains("00h 01m 00s"),
        "section changes must not reset the clock: {status}"
    );
    apply(
        &mut state,
        4,
        "main",
        EventKind::ContextCompaction {
            active: false,
            stage: Some("checkpoint ready".into()),
        },
    );
    assert!(!state.is_compacting());
}

#[test]
fn compaction_stage_is_visible_and_cleared() {
    let mut state = ClientState::default();
    apply(&mut state, 1, "main", EventKind::TurnStarted);
    apply(
        &mut state,
        2,
        "main",
        EventKind::ContextCompaction {
            active: true,
            stage: Some("waiting for summary".into()),
        },
    );
    let status = state.working_status(std::time::Instant::now());
    assert!(
        status.contains("Compacting Context (waiting for summary)"),
        "{status}"
    );
    apply(
        &mut state,
        3,
        "main",
        EventKind::ContextCompaction {
            active: false,
            stage: Some("checkpoint applied".into()),
        },
    );
    assert!(!state.is_compacting());
    assert!(state.compaction_stage().is_none());
}

#[test]
fn compaction_stage_renders_at_narrow_and_ascii_widths() {
    use ratatui::{Terminal, backend::TestBackend};
    let editor = spore_tui::Editor::default();
    for (width, colors) in [(40, false), (100, true)] {
        let mut state = ClientState::default();
        state.preferences.colors = colors;
        apply(&mut state, 1, "main", EventKind::TurnStarted);
        apply(
            &mut state,
            2,
            "main",
            EventKind::ContextCompaction {
                active: true,
                stage: Some("preparing".into()),
            },
        );
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal
            .draw(|frame| spore_tui::ui::draw(frame, &state, &editor, 0))
            .unwrap();
        if width < 60 {
            assert!(
                state
                    .working_status(std::time::Instant::now())
                    .contains("Compacting Context (preparing)")
            );
            continue;
        }
        let text = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert_eq!(
            text.matches("Compacting Context (preparing)").count(),
            1,
            "width {width}: {text}"
        );
    }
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
        EventKind::ContextCompaction {
            active: true,
            stage: None,
        },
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
        EventKind::ContextCompaction {
            active: true,
            stage: None,
        },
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
        EventKind::ContextCompaction {
            active: false,
            stage: None,
        },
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
        EventKind::ContextCompaction {
            active: true,
            stage: None,
        },
    );
    assert_eq!(state.status, previous);
    apply(
        &mut state,
        3,
        "side",
        EventKind::ContextCompaction {
            active: false,
            stage: None,
        },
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
        EventKind::ContextCompaction {
            active: false,
            stage: None,
        },
    );
    assert_eq!(state.status, "failed");
    assert!(!state.busy);
}

#[test]
fn manual_compaction_report_shows_elapsed_and_usage_once() {
    let mut state = ClientState::default();
    let notes = state.notes.len();
    apply(
        &mut state,
        1,
        "",
        EventKind::ContextCompaction {
            active: true,
            stage: Some("summarizing request 1 of 2".into()),
        },
    );
    let stage = state.compaction_stage().unwrap();
    assert!(stage.contains("request 1 of 2"), "{stage}");
    apply(
        &mut state,
        2,
        "",
        EventKind::CompactionReport {
            elapsed_ms: 1_500,
            input_tokens: 50,
            output_tokens: 10,
            cache_read_tokens: 7,
            reused: false,
            fallback: false,
            discarded: false,
        },
    );
    assert_eq!(state.notes.len(), notes + 1);
    let note = state.notes.back().unwrap();
    assert!(note.contains("00h 00m 01s"), "{note}");
    assert!(note.contains("50 in / 10 out"), "{note}");
    assert!(note.contains("cache read 7"), "{note}");
    apply(
        &mut state,
        3,
        "",
        EventKind::ContextCompaction {
            active: false,
            stage: Some("complete".into()),
        },
    );
    assert!(!state.is_compacting());
    assert!(state.compaction_stage().is_none());
    assert_eq!(state.status, "Ready");
}
