use serde_json::{Value, json};
use spore_protocol::{
    Command,
    settings::{GROUPS, Setting, Snapshot},
};
use spore_tui::{
    ClientState,
    commands::{Interaction, Mode, PickerKind},
    settings::Window,
};

fn auth_entry(provider: &str, state: &str, order: u32) -> Setting {
    Setting {
        key: format!("auth.{provider}"),
        group: GROUPS[1].into(),
        kind: "status".into(),
        value: json!(state),
        saved: None,
        source: "credential service".into(),
        scope: "user credential".into(),
        application: "Login action".into(),
        restriction: None,
        choices: vec![],
        confirmation: None,
        description: String::new(),
        default: Value::Null,
        max_length: 64,
        order,
    }
}

fn auth_window(states: &[(&str, &str)], primary: &str) -> Window {
    let mut entries: Vec<Setting> = states
        .iter()
        .enumerate()
        .map(|(index, (provider, state))| auth_entry(provider, state, index as u32))
        .collect();
    entries.push(Setting {
        key: "default_models.primary".into(),
        group: GROUPS[1].into(),
        kind: "text".into(),
        value: json!({"provider": primary, "model": "hinted-model", "thinking": "low"}),
        saved: None,
        source: "config".into(),
        scope: "user".into(),
        application: "restart".into(),
        restriction: None,
        choices: vec![],
        confirmation: None,
        description: String::new(),
        default: Value::Null,
        max_length: 64,
        order: 99,
    });
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 1,
        entries,
    });
    window
}

fn models(ui: &mut Interaction, state: &mut ClientState, items: serde_json::Value) {
    let action = ui.submit("/model", state).unwrap().unwrap();
    ui.track("models".into(), action.pending);
    ui.receive(&json!({"id":"models","result":{"models":items}}), state);
}

fn labels(ui: &Interaction) -> Vec<String> {
    let Mode::Picker(picker) = &ui.mode else {
        return Vec::new();
    };
    picker.items.iter().map(|item| item.label.clone()).collect()
}

#[test]
fn provider_selection_lists_available_models_before_the_custom_fallback() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    models(
        &mut ui,
        &mut state,
        json!([
            {"provider":"codex","id":"zeta","label":"Codex zeta"},
            {"provider":"codex","id":"alpha","label":"Codex alpha"},
            {"provider":"codex","id":"zeta","label":"Codex zeta duplicate"},
            {"provider":"claude","id":"claude-one","label":"Claude one"}
        ]),
    );
    ui.add_model_form();
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::Providers));
    assert!(ui.choose().is_none());
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::AddModel));
    let labels = labels(&ui);
    assert_eq!(
        labels,
        ["Codex alpha", "Codex zeta", "Type a custom model ID…"]
    );
    let action = ui.choose().unwrap();
    assert!(
        matches!(&action.command, Command::AddModel { provider, model } if provider == "codex" && model == "alpha")
    );
    assert!(matches!(
        action.pending,
        spore_tui::commands::Pending::Models
    ));
}

#[test]
fn the_custom_choice_keeps_the_free_text_model_path() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    models(
        &mut ui,
        &mut state,
        json!([{"provider":"codex","id":"known","label":"Codex known"}]),
    );
    ui.add_model_form();
    ui.choose();
    ui.move_selection(1);
    assert!(ui.choose().is_none());
    assert!(matches!(&ui.mode, Mode::ModelInput { provider } if provider == "codex"));
    let action = ui.submit("custom-model", &mut state).unwrap().unwrap();
    assert!(
        matches!(&action.command, Command::AddModel { provider, model } if provider == "codex" && model == "custom-model")
    );
    assert!(ui.submit("bad model", &mut state).is_err());
}

#[test]
fn a_provider_without_known_models_goes_straight_to_the_id_editor() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    models(
        &mut ui,
        &mut state,
        json!([{"provider":"codex","id":"known","label":"Codex known"}]),
    );
    ui.add_model_form();
    ui.move_selection(1);
    assert!(ui.choose().is_none());
    assert!(matches!(&ui.mode, Mode::ModelInput { provider } if provider == "claude"));
}

#[test]
fn escape_returns_from_the_add_model_list_and_accepts_the_rail_and_search_rules() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    models(
        &mut ui,
        &mut state,
        json!([{"provider":"codex","id":"known","label":"Codex known"}]),
    );
    assert!(ui.can_add_model());
    ui.toggle_focus();
    assert!(
        ui.can_add_model(),
        "adding is available from the provider rail too"
    );
    ui.add_model_form();
    ui.choose();
    assert!(ui.back());
    assert!(
        matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::Models && p.items.len() == 1)
    );
    ui.picker_text('/');
    ui.picker_text('c');
    assert!(!ui.can_add_model(), "search typing suppresses the add key");
}

#[test]
fn adding_an_available_model_refreshes_the_picker_and_can_be_selected() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    models(
        &mut ui,
        &mut state,
        json!([{"provider":"codex","id":"known","label":"Codex known"}]),
    );
    ui.add_model_form();
    ui.choose();
    let action = ui.choose().unwrap();
    assert!(
        matches!(&action.command, Command::AddModel { provider, model } if provider == "codex" && model == "known")
    );
    ui.track("add".into(), action.pending);
    ui.receive(
        &json!({"id":"add","result":{"models":[
            {"provider":"codex","id":"known","label":"Codex known","current":true}
        ],"added":{"provider":"codex","id":"known"}}}),
        &mut state,
    );
    assert!(matches!(&ui.mode, Mode::Picker(p) if p.kind == PickerKind::Models));
    let action = ui.choose().unwrap();
    assert!(
        matches!(&action.command, Command::SelectModel { provider, model } if provider == "codex" && model == "known")
    );
}

#[test]
fn provider_selection_lists_only_authenticated_routes_and_keeps_the_hinted_one() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    models(
        &mut ui,
        &mut state,
        json!([{"provider":"codex","id":"known","label":"Codex known"}]),
    );
    ui.settings = Some(auth_window(
        &[
            ("codex", "1 account configured"),
            ("claude", "0 accounts configured"),
            ("openai", "0 accounts configured"),
            ("openai-compatible", "0 accounts configured"),
            ("anthropic", "0 accounts configured"),
            ("opencode", "0 accounts configured"),
            ("opencode-go", "0 accounts configured"),
        ],
        "claude",
    ));
    ui.add_model_form();
    let labels = labels(&ui);
    assert!(
        labels.iter().any(|label| label.contains("Codex")),
        "the authenticated route stays: {labels:?}"
    );
    assert!(
        labels.iter().any(|label| label.contains("Claude")),
        "the saved primary route stays as a hint: {labels:?}"
    );
    assert!(
        !labels.iter().any(|label| label.contains("OpenAI")),
        "a route without an account is hidden: {labels:?}"
    );
}

#[test]
fn provider_selection_keeps_every_route_when_none_has_an_account() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    models(
        &mut ui,
        &mut state,
        json!([{"provider":"codex","id":"known","label":"Codex known"}]),
    );
    ui.settings = Some(auth_window(
        &[
            ("codex", "0 accounts configured"),
            ("claude", "0 accounts configured"),
            ("openai", "0 accounts configured"),
            ("anthropic", "0 accounts configured"),
            ("opencode", "0 accounts configured"),
            ("opencode-go", "0 accounts configured"),
        ],
        "codex",
    ));
    ui.add_model_form();
    let labels = labels(&ui);
    assert!(
        labels.len() >= 2,
        "an empty list would dead-end the menu: {labels:?}"
    );
    assert!(
        labels.iter().any(|label| label.contains("Codex")),
        "{labels:?}"
    );
}
