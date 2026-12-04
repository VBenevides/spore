use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use spore_protocol::{
    Command,
    settings::{GROUPS, Setting, Snapshot},
};
use spore_tui::{
    ClientState, Editor,
    commands::{Interaction, Pending},
    settings::{Effect, Window},
};

fn window() -> Window {
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 7,
        entries: [
            ("pinned_model", json!("auto")),
            (
                "default_models.primary",
                json!({"provider":"codex","model":"gpt-6.1-sol","thinking":"low"}),
            ),
        ]
        .into_iter()
        .enumerate()
        .map(|(order, (key, value))| Setting {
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
            default: spore_protocol::settings::default_value(key),
            max_length: 512,
            order: order as u32,
        })
        .collect(),
    });
    window.open_group(1);
    window
}

#[test]
fn pinned_row_precedes_primary_and_renders_auto() {
    let window = window();
    assert_eq!(window.sections(), ["Default Models", "Providers", "Usage"]);
    assert_eq!(window.entries()[0].key, "pinned_model");
    assert_eq!(window.entries()[1].key, "default_models.primary");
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
    assert!(text.find("Pinned Model").unwrap() < text.find("Primary").unwrap());
    assert!(text.contains("auto"));
}

#[test]
fn pinned_picker_saves_route_without_a_thinking_step_and_x_resets_it() {
    let mut ui = Interaction::default();
    ui.settings = Some(window());
    let mut state = ClientState::default();
    state.ready = true;
    assert!(matches!(
        ui.settings
            .as_mut()
            .unwrap()
            .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Effect::Models
    ));
    assert!(matches!(
        ui.submit("/model", &mut state).unwrap().unwrap().command,
        Command::ListModels
    ));
    ui.track("models".into(), Pending::Models);
    ui.receive(&json!({"id":"models","result":{"models":[{
        "provider":"codex","id":"gpt-6.1-sol","known":true,"configured":true,"reasoning_efforts":["low","high"]
    }]}}), &mut state);
    assert!(ui.choose().is_none());
    let window = ui.settings.as_mut().unwrap();
    assert_eq!(window.drafts["pinned_model"], "codex/gpt-6.1-sol");
    let Effect::Apply(update) = window.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE))
    else {
        panic!("save expected")
    };
    assert_eq!(update.changes["pinned_model"], "codex/gpt-6.1-sol");
    update.validate().unwrap();
    let mut window = self::window();
    let Effect::Apply(reset) = window.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE))
    else {
        panic!("reset expected")
    };
    assert_eq!(reset.changes["pinned_model"], Value::Null);
    reset.validate().unwrap();
}

#[test]
fn x_clears_a_default_model_slot_and_keeps_the_other_slots() {
    let mut window = self::window();
    window.selected = 1;
    let Effect::Apply(update) = window.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE))
    else {
        panic!("a default slot must clear on x")
    };
    assert_eq!(update.changes["default_models.primary"], Value::Null);
    assert!(
        !update.changes.contains_key("pinned_model"),
        "clearing one slot must leave the pinned model alone"
    );
    update.validate().unwrap();
}
