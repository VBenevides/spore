//! `/api-proxy configure` opens the API Proxy tab, and its provider model is
//! chosen from the model picker instead of typed.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};
use spore_protocol::{
    Command,
    settings::{GROUP_API_PROXY, Setting, Snapshot},
};
use spore_tui::{
    ClientState,
    commands::{Interaction, Mode, Pending, PickerKind},
    settings::{Effect, TAB_LABELS, Window},
};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}
fn entry(key: &str, kind: &str, value: Value) -> Setting {
    Setting {
        key: key.into(),
        group: GROUP_API_PROXY.into(),
        kind: kind.into(),
        value,
        saved: None,
        source: "configuration".into(),
        scope: "user default".into(),
        application: "next proxy enable".into(),
        restriction: None,
        choices: spore_protocol::settings::choices(key),
        confirmation: None,
        description: String::new(),
        default: spore_protocol::settings::default_value(key),
        max_length: 256,
        order: 0,
    }
}
fn snapshot() -> Snapshot {
    Snapshot {
        revision: 1,
        entries: vec![
            entry("api_proxy.port", "number", json!(9001)),
            entry("api_proxy.provider_model", "model-route", json!("current")),
            entry("api_proxy.compatibility", "enum", json!("auto")),
            entry("api_proxy.max_body_bytes", "number", json!(16777216)),
        ],
    }
}
fn prepared() -> Interaction {
    let mut ui = Interaction::default();
    let mut window = Window::default();
    window.load(snapshot());
    window.open_group(spore_tui::settings::api_proxy_tab());
    window.selected = window
        .entries()
        .iter()
        .position(|entry| entry.key == "api_proxy.provider_model")
        .unwrap();
    ui.settings = Some(window);
    ui
}
fn open_models(ui: &mut Interaction, models: Value) {
    let mut state = ClientState::default();
    state.ready = true;
    assert!(matches!(
        ui.settings.as_mut().unwrap().key(key(KeyCode::Enter)),
        Effect::Models
    ));
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::ListModels));
    ui.track("models".into(), Pending::Models);
    ui.receive(
        &json!({"id":"models","result":{"models": models}}),
        &mut state,
    );
}

#[test]
fn configure_opens_the_api_proxy_tab() {
    assert_eq!(GROUP_API_PROXY, "API Proxy");
    assert_eq!(
        TAB_LABELS[spore_tui::settings::api_proxy_tab()],
        "API Proxy"
    );
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.ready = true;
    let action = ui
        .submit("/api-proxy configure", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(action.command, Command::GetSettings));
    assert!(ui.settings.is_some(), "the window opens with the request");
    ui.track("settings".into(), Pending::Settings);
    ui.receive(&json!({"id":"settings","result": snapshot()}), &mut state);
    let window = ui.settings.as_ref().unwrap();
    assert_eq!(
        window.group,
        spore_tui::settings::api_proxy_tab(),
        "the snapshot keeps the proxy tab"
    );
    assert_eq!(window.sections(), ["API Proxy"]);
    assert_eq!(window.entries().len(), 4, "the proxy tab lists every field");
}

#[test]
fn choosing_a_model_writes_the_proxy_route_without_a_thinking_step() {
    let mut ui = prepared();
    open_models(
        &mut ui,
        json!([{
            "provider":"claude","id":"claude-sonnet-4-5","known":true,"configured":true,
            "reasoning_efforts":["low","high"]
        }]),
    );
    let Mode::Picker(picker) = &mut ui.mode else {
        panic!("the model picker opens")
    };
    assert!(matches!(picker.kind, PickerKind::Models));
    assert_eq!(
        picker.selected, 1,
        "the first row follows the session, so the list opens below it"
    );
    picker.selected = picker
        .items
        .iter()
        .position(|choice| choice.label.contains("claude-sonnet-4-5"))
        .expect("the model is listed");
    assert!(ui.choose().is_none(), "the route needs no thinking step");
    let window = ui.settings.as_ref().unwrap();
    assert_eq!(
        window.drafts.get("api_proxy.provider_model"),
        Some(&json!("claude/claude-sonnet-4-5"))
    );
}

#[test]
fn the_route_can_still_follow_the_session_model() {
    let mut ui = prepared();
    open_models(
        &mut ui,
        json!([{"provider":"codex","id":"gpt-5.4","known":true,"configured":true}]),
    );
    let Mode::Picker(picker) = &mut ui.mode else {
        panic!("the model picker opens")
    };
    assert!(
        picker.items[0].label.contains("current"),
        "the first row follows the session: {:?}",
        picker.items[0].label
    );
    picker.selected = 0;
    assert!(ui.choose().is_none());
    let window = ui.settings.as_ref().unwrap();
    assert_eq!(
        window.drafts.get("api_proxy.provider_model"),
        Some(&json!("current"))
    );
}
