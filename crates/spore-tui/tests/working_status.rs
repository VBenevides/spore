use spore_protocol::{Event, EventKind};
use spore_tui::{ClientState, activity::Activity};
use std::time::{Duration, Instant};
#[test]
fn working_row_puts_elapsed_time_before_the_phase() {
    let now = Instant::now();
    let mut state = ClientState::default();
    state.submitted("prompt");
    state.activity.start(now);
    for (status, phase) in [
        ("Model running", "Waiting for Model"),
        ("Waiting for model", "Waiting for Model"),
        ("Thinking", "Thinking"),
        ("Receiving model output", "Responding"),
        ("Running read", "Running Tool (read)"),
        ("Tool completed", "Tool Completed"),
        ("Tool failed", "Tool Failed"),
        ("Compacting context", "Compacting Context"),
    ] {
        state.status = status.into();
        let row = state.working_status(now + Duration::from_secs(3));
        let idle = false;
        assert!(
            row.contains(&format!("Working - 00h 00m 03s - {phase}")),
            "{row}"
        );
        assert_eq!(row.contains("Working - "), !idle, "{row}");
    }
}

#[test]
fn tool_completion_gives_way_to_thinking_when_the_next_request_starts() {
    let mut state = ClientState::default();
    state.submitted("prompt");
    for (sequence, kind) in [
        (1, EventKind::TurnStarted),
        (
            2,
            EventKind::ToolStarted {
                id: "read-1".into(),
                name: "read".into(),
                arguments: serde_json::json!({"path":"file"}),
            },
        ),
        (
            3,
            EventKind::ToolFinished {
                id: "read-1".into(),
                is_error: false,
                output: "read output".into(),
            },
        ),
    ] {
        state
            .apply(Event {
                sequence,
                turn_id: Some("main".into()),
                kind,
            })
            .unwrap();
    }
    assert!(
        state
            .working_status(Instant::now())
            .contains("Working - 00h 00m 00s - Tool Completed")
    );
    state
        .apply(Event {
            sequence: 4,
            turn_id: Some("side".into()),
            kind: EventKind::RequestStarted {
                request_id: 1,
                purpose: "side".into(),
                prompt_sha256: None,
                tool_schema_sha256: None,
                profile: None,
                agent_backend: None,
            },
        })
        .unwrap();
    assert!(
        state
            .working_status(Instant::now())
            .contains("Working - 00h 00m 00s - Tool Completed")
    );
    state
        .apply(Event {
            sequence: 5,
            turn_id: Some("main".into()),
            kind: EventKind::RequestStarted {
                request_id: 2,
                purpose: "main".into(),
                prompt_sha256: None,
                tool_schema_sha256: None,
                profile: None,
                agent_backend: None,
            },
        })
        .unwrap();
    assert!(
        state
            .working_status(Instant::now())
            .contains("Working - 00h 00m 00s - Waiting for Model")
    );
}

fn event(state: &mut ClientState, sequence: u64, kind: EventKind) {
    state
        .apply(Event {
            sequence,
            turn_id: Some("main".into()),
            kind,
        })
        .unwrap();
}

#[test]
fn request_activity_drives_retry_switch_and_thinking_phases() {
    use spore_protocol::RequestActivity::*;
    let mut state = ClientState::default();
    state.submitted("prompt");
    event(&mut state, 1, EventKind::TurnStarted);
    for (n, (activity, phase)) in [
        (Thinking, "Thinking"),
        (Retrying, "Retrying"),
        (SwitchingAccount, "Switching Account"),
        (SwitchingModel, "Switching Model"),
        (WaitingForModel, "Waiting for Model"),
    ]
    .into_iter()
    .enumerate()
    {
        event(
            &mut state,
            n as u64 + 2,
            EventKind::RequestActivity { activity },
        );
        let row = state.working_status(Instant::now());
        let label = if matches!(phase, "Thinking" | "Waiting for Model") {
            "Working - "
        } else {
            ""
        };
        if label.is_empty() {
            assert!(row.contains(&format!("{phase} |")), "{row}");
        } else {
            assert!(
                row.contains(&format!("Working - 00h 00m 00s - {phase}")),
                "{row}"
            );
        }
        assert_eq!(row.contains("Working - "), !label.is_empty(), "{row}");
    }
}

#[test]
fn cancelling_stays_visible_until_the_turn_finishes() {
    let mut state = ClientState::default();
    state.submitted("prompt");
    event(&mut state, 1, EventKind::TurnStarted);
    state.request_cancellation();
    event(
        &mut state,
        2,
        EventKind::TextDelta {
            text: "late".into(),
        },
    );
    assert!(
        state
            .working_status(Instant::now())
            .contains("Cancelling |")
    );
}

#[test]
fn activity_uses_controlled_time_and_stops_at_terminal_outcomes() {
    let now = Instant::now();
    let mut activity = Activity::default();
    activity.start(now);
    assert_eq!(
        activity.elapsed(now + Duration::from_secs(4)),
        Duration::from_secs(4)
    );
    activity.finish(now + Duration::from_secs(5));
    assert_eq!(
        activity.elapsed(now + Duration::from_secs(50)),
        Duration::from_secs(5)
    );
    let mut state = ClientState::default();
    state.submitted("test");
    for (sequence, kind) in [
        (1, EventKind::TurnStarted),
        (2, EventKind::TextDelta { text: "x".into() }),
        (
            3,
            EventKind::ToolStarted {
                id: "a".into(),
                name: "read".into(),
                arguments: serde_json::json!({"path":"file"}),
            },
        ),
    ] {
        state
            .apply(Event {
                sequence,
                turn_id: Some("t".into()),
                kind,
            })
            .unwrap();
    }
    assert!(
        state
            .working_status(Instant::now())
            .contains("Working - 00h 00m 00s - Running Tool (read)")
    );
    state
        .apply(Event {
            sequence: 4,
            turn_id: Some("t".into()),
            kind: EventKind::TurnFinished {
                text: "x".into(),
                status: "cancelled".into(),
                prompt_id: None,
                elapsed_ms: None,
            },
        })
        .unwrap();
    assert!(!state.busy);
    assert_eq!(
        state.entries.last().unwrap().turn.as_deref(),
        Some("t"),
        "terminal answer follows tool activity"
    );
    assert!(state.working_status(Instant::now()).contains("cancelled"));
    state.submitted("again");
    state.disconnected();
    assert!(!state.busy);
}

#[test]
fn missed_turn_start_recovers_a_tool_clock_and_uses_server_elapsed_samples() {
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: Some("reattached".into()),
            kind: EventKind::ToolStarted {
                id: "tool".into(),
                name: "bash".into(),
                arguments: serde_json::json!({"command":"pwd"}),
            },
        })
        .unwrap();
    assert!(state.busy);
    assert!(state.activity.started());
    assert!(
        state
            .working_status(Instant::now())
            .contains("Working - 00h 00m 00s - Running Tool (bash)")
    );
    state
        .apply(Event {
            sequence: 2,
            turn_id: Some("reattached".into()),
            kind: EventKind::TurnElapsed { elapsed_ms: 92_000 },
        })
        .unwrap();
    assert!(
        state
            .working_status(Instant::now())
            .contains("Working - 00h 01m 32s - Running Tool (bash)")
    );
}

#[test]
fn elapsed_sample_can_recover_an_active_clock_but_cannot_restart_a_finished_turn() {
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: Some("reattached".into()),
            kind: EventKind::TurnElapsed { elapsed_ms: 92_000 },
        })
        .unwrap();
    assert!(state.busy);
    assert!(
        state
            .working_status(Instant::now())
            .contains("Working - 00h 01m 32s -")
    );
    state
        .apply(Event {
            sequence: 2,
            turn_id: Some("reattached".into()),
            kind: EventKind::TurnFinished {
                text: "done".into(),
                status: "completed".into(),
                prompt_id: None,
                elapsed_ms: Some(92_000),
            },
        })
        .unwrap();
    state
        .apply(Event {
            sequence: 3,
            turn_id: Some("reattached".into()),
            kind: EventKind::TurnElapsed { elapsed_ms: 93_000 },
        })
        .unwrap();
    assert!(!state.busy);
    // A different turn with a missed start must not reuse the stopped clock.
    state
        .apply(Event {
            sequence: 4,
            turn_id: Some("next".into()),
            kind: EventKind::ToolStarted {
                id: "next-tool".into(),
                name: "bash".into(),
                arguments: serde_json::json!({"command":"pwd"}),
            },
        })
        .unwrap();
    assert!(
        state
            .working_status(Instant::now())
            .contains("Working - 00h 00m 00s - Running Tool (bash)")
    );
}
