use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_protocol::{Event, EventKind, tasks::*};
use spore_tui::ClientState;

fn board() -> Board {
    Board {
        session_id: "session".into(),
        revision: 2,
        phases: vec![Phase {
            name: "Build".into(),
            tasks: vec![
                Task {
                    title: "Inspect source".into(),
                    status: Status::Completed,
                    evidence: Some("Tests passed".into()),
                },
                Task {
                    title: "Run checks".into(),
                    status: Status::Active,
                    evidence: None,
                },
            ],
        }],
    }
}
#[test]
fn panel_preserves_evidence_and_actions_at_all_supported_sizes() {
    for (width, height) in [(120, 35), (80, 24), (60, 20), (45, 16)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                spore_tui::task_panel::draw(
                    frame,
                    &board(),
                    0,
                    spore_tui::theme::Theme::current(true),
                )
            })
            .unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(text.contains("Tests passed"));
        assert!(text.contains("[>] Run checks"));
        assert!(text.contains("close"));
    }
}
#[test]
fn stale_boards_cannot_replace_newer_or_cross_session_metadata() {
    let mut state = ClientState::default();
    state.snapshot = json!({"session":"session"});
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::TasksState { board: board() },
        })
        .unwrap();
    let mut old = board();
    old.revision = 1;
    state
        .apply(Event {
            sequence: 2,
            turn_id: None,
            kind: EventKind::TasksState { board: old },
        })
        .unwrap();
    assert_eq!(state.tasks.as_ref().unwrap().revision, 2);
    let mut foreign = board();
    foreign.session_id = "other".into();
    state
        .apply(Event {
            sequence: 3,
            turn_id: None,
            kind: EventKind::TasksState { board: foreign },
        })
        .unwrap();
    assert_eq!(state.tasks.as_ref().unwrap().session_id, "session");
    state.accept_snapshot(json!({"session":"other"}));
    assert!(state.tasks.is_none());
    assert!(!state.show_tasks);
}
