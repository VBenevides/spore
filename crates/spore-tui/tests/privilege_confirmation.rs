use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;
use spore_protocol::settings::{Setting, Snapshot};
use spore_tui::settings::{Effect, Window};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn backend(confirmation: Option<&str>) -> Setting {
    Setting {
        key: "backend".into(),
        group: "Execution & sandbox".into(),
        value: json!("bubblewrap"),
        saved: None,
        source: "active".into(),
        scope: "user".into(),
        application: "new launch".into(),
        restriction: None,
        choices: vec![json!("bubblewrap"), json!("none")],
        confirmation: confirmation.map(str::to_owned),
        kind: "enum".into(),
        description: "Execution sandbox.".into(),
        default: json!("bubblewrap"),
        max_length: 16,
        order: 2,
    }
}

fn render(window: &Window) -> String {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 32)).unwrap();
    terminal
        .draw(|frame| spore_tui::settings::draw(frame, window, true))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect()
}

#[test]
fn server_described_risky_changes_apply_immediately_and_keep_the_risk_visible() {
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 4,
        entries: vec![backend(Some(
            "Disabling isolation exposes host files and network. Applies on the next trusted launch.",
        ))],
    });
    window.group = 4;
    window.drafts.insert("backend".into(), json!("none"));
    let Effect::Apply(update) = window.key(key(KeyCode::Char('a'))) else {
        panic!("risky drafts apply without a review modal")
    };
    assert_eq!(update.revision, 4);
    assert_eq!(update.changes["backend"], "none");
    assert!(window.saving);
    assert!(
        window
            .message
            .contains("Disabling isolation exposes host files"),
        "the message keeps the risk text: {}",
        window.message
    );
    let text = render(&window);
    assert!(text.contains("Disabling isolation exposes host files"));
    assert!(!text.contains("Review privilege defaults"));

    window.saving = false;
    window.message = "Rejected by server".into();
    assert!(
        !window.drafts.is_empty(),
        "drafts survive a server rejection"
    );
}

#[test]
fn harmless_preferences_apply_without_a_risk_message() {
    let mut window = Window::default();
    window
        .drafts
        .insert("interface.colors".into(), json!(false));
    let Effect::Apply(update) = window.key(key(KeyCode::Char('a'))) else {
        panic!("harmless drafts apply immediately")
    };
    assert_eq!(update.changes["interface.colors"], false);
    assert!(!window.message.starts_with("Risk:"));
    let text = render(&window);
    assert!(!text.contains("Review privilege defaults"));
}
