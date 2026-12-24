//! The Sandbox tab owns every execution and mount setting, so a reader does
//! not look for them among the tool capabilities.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::Value;
use spore_protocol::settings::{
    CONFIG_KEYS, Setting, Snapshot, choices, default_value, group, kind, max_length, order,
};
use spore_tui::settings::{Effect, TAB_LABELS, TAB_SANDBOX, Window};

/// The Sandbox tab owns these rows. `writable_roots` is absent on purpose: the
/// File Permissions list owns it.
const SANDBOX_KEYS: [&str; 8] = [
    "backend",
    "container_image",
    "sandbox_network",
    "sandbox_read_only_home",
    "sandbox_scan_limit",
    "read_only_roots",
    "shell_environment",
    "shell_home",
];

const PERMISSION_KEYS: [&str; 4] = [
    "permissions.deny_read",
    "permissions.deny_write",
    "permissions.allow_exceptions",
    "permissions.writable_roots",
];

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// One entry per protocol key, built from the same metadata the harness uses.
fn snapshot() -> Snapshot {
    let mut entries = CONFIG_KEYS
        .iter()
        .map(|key| Setting {
            key: (*key).into(),
            group: group(key).into(),
            value: default_value(key),
            saved: None,
            source: "default".into(),
            scope: "user default".into(),
            application: "immediate after Apply".into(),
            restriction: None,
            choices: choices(key),
            confirmation: None,
            kind: kind(key).into(),
            description: format!("{key} setting."),
            default: Value::Null,
            max_length: max_length(key),
            order: order(key),
        })
        .collect::<Vec<_>>();
    for row in PERMISSION_KEYS
        .into_iter()
        .filter(|row| row.starts_with("permissions."))
    {
        entries.push(Setting {
            key: row.into(),
            group: group(row).into(),
            value: Value::String(String::new()),
            saved: None,
            source: "default".into(),
            scope: "user default".into(),
            application: "immediate after Apply".into(),
            restriction: None,
            choices: Vec::new(),
            confirmation: None,
            kind: "list".into(),
            description: format!("{row} setting."),
            default: Value::Null,
            max_length: 4096,
            order: order(row),
        });
    }
    entries.push(Setting {
        key: "goals.manage".into(),
        group: group("goals.manage").into(),
        value: Value::Null,
        saved: None,
        source: "default".into(),
        scope: "user default".into(),
        application: "immediate after Apply".into(),
        restriction: None,
        choices: Vec::new(),
        confirmation: None,
        kind: "read-only".into(),
        description: "Goal templates.".into(),
        default: Value::Null,
        max_length: 0,
        order: order("goals.manage"),
    });
    Snapshot {
        revision: 1,
        entries,
    }
}

fn window() -> Window {
    let mut window = Window::default();
    window.load(snapshot());
    window
}

fn keys_of(window: &Window) -> Vec<String> {
    window
        .entries()
        .iter()
        .map(|entry| entry.key.clone())
        .collect()
}

/// Every key the active tab owns, across all of its sections.
fn tab_keys(window: &mut Window) -> Vec<String> {
    let mut keys = Vec::new();
    for section in window.sections() {
        window.select_section(section);
        keys.extend(keys_of(window));
    }
    keys
}

fn render(window: &Window, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| spore_tui::settings::draw(frame, window, true))
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    buffer
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>()
}

#[test]
fn sandbox_has_its_own_tab_after_the_ai_capabilities_tab() {
    assert_eq!(TAB_LABELS.len(), 7);
    assert_eq!(TAB_LABELS[5], "Extensions");
    assert_eq!(TAB_LABELS[6], "Experimental");
    assert_eq!(TAB_LABELS[2], "AI Capabilities");
    assert_eq!(TAB_LABELS[TAB_SANDBOX], "Sandbox");
    assert_eq!(TAB_LABELS[4], "API Proxy");
    let text = render(&window(), 120, 40);
    for label in TAB_LABELS {
        assert!(text.contains(label), "tab bar shows {label}");
    }
}

#[test]
fn the_sandbox_tab_owns_every_sandbox_key() {
    let mut window = window();
    window.open_group(TAB_SANDBOX);
    let keys = tab_keys(&mut window);
    for expected in SANDBOX_KEYS {
        assert!(
            keys.contains(&expected.to_string()),
            "{expected} is visible on the Sandbox tab"
        );
    }
    window.select_section("Isolation");
    let text = render(&window, 120, 40);
    assert!(text.contains("Default sandbox backend"));
    assert!(text.contains("Sandbox network"));
    assert!(text.contains("Read-only mounts"));
    assert!(text.contains("Writable project roots"));
}

#[test]
fn the_ai_capabilities_tab_no_longer_owns_sandbox_keys() {
    let mut window = window();
    window.open_group(2);
    let keys = tab_keys(&mut window);
    for sandbox in SANDBOX_KEYS {
        assert!(
            !keys.contains(&sandbox.to_string()),
            "{sandbox} left the AI Capabilities tab"
        );
    }
    for tools in ["tools", "permission_mode", "delegation_enabled"] {
        assert!(
            keys.contains(&tools.to_string()),
            "{tools} stays with the tools"
        );
    }
}

#[test]
fn the_permission_rows_live_on_the_sandbox_tab() {
    let mut window = window();
    window.open_group(TAB_SANDBOX);
    let keys = tab_keys(&mut window);
    for row in PERMISSION_KEYS {
        assert!(
            keys.contains(&row.to_string()),
            "{row} is visible on the Sandbox tab"
        );
    }
    window.select_section("File Permissions");
    let text = render(&window, 120, 40);
    assert!(text.contains("File Permissions"), "the section is named");
}

#[test]
fn the_ai_capabilities_tab_hides_the_permission_rows() {
    let mut window = window();
    window.open_group(2);
    let keys = tab_keys(&mut window);
    for row in PERMISSION_KEYS {
        assert!(
            !keys.contains(&row.to_string()),
            "{row} left the AI Capabilities tab"
        );
    }
    assert!(
        keys.contains(&"goals.manage".to_string()),
        "the goal templates stay with the tools"
    );
}

#[test]
fn the_backend_key_opens_its_editor_from_the_sandbox_tab() {
    let mut window = window();
    window.open_group(TAB_SANDBOX);
    window.select_section("Isolation");
    window.selected = window
        .entries()
        .iter()
        .position(|entry| entry.key == "backend")
        .expect("backend row");
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
    assert!(
        !window.drafts.is_empty() || window.menu.is_some(),
        "Enter opens the backend editor on the Sandbox tab"
    );
}

#[test]
fn tab_keys_move_between_the_sandbox_and_its_neighbours() {
    let mut window = window();
    window.open_group(TAB_SANDBOX);
    window.key(key(KeyCode::Left));
    assert_eq!(window.group, 2, "Left moves to AI Capabilities");
    window.key(key(KeyCode::Right));
    assert_eq!(window.group, TAB_SANDBOX);
    window.key(key(KeyCode::Right));
    assert_eq!(window.group, 4, "Right moves to API Proxy");
}
