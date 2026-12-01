use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use spore_protocol::{
    Command,
    settings::{DEFAULT_MODEL_KEYS, GROUPS, Setting, Snapshot},
};
use spore_tui::{
    ClientState, Editor,
    commands::{Interaction, Mode, Pending, PickerKind},
    settings::{Effect, Window},
};

fn entry(key: &str, value: Value, order: u32) -> Setting {
    Setting {
        key: key.into(),
        group: GROUPS[1].into(),
        kind: spore_protocol::settings::kind(key).into(),
        value,
        saved: None,
        source: "configuration".into(),
        scope: "user default".into(),
        application: "new launch".into(),
        restriction: None,
        choices: vec![],
        confirmation: None,
        description: String::new(),
        default: Value::Null,
        max_length: 256,
        order,
    }
}
fn window() -> Window {
    let mut entries = vec![
        entry("provider", json!("codex"), 0),
        entry("model", json!("gpt-6.1-sol"), 1),
        entry("reasoning_effort", json!("low"), 2),
        entry("fallback", json!(null), 3),
        entry("default_models", json!(null), 4),
    ];
    let routes = [
        json!({"provider":"codex","model":"gpt-6.1-sol","thinking":"low"}),
        json!({"provider":"claude","model":"claude-opus-4-6","thinking":"max"}),
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Null,
    ];
    entries.extend(
        DEFAULT_MODEL_KEYS
            .into_iter()
            .zip(routes)
            .enumerate()
            .map(|(index, (key, value))| entry(key, value, index as u32)),
    );
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 7,
        entries,
    });
    window.open_group(1);
    window
}

#[test]
fn settings_show_seven_combined_rows_instead_of_provider_model_and_reasoning() {
    let window = window();
    assert_eq!(window.sections(), ["Default Models", "Providers", "Usage"]);
    assert_eq!(
        window
            .entries()
            .iter()
            .map(|entry| entry.key.as_str())
            .collect::<Vec<_>>(),
        DEFAULT_MODEL_KEYS
    );
    let mut ui = Interaction::default();
    ui.settings = Some(window);
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(
                frame,
                &ClientState::default(),
                &Editor::default(),
                0,
                &ui,
            )
        })
        .unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    for label in [
        "Primary",
        "Secondary",
        "Tertiary",
        "Quaternary",
        "Quinary",
        "Senary",
        "Septenary",
        "codex/gpt-6.1-sol - low",
    ] {
        assert!(text.contains(label), "missing {label}");
    }
}

#[test]
fn choosing_a_default_route_then_thinking_saves_a_draft_without_switching_the_session() {
    let mut ui = Interaction::default();
    ui.settings = Some(window());
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({"provider":"claude", "model":"active-model", "reasoning_effort":"low"});
    assert!(matches!(
        ui.settings
            .as_mut()
            .unwrap()
            .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Effect::Models
    ));
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::ListModels));
    ui.track("models".into(), Pending::Models);
    ui.receive(&json!({"id":"models","result":{"models":[{
        "provider":"codex","id":"gpt-6.1-sol","known":true,"configured":true,"reasoning_efforts":["low","high"]
    }]}}), &mut state);
    assert!(ui.choose().is_none());
    let Mode::Picker(picker) = &mut ui.mode else {
        panic!("thinking picker expected")
    };
    assert!(matches!(picker.kind, PickerKind::DefaultThinking));
    picker.selected = picker
        .items
        .iter()
        .position(|item| item.label == "high")
        .unwrap();
    assert!(ui.choose().is_none());
    assert_eq!(state.snapshot["provider"], "claude");
    assert_eq!(state.snapshot["model"], "active-model");
    let window = ui.settings.as_mut().unwrap();
    assert_eq!(
        window.drafts["default_models.primary"],
        json!({"provider":"codex","model":"gpt-6.1-sol","thinking":"high"})
    );
    let Effect::Apply(update) = window.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE))
    else {
        panic!("save expected")
    };
    assert_eq!(update.revision, 7);
    assert_eq!(
        update.changes.len(),
        DEFAULT_MODEL_KEYS.len(),
        "migration must preserve every displayed slot"
    );
    assert_eq!(
        update.changes["default_models.secondary"]["thinking"],
        "max"
    );
    assert!(update.changes["default_models.tertiary"].is_null());
    update.validate().unwrap();
}

#[test]
fn restoring_a_slot_clears_only_that_slot_and_materializes_legacy_defaults() {
    let mut window = window();
    window.selected = 1;
    window.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    let Effect::Apply(update) = window.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE))
    else {
        panic!("save expected")
    };
    assert!(update.changes["default_models.secondary"].is_null());
    assert_eq!(
        update.changes["default_models.primary"]["model"],
        "gpt-6.1-sol"
    );
}
