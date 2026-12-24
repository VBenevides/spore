use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use spore_protocol::settings::{GROUP_API_PROXY, Setting, Snapshot};
use spore_tui::settings::{Effect, TAB_LABELS, Window};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}
fn setting(
    key: &str,
    kind: &str,
    value: Value,
    saved: Option<Value>,
    restriction: Option<&str>,
) -> Setting {
    Setting {
        key: key.into(),
        group: GROUP_API_PROXY.into(),
        value,
        saved,
        source: "test".into(),
        scope: "user default".into(),
        application: "next proxy enable".into(),
        restriction: restriction.map(str::to_owned),
        choices: spore_protocol::settings::choices(key),
        confirmation: None,
        kind: kind.into(),
        description: format!("{key} setting."),
        default: spore_protocol::settings::default_value(key),
        max_length: spore_protocol::settings::max_length(key),
        order: 0,
    }
}
fn window(restriction: Option<&str>) -> Window {
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 3,
        entries: vec![
            setting(
                "api_proxy.port",
                "number",
                json!(9001),
                Some(json!(9002)),
                restriction,
            ),
            setting(
                "api_proxy.provider_model",
                "model-route",
                json!("current"),
                None,
                restriction,
            ),
            setting(
                "api_proxy.compatibility",
                "enum",
                json!("auto"),
                None,
                restriction,
            ),
        ],
    });
    window.group = spore_tui::settings::api_proxy_tab();
    window.section = 0;
    window.selected = 0;
    select(&mut window, "api_proxy.port");
    window
}
fn select(window: &mut Window, key: &str) {
    window.selected = window
        .entries()
        .iter()
        .position(|entry| entry.key == key)
        .expect(key);
}
fn render(window: &Window) -> String {
    let mut terminal = Terminal::new(TestBackend::new(110, 28)).unwrap();
    terminal
        .draw(|frame| spore_tui::settings::draw(frame, window, true))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn proxy_tab_has_a_label_navigation_and_shared_validation() {
    assert_eq!(
        TAB_LABELS[spore_tui::settings::api_proxy_tab()],
        "API Proxy"
    );
    let mut window = window(None);
    assert!(render(&window).contains("API Proxy"));
    assert!(render(&window).contains("Provider compatibility"));
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
    window.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    for digit in "9010".chars() {
        window.key(key(KeyCode::Char(digit)));
    }
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("valid proxy port must apply")
    };
    assert_eq!(update.changes["api_proxy.port"], json!(9010));
    assert!(update.validate().is_ok());
    window.saving = false;
    let mut invalid = spore_protocol::settings::Update {
        revision: 3,
        changes: Default::default(),
    };
    invalid.changes.insert("api_proxy.port".into(), json!(0));
    assert!(invalid.validate().is_err());
}

#[test]
fn proxy_tab_provider_model_opens_the_model_picker() {
    let mut window = window(None);
    select(&mut window, "api_proxy.provider_model");
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::Models));
    select(&mut window, "api_proxy.compatibility");
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
    assert!(window.menu.is_some(), "compatibility lists its choices");
}

#[test]
fn proxy_tab_enum_reset_and_active_edit_lock_are_consistent() {
    let mut window = window(None);
    select(&mut window, "api_proxy.compatibility");
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
    window.key(key(KeyCode::Down));
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("choosing a compatibility applies it")
    };
    assert_eq!(update.changes["api_proxy.compatibility"], json!("openai"));
    window.saving = false;
    select(&mut window, "api_proxy.port");
    window.key(key(KeyCode::Char('r')));
    let Effect::Apply(update) = window.key(key(KeyCode::Char('a'))) else {
        panic!("reset applies")
    };
    assert_eq!(update.changes["api_proxy.port"], Value::Null);
    let mut locked = window_with_lock();
    assert!(matches!(locked.key(key(KeyCode::Enter)), Effect::None));
    assert!(locked.message.contains("Disable the API proxy"));
}
fn window_with_lock() -> Window {
    window(Some("Disable the API proxy before edits"))
}

#[test]
fn proxy_tab_cancels_edits_without_changing_saved_values() {
    let mut window = window(None);
    window.key(key(KeyCode::Enter));
    window.key(key(KeyCode::Char('1')));
    window.key(key(KeyCode::Esc));
    assert!(matches!(window.key(key(KeyCode::Char('a'))), Effect::None));
    let port = window
        .entries()
        .into_iter()
        .find(|entry| entry.key == "api_proxy.port")
        .unwrap();
    assert_eq!(port.saved, Some(json!(9002)));
}
