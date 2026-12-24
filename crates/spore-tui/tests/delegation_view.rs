use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_tui::ClientState;

#[test]
fn delegation_view_lists_agents_and_closes_when_none_remain() {
    let mut state = ClientState::default();
    let snapshot = json!({
        "session": "session",
        "delegation": {
            "enabled": true,
            "max_subagents": 2,
            "agents": [
                {
                    "id": "agent-1",
                    "task": "Audit the parser",
                    "status": "running",
                    "started": 1,
                    "output": "reading files\nfound a case",
                    "error": null
                },
                {
                    "id": "agent-2",
                    "task": "Add a regression test",
                    "status": "completed",
                    "started": 2,
                    "output": "done",
                    "error": null
                }
            ]
        },
        "messages": []
    });
    state.accept_snapshot(snapshot);
    assert_eq!(state.agents.len(), 2);
    assert_eq!(state.agents[0].task, "Audit the parser");
    state.show_agents = true;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::task_panel::draw_agents(
                frame,
                &state.agents,
                0,
                spore_tui::theme::Theme::current(true),
            )
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
    assert!(text.contains("agent-1"), "{text}");
    assert!(text.contains("Audit the parser"), "{text}");
    assert!(text.contains("completed"), "{text}");
    assert!(text.contains("found a case"), "{text}");
    assert!(text.contains("inspect and apply"), "{text}");

    state.accept_snapshot(
        json!({"session": "session", "delegation": {"agents": []}, "messages": []}),
    );
    assert!(state.agents.is_empty());
    assert!(!state.show_agents);
}
