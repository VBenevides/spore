use spore_protocol::{Event, EventKind};
use spore_tui::ClientState;

#[test]
fn retry_discards_only_the_failed_attempt_and_preserves_earlier_unicode_output() {
    let mut state = ClientState::default();
    for (index, kind) in [
        EventKind::TurnStarted,
        EventKind::TextDelta {
            text: "earlier 🦀\n".into(),
        },
        EventKind::ReasoningDelta {
            text: "earlier reasoning 🦀\n".into(),
        },
        EventKind::TextDelta {
            text: "failed answer 🦀".into(),
        },
        EventKind::ReasoningDelta {
            text: "failed reasoning 🦀".into(),
        },
        EventKind::ResponseDiscarded {
            text_bytes: "failed answer 🦀".len(),
            reasoning_bytes: "failed reasoning 🦀".len(),
        },
    ]
    .into_iter()
    .enumerate()
    {
        state
            .apply(Event {
                sequence: index as u64 + 1,
                turn_id: Some("turn".into()),
                kind,
            })
            .unwrap();
    }
    assert_eq!(state.transcript.text("turn"), Some("earlier 🦀\n"));
    assert_eq!(
        state
            .entries
            .iter()
            .filter(|e| e.role == "thinking")
            .map(|e| e.text.as_str())
            .collect::<String>(),
        "earlier reasoning 🦀\n"
    );
    state
        .apply(Event {
            sequence: 7,
            turn_id: Some("turn".into()),
            kind: EventKind::TextDelta {
                text: "recovered".into(),
            },
        })
        .unwrap();
    assert_eq!(state.transcript.text("turn"), Some("earlier 🦀\nrecovered"));
    assert!(state.busy);
}

#[test]
fn retry_for_a_side_turn_does_not_rewind_the_main_response() {
    let mut state = ClientState::default();
    for (sequence, turn, kind) in [
        (1, "main", EventKind::TurnStarted),
        (
            2,
            "main",
            EventKind::TextDelta {
                text: "main response".into(),
            },
        ),
        (
            3,
            "main",
            EventKind::ReasoningDelta {
                text: "main reasoning".into(),
            },
        ),
        (
            4,
            "side",
            EventKind::TextDelta {
                text: "side 🦀".into(),
            },
        ),
        (
            5,
            "side",
            EventKind::ReasoningDelta {
                text: "side reasoning".into(),
            },
        ),
        (
            6,
            "side",
            EventKind::ResponseDiscarded {
                text_bytes: usize::MAX,
                reasoning_bytes: usize::MAX,
            },
        ),
    ] {
        state
            .apply(Event {
                sequence,
                turn_id: Some(turn.into()),
                kind,
            })
            .unwrap();
    }
    assert_eq!(state.transcript.text("main"), Some("main response"));
    assert_eq!(state.transcript.text("side"), Some(""));
    assert!(
        state
            .entries
            .iter()
            .any(|e| e.role == "thinking" && e.text == "main reasoning")
    );
    assert!(
        !state
            .entries
            .iter()
            .any(|e| e.role == "thinking" && e.text == "side reasoning")
    );
}

#[test]
fn malformed_discard_counts_cannot_panic_at_a_utf8_boundary_or_rewrite_finished_turns() {
    let mut transcript = spore_protocol::Transcript::default();
    transcript.delta("turn", "🦀");
    transcript.discard("turn", 1);
    assert_eq!(transcript.text("turn"), Some(""));
    transcript.finish("turn", "complete 🦀");
    transcript.discard("turn", usize::MAX);
    assert_eq!(transcript.text("turn"), Some("complete 🦀"));
}
