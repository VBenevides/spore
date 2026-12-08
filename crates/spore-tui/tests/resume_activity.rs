use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_tui::{
    ClientState, Editor,
    commands::{Interaction, Mode},
};

fn open(sessions: serde_json::Value) -> (Interaction, ClientState) {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.snapshot = json!({"session":"current"});
    ui.submit("/resume", &mut state).unwrap().unwrap();
    ui.track("list".into(), spore_tui::commands::Pending::Sessions);
    ui.receive(
        &json!({"id":"list","result":{"sessions":sessions}}),
        &mut state,
    );
    (ui, state)
}

fn labels(ui: &Interaction) -> Vec<String> {
    let Mode::Picker(picker) = &ui.mode else {
        panic!("expected resume picker")
    };
    picker.items.iter().map(|item| item.label.clone()).collect()
}

#[test]
fn the_row_shows_the_last_prompt_time_instead_of_the_directory() {
    let (ui, _) = open(json!([
        {
            "id":"newer",
            "workspace":"/home/user/project",
            "path":"/home/user/.spore/sessions/newer.jsonl",
            "preview":"Fix the tests",
            "last_message_local":"2026-12-07 18:03:05",
            "messages":4,
            "pages":2,
            "current":true
        }
    ]));
    let label = &labels(&ui)[0];
    assert!(label.starts_with("2026-12-07 18:03:05"), "{label}");
    assert!(label.contains("newer"), "{label}");
    assert!(label.contains("Fix the tests"), "{label}");
    assert!(label.contains("current"), "{label}");
    assert!(!label.contains("/home/user/project"), "{label}");
    assert!(!label.contains(".jsonl"), "{label}");
}

#[test]
fn a_session_without_a_prompt_time_says_unknown() {
    let (ui, _) = open(json!([
        {
            "id":"legacy",
            "preview":"Old work",
            "last_message_local":null,
            "messages":1,
            "pages":1
        }
    ]));
    let label = &labels(&ui)[0];
    assert!(label.starts_with("unknown"), "{label}");
    assert!(label.contains("legacy"), "{label}");
}

#[test]
fn a_narrow_terminal_keeps_the_timestamp_and_identity() {
    let (ui, state) = open(json!([
        {
            "id":"newer",
            "preview":"Fix the tests",
            "last_message_local":"2026-12-07 18:03:05",
            "messages":4,
            "pages":2
        }
    ]));
    for width in [40, 60] {
        let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
        terminal
            .draw(|frame| {
                spore_tui::ui::draw_interactive(frame, &state, &Editor::default(), 0, &ui)
            })
            .unwrap();
        let content: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(content.contains("2026-12-07"), "width {width}: {content}");
        assert!(content.contains("newer"), "width {width}: {content}");
    }
}

#[test]
fn a_trash_row_keeps_its_restore_action() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.snapshot = json!({"session":"current"});
    ui.submit("/session trash", &mut state).unwrap().unwrap();
    ui.track("trash".into(), spore_tui::commands::Pending::SessionTrash);
    ui.receive(
        &json!({"id":"trash","result":{"sessions":[{"id":"gone","deleted_at":10}]}}),
        &mut state,
    );
    let label = &labels(&ui)[0];
    assert!(label.starts_with("unknown"), "{label}");
}
