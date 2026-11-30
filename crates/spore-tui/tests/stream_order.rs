use serde_json::json;
use spore_protocol::{Event, EventKind};
use spore_tui::{ClientState, sections::Kind};

fn apply(state: &mut ClientState, sequence: u64, kind: EventKind) {
    state
        .apply(Event {
            sequence,
            turn_id: Some("main".into()),
            kind,
        })
        .unwrap();
}

#[test]
fn streamed_answer_is_below_tools_before_and_after_completion() {
    let mut state = ClientState::default();
    state.submitted("prompt");
    apply(&mut state, 1, EventKind::TurnStarted);
    apply(
        &mut state,
        2,
        EventKind::ReasoningDelta {
            text: "Thinking first".into(),
        },
    );
    apply(
        &mut state,
        3,
        EventKind::ToolStarted {
            id: "read-1".into(),
            name: "read".into(),
            arguments: json!({"path":"file"}),
        },
    );
    apply(
        &mut state,
        4,
        EventKind::ToolFinished {
            id: "read-1".into(),
            is_error: false,
            output: "tool output".into(),
        },
    );
    apply(
        &mut state,
        5,
        EventKind::TextDelta {
            text: "Final ".into(),
        },
    );
    let sections = state.sections();
    let tool = sections.iter().position(|s| s.kind == Kind::Tool).unwrap();
    let answer = sections.iter().position(|s| s.text == "Final ").unwrap();
    assert!(answer > tool, "streaming answer must already follow tools");
    apply(
        &mut state,
        6,
        EventKind::TextDelta {
            text: "answer".into(),
        },
    );
    let streaming: Vec<_> = state
        .sections()
        .into_iter()
        .filter(|s| !s.text.is_empty())
        .collect();
    assert_eq!(streaming.last().unwrap().text, "Final answer");
    apply(
        &mut state,
        7,
        EventKind::TurnFinished {
            text: "Final answer".into(),
            status: "completed".into(),
            prompt_id: None,
            elapsed_ms: None,
        },
    );
    let finished: Vec<_> = state
        .sections()
        .into_iter()
        .filter(|s| !s.text.is_empty())
        .collect();
    assert_eq!(
        streaming
            .iter()
            .map(|s| (&s.kind, &s.text))
            .collect::<Vec<_>>(),
        finished
            .iter()
            .map(|s| (&s.kind, &s.text))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        finished.iter().filter(|s| s.text == "Final answer").count(),
        1
    );
    assert!(
        finished
            .iter()
            .any(|s| s.kind == Kind::Thinking && s.text == "Thinking first")
    );
}

#[test]
fn failed_answer_does_not_relabel_or_move_the_thinking_block() {
    let mut state = ClientState::default();
    apply(&mut state, 1, EventKind::TurnStarted);
    apply(
        &mut state,
        2,
        EventKind::ReasoningDelta {
            text: "Reasoning".into(),
        },
    );
    apply(
        &mut state,
        3,
        EventKind::TextDelta {
            text: "Partial answer".into(),
        },
    );
    apply(
        &mut state,
        4,
        EventKind::TurnFinished {
            text: "provider failed".into(),
            status: "failed".into(),
            prompt_id: None,
            elapsed_ms: None,
        },
    );
    let sections = state.sections();
    assert!(
        sections
            .iter()
            .any(|s| s.kind == Kind::Thinking && s.text == "Reasoning")
    );
    assert_eq!(sections.last().unwrap().kind, Kind::Error);
    assert_eq!(sections.last().unwrap().text, "provider failed");
}
