// A spawn block must show the task text the orchestrator sent to the child.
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

fn spawn_block(state: &ClientState) -> String {
    state
        .sections()
        .into_iter()
        .find(|section| section.kind == Kind::Tool)
        .map(|section| section.text)
        .unwrap_or_default()
}

#[test]
fn a_running_spawn_shows_the_task_text() {
    let mut state = ClientState::default();
    apply(
        &mut state,
        1,
        EventKind::ToolStarted {
            id: "delegate-1".into(),
            name: "delegate".into(),
            arguments: json!({
                "action": "spawn",
                "task": "Read the parser.\nReport line numbers."
            }),
        },
    );
    let text = spawn_block(&state);
    assert!(
        text.starts_with("delegate spawn"),
        "unexpected header: {text}"
    );
    assert!(
        text.contains("Read the parser."),
        "task line missing: {text}"
    );
    assert!(
        text.contains("Report line numbers."),
        "task tail missing: {text}"
    );
}

#[test]
fn a_completed_spawn_keeps_the_task_above_the_agent_line() {
    let mut state = ClientState::default();
    apply(
        &mut state,
        1,
        EventKind::ToolStarted {
            id: "delegate-1".into(),
            name: "delegate".into(),
            arguments: json!({
                "action": "spawn",
                "task": "Read the parser."
            }),
        },
    );
    apply(
        &mut state,
        2,
        EventKind::ToolFinished {
            id: "delegate-1".into(),
            is_error: false,
            output: json!({"id": "agent-7", "status": "running"}).to_string(),
        },
    );
    let text = spawn_block(&state);
    assert!(text.contains("delegate spawn"), "header lost: {text}");
    let task = text.find("Read the parser.").expect("task text lost");
    let agent = text.find("agent-7 running").expect("agent line missing");
    assert!(task < agent, "task must stay above the agent line: {text}");
}

#[test]
fn an_idle_snapshot_does_not_replace_the_formatted_block() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({"session": "s1", "messages": []}));
    apply(
        &mut state,
        1,
        EventKind::ToolStarted {
            id: "delegate-1".into(),
            name: "delegate".into(),
            arguments: json!({
                "action": "spawn",
                "task": "Read the parser."
            }),
        },
    );
    apply(
        &mut state,
        2,
        EventKind::ToolFinished {
            id: "delegate-1".into(),
            is_error: false,
            output: json!({"id": "agent-7", "status": "running"}).to_string(),
        },
    );
    // History keeps the raw tool text and no tool call, so rebuilding the
    // transcript from it would show JSON and drop the task.
    state.accept_snapshot(json!({
        "session": "s1",
        "messages": [
            {"role": "tool", "text": "{\"id\":\"agent-7\",\"status\":\"running\"}"}
        ]
    }));
    let text = spawn_block(&state);
    assert!(text.contains("delegate spawn"), "block lost: {text}");
    assert!(text.contains("Read the parser."), "task lost: {text}");
    assert!(!text.contains("{\"id\""), "raw JSON rendered: {text}");
}
