use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use spore_protocol::Command;
use spore_tui::{
    ClientState,
    commands::{Action, Confirmation, Interaction, Pending},
    settings::{Effect, TAB_EXPERIMENTAL, TAB_INTERFACE, TAB_LABELS, Window},
};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn the_experimental_tab_keeps_the_other_six_tabs_in_order() {
    assert_eq!(TAB_LABELS.len(), 7, "E8");
    assert_eq!(TAB_LABELS[TAB_EXPERIMENTAL], "Experimental", "E8");
    assert_eq!(TAB_EXPERIMENTAL, 6, "E8: the new tab is last");
    assert_eq!(
        &TAB_LABELS[..6],
        [
            "General",
            "Auth & Models",
            "AI Capabilities",
            "Sandbox",
            "API Proxy",
            "Extensions"
        ],
        "E8: the older tabs keep their indices"
    );
    assert_eq!(TAB_INTERFACE, 0);
}

#[test]
fn the_yolo_key_only_fires_on_the_experimental_tab() {
    let mut window = Window {
        group: TAB_INTERFACE,
        ..Window::default()
    };
    assert!(
        !matches!(window.key(key(KeyCode::Char('y'))), Effect::Yolo),
        "E3: the key does nothing on another tab"
    );
    window.group = TAB_EXPERIMENTAL;
    assert!(matches!(window.key(key(KeyCode::Char('y'))), Effect::Yolo));
    assert!(matches!(window.key(key(KeyCode::Char('h'))), Effect::None));
}

#[test]
fn a_cancelled_confirm_sends_no_command() {
    let mut ui = Interaction::default();
    ui.confirmation = Some(Confirmation {
        prompt: "Switch YOLO for this session?".into(),
        action: Action {
            command: Command::SetYolo { on: None },
            pending: Pending::State,
        },
    });
    assert!(ui.confirm(false).is_none(), "E3: a cancel sends nothing");
    assert!(ui.confirmation.is_none(), "E3: the prompt closes");
    let _state = ClientState::default();
}
