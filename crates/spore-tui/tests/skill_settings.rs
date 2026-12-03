use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;
use spore_protocol::settings::{Setting, Snapshot};
use spore_tui::settings::{Effect, Focus, TAB_LABELS, Window};

#[test]
fn skills_have_a_section_and_independent_boolean_controls() {
    let entries = [
        ("enabled", true),
        ("agent_visible", false),
        ("user_visible", true),
    ]
    .into_iter()
    .map(|(field, value)| Setting {
        key: format!("skills.todo-solver.{field}"),
        group: "AI Capabilities".into(),
        value: json!(value),
        saved: None,
        source: "Built-in".into(),
        scope: "user default".into(),
        application: "next trusted launch".into(),
        restriction: None,
        choices: vec![],
        kind: "boolean".into(),
        description: "A bundled skill. Visibility grants no execution authority.".into(),
        default: json!(value),
        max_length: 64,
        order: u32::from(field == "agent_visible"),
        confirmation: None,
    })
    .collect();
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 7,
        entries,
    });
    window.open_group(2);
    assert_eq!(TAB_LABELS[2], "AI Capabilities");
    assert_eq!(window.sections(), ["Skills"]);
    window.select_section("Skills");
    window.focus = Focus::Fields;
    window.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    let Effect::Apply(update) = window.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("Enter toggles the user-visible checkbox");
    };
    assert_eq!(update.changes["skills.todo-solver.user_visible"], false);
    assert!(
        !update
            .changes
            .contains_key("skills.todo-solver.agent_visible")
    );
    update.validate().unwrap();
}
