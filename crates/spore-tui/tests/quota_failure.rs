use serde_json::json;
use spore_protocol::{Event, EventKind, Page};
use spore_tui::{ClientState, sections::Kind};

fn failed_turn(with_page: bool) -> ClientState {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({"session":"one","messages":[],"page_count":0}));
    state.submitted("prompt");
    let mut kinds = vec![EventKind::TurnStarted];
    if with_page {
        kinds.push(EventKind::PageState {
            page: Page {
                index: 0,
                prompt_id: 2,
                archived: Some(false),
                favorite: false,
                detached: false,
            },
            total: 1,
        });
    }
    kinds.push(EventKind::TurnFinished {
        text: "openai/gpt-4.1: the quota ended".into(),
        status: "failed".into(),
        prompt_id: Some(2),
        elapsed_ms: Some(4_000),
    });
    for (sequence, kind) in kinds.into_iter().enumerate() {
        state
            .apply(Event {
                sequence: sequence as u64 + 1,
                turn_id: Some("turn".into()),
                kind,
            })
            .unwrap();
    }
    state
}

#[test]
fn a_quota_failure_does_not_block_the_next_prompt() {
    let mut state = failed_turn(false);
    assert!(!state.busy);
    state.submitted("next prompt");
    assert!(state.busy);
    assert!(
        state
            .entries
            .iter()
            .any(|entry| entry.text == "next prompt")
    );
}

#[test]
fn a_failed_turn_shows_its_error_and_a_stopped_timer() {
    for with_page in [true, false] {
        let state = failed_turn(with_page);
        let sections = state.sections();
        assert!(
            sections.iter().any(|s| s.text.contains("the quota ended")),
            "error missing (page={with_page})"
        );
        assert_eq!(
            sections.iter().filter(|s| s.kind == Kind::Timer).count(),
            1,
            "timer missing (page={with_page})"
        );
    }
}

fn run(kinds: Vec<EventKind>) -> ClientState {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({"session":"one","messages":[],"page_count":0}));
    state.submitted("prompt");
    for (sequence, kind) in kinds.into_iter().enumerate() {
        state
            .apply(Event {
                sequence: sequence as u64 + 1,
                turn_id: Some("turn".into()),
                kind,
            })
            .unwrap();
    }
    state
}

fn finish() -> EventKind {
    EventKind::TurnFinished {
        text: "openai/gpt-4.1: the quota ended".into(),
        status: "failed".into(),
        prompt_id: Some(2),
        elapsed_ms: Some(4_000),
    }
}

#[test]
fn a_quota_failure_after_partial_output_replaces_the_text_with_the_error() {
    let mut state = run(vec![
        EventKind::TurnStarted,
        EventKind::TextDelta {
            text: "partial answer".into(),
        },
        finish(),
    ]);
    assert!(!state.busy);
    let sections = state.sections();
    // A failed turn shows its reason in place of the streamed text.
    assert!(sections.iter().all(|s| !s.text.contains("partial answer")));
    assert!(sections.iter().any(|s| s.text.contains("the quota ended")));
    assert_eq!(sections.iter().filter(|s| s.kind == Kind::Timer).count(), 1);
    state.submitted("next");
    assert!(state.busy);
}

#[test]
fn a_quota_failure_after_a_discarded_retry_shows_the_error_and_a_timer() {
    let state = run(vec![
        EventKind::TurnStarted,
        EventKind::TextDelta {
            text: "first try".into(),
        },
        EventKind::ResponseDiscarded {
            text_bytes: 9,
            reasoning_bytes: 0,
        },
        EventKind::Notice {
            message: "Retrying the request".into(),
        },
        finish(),
    ]);
    assert!(!state.busy);
    let sections = state.sections();
    assert!(sections.iter().all(|s| !s.text.contains("first try")));
    assert!(sections.iter().any(|s| s.text.contains("the quota ended")));
    assert_eq!(sections.iter().filter(|s| s.kind == Kind::Timer).count(), 1);
}
