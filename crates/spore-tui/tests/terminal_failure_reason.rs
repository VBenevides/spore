use serde_json::json;
use spore_protocol::{Event, EventKind};
use spore_tui::ClientState;

#[test]
fn a_failed_turn_without_a_diagnostic_is_not_silent() {
    for text in ["", "  \n"] {
        let mut state = ClientState::default();
        state.accept_snapshot(json!({"session":"one","messages":[],"page_count":0}));
        state.submitted("work");
        for (index, kind) in [
            EventKind::TurnStarted,
            EventKind::TextDelta {
                text: "partial answer".into(),
            },
            EventKind::TurnFinished {
                text: text.into(),
                status: "failed".into(),
                prompt_id: None,
                elapsed_ms: None,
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
        assert!(!state.busy);
        assert!(
            state
                .sections()
                .iter()
                .any(|section| section.text.contains("failed without a diagnostic"))
        );
    }
}
