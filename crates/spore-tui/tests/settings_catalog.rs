use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use spore_protocol::settings::{GROUPS, Setting, Snapshot, TOOL_CHOICES, choices};
use spore_tui::settings::{Effect, Focus, Window};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn setting(key: &str, value: Value) -> Setting {
    Setting {
        key: key.into(),
        group: GROUPS[2].into(),
        value: value.clone(),
        saved: None,
        source: "Built-in".into(),
        scope: "user default".into(),
        application: "next trusted launch".into(),
        restriction: None,
        choices: choices(key),
        confirmation: None,
        kind: if key == "tools" { "list" } else { "boolean" }.into(),
        description: "A useful skill description. Explicit invocation remains required.".into(),
        default: value,
        max_length: 512,
        order: 0,
    }
}

fn window(entries: Vec<Setting>) -> Window {
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 3,
        entries,
    });
    window.open_group(2);
    window.focus = Focus::Fields;
    window
}

fn tools(value: Value) -> Window {
    window(vec![setting("tools", value)])
}

fn skills() -> Window {
    window(vec![
        setting("skills.example.enabled", json!(true)),
        setting("skills.example.agent_visible", json!(false)),
        setting("skills.example.user_visible", json!(true)),
    ])
}

fn select_tool(window: &mut Window, name: &str) {
    window.selected = 1 + TOOL_CHOICES.iter().position(|tool| *tool == name).unwrap();
}

fn render(window: &Window, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| spore_tui::settings::draw(frame, window, true))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn toggle(window: &mut Window, name: &str) -> Value {
    select_tool(window, name);
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("tool toggles inline")
    };
    update.validate().unwrap();
    assert!(window.checks.is_none() && window.menu.is_none());
    update.changes["tools"].clone()
}

#[test]
fn tools_are_inline_grouped_rows_with_expandable_details() {
    let mut window = tools(json!(["read"]));
    let collapsed = render(&window, 120, 45);
    assert!(collapsed.contains("Core tools"));
    assert!(collapsed.contains("Optional tools"));
    assert!(collapsed.contains("[ ]"));
    assert!(collapsed.contains("[x]"));
    assert!(!collapsed.contains("Inactive"));
    assert!(!collapsed.contains("Read files and list directories"));
    assert_eq!(window.field_hits.borrow().first().unwrap().0, 0);
    assert!(
        window
            .field_hits
            .borrow()
            .iter()
            .all(|(index, _)| *index <= TOOL_CHOICES.len())
    );
    select_tool(&mut window, "read");
    assert!(matches!(window.key(key(KeyCode::Char(' '))), Effect::None));
    assert!(window.search.is_none() && window.drafts.is_empty());
    assert!(render(&window, 120, 45).contains("Read files and list directories"));
    window.key(key(KeyCode::Char(' ')));
    assert!(!render(&window, 120, 45).contains("Read files and list directories"));
}

#[test]
fn skill_is_one_row_with_independent_active_and_visibility_actions() {
    let mut window = skills();
    let text = render(&window, 120, 30);
    assert_eq!(window.field_hits.borrow().len(), 1);
    assert!(text.contains("Agent visible"));
    assert!(text.contains("User visible"));
    assert!(text.contains("[x]"));
    assert!(text.contains("[ ]"));
    window.key(key(KeyCode::Char(' ')));
    assert!(window.drafts.is_empty());
    let text = render(&window, 120, 30);
    assert!(text.contains("A useful skill description"));
    assert!(text.contains("next trusted launch"));
    let Effect::Apply(update) = window.key(key(KeyCode::Char('v'))) else {
        panic!("visibility toggles")
    };
    assert_eq!(update.changes.len(), 1);
    assert_eq!(update.changes["skills.example.agent_visible"], true);
    update.validate().unwrap();
    let mut window = skills();
    window.key(key(KeyCode::Right));
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("user visibility toggles")
    };
    assert_eq!(update.changes.len(), 1);
    assert_eq!(update.changes["skills.example.user_visible"], false);
}

#[test]
fn skill_rows_keep_focus_and_visibility_draft_markers() {
    let mut window = skills();
    let text = render(&window, 120, 30);
    assert!(text.contains(">[ ]"));
    assert!(!text.contains("example *"));
    window.key(key(KeyCode::Right));
    assert!(render(&window, 120, 30).contains(">[x]"));
    window
        .drafts
        .insert("skills.example.user_visible".into(), json!(false));
    let text = render(&window, 120, 30);
    assert!(text.contains("example *"));
    assert!(text.contains(">[ ]"));
}

#[test]
fn restricted_tool_rows_keep_unavailable_status() {
    let mut entry = setting("tools", json!(["read"]));
    entry.restriction = Some("Locked by launch configuration".into());
    let mut window = window(vec![entry]);
    select_tool(&mut window, "read");
    let text = render(&window, 120, 45);
    assert!(text.contains("[x] · Unavailable"));
    assert!(text.contains("[ ] · Unavailable"));
}

#[test]
fn optional_tools_enable_discovery_and_execution_dependencies() {
    let mut window = tools(json!(["read"]));
    assert_eq!(
        toggle(&mut window, "checks"),
        json!(["read", "bash", "jobs", "discover_tools", "checks"])
    );
    let mut window = tools(json!(["read"]));
    assert_eq!(
        toggle(&mut window, "web_search"),
        json!(["read", "discover_tools", "web_search"])
    );
}

#[test]
fn removing_bash_or_discovery_clears_dependents() {
    let mut window = tools(json!(["read", "bash", "jobs", "discover_tools", "checks"]));
    assert_eq!(
        toggle(&mut window, "bash"),
        json!(["read", "discover_tools"])
    );
    let mut window = tools(json!([
        "read",
        "discover_tools",
        "web_search",
        "ask_user_question"
    ]));
    assert_eq!(toggle(&mut window, "discover_tools"), json!(["read"]));
}

#[test]
fn profiles_remain_available_without_a_modal() {
    let mut window = tools(json!(["read"]));
    let Effect::Apply(update) = window.key(key(KeyCode::Char('p'))) else {
        panic!("profile applies")
    };
    assert_eq!(
        update.changes["tools"],
        json!([
            "read",
            "search",
            "write",
            "edit",
            "bash",
            "jobs",
            "service",
            "discover_tools",
            "ask_user_question",
            "web_search",
            "resources"
        ])
    );
    assert!(window.checks.is_none());
}

#[test]
fn restricted_tools_and_skill_visibility_cannot_be_changed() {
    let mut entry = setting("tools", json!(["read"]));
    entry.restriction = Some("Locked by launch configuration".into());
    let mut window = window(vec![entry]);
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
    assert!(matches!(window.key(key(KeyCode::Char('p'))), Effect::None));
    assert!(window.drafts.is_empty());
    let mut window = skills();
    window.snapshot.as_mut().unwrap().entries[1].restriction =
        Some("Frontmatter forbids model invocation".into());
    assert!(matches!(window.key(key(KeyCode::Char('v'))), Effect::None));
    assert!(window.drafts.is_empty());
    assert!(window.message.contains("Frontmatter"));
}

#[test]
fn expanded_catalog_scrolls_and_click_targets_use_visual_rows() {
    let mut window = tools(json!(["read"]));
    select_tool(&mut window, "resources");
    window.key(key(KeyCode::Char(' ')));
    let text = render(&window, 80, 24);
    assert!(text.contains("resources"));
    let target = window
        .field_hits
        .borrow()
        .iter()
        .find(|(index, _)| *index == window.selected)
        .unwrap()
        .1;
    let Effect::Apply(update) = window.click(target.x, target.y) else {
        panic!("scrolled row toggles")
    };
    assert_eq!(
        update.changes["tools"],
        json!(["read", "discover_tools", "resources"])
    );
}

#[test]
fn compact_catalog_and_keyboard_navigation_do_not_open_menus() {
    let mut window = tools(json!(["read"]));
    window.key(key(KeyCode::End));
    assert_eq!(window.selected, TOOL_CHOICES.len());
    window.key(key(KeyCode::Home));
    assert_eq!(window.selected, 0);
    window.key(key(KeyCode::PageDown));
    assert_eq!(window.selected, 5);
    window.key(key(KeyCode::Char(' ')));
    render(&window, 60, 20);
    assert!(!window.field_hits.borrow().is_empty());
    assert!(window.checks.is_none() && window.menu.is_none());
}

#[test]
fn current_invocation_is_separate_from_next_launch_preferences() {
    let mut active = setting("skills.example.enabled", json!(true));
    active.saved = Some(json!(false));
    let mut visibility = setting("skills.example.agent_visible", json!(false));
    visibility.saved = Some(json!(true));
    let mut access = setting("skills.example.invocation", json!("manual"));
    access.kind = "read-only".into();
    access.restriction = Some("Current runtime invocation metadata".into());
    let mut window = window(vec![active, visibility, access]);
    let collapsed = render(&window, 140, 40);
    assert!(collapsed.contains("Agent visible"));
    assert!(!collapsed.contains("User invocation"));
    assert_eq!(window.field_hits.borrow().len(), 1);
    window.key(key(KeyCode::Char(' ')));
    let expanded = render(&window, 180, 45);
    assert!(expanded.contains("Next launch: Agent visible: [ ] · User visible: [ ]"));
    assert!(expanded.contains("Current invocation: manual"));
    assert!(expanded.contains("Invocation controls do not block file reads"));
    window.key(key(KeyCode::Char('f')));
    for c in "invocation".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    let index = window
        .entries()
        .iter()
        .position(|entry| entry.key.ends_with(".invocation"))
        .unwrap();
    window.selected = index;
    window.key(key(KeyCode::Enter));
    assert_eq!(window.selected, 0);
    assert!(window.search.is_none());
}

#[test]
fn profile_field_opens_choices_and_mouse_selection_applies_a_preset() {
    for (choice, expected) in [
        (0, spore_tui::settings::ToolProfile::Default),
        (1, spore_tui::settings::ToolProfile::Minimal),
    ] {
        let mut window = tools(json!(["read"]));
        let text = render(&window, 120, 40);
        assert!(text.contains("Profile"));
        assert!(text.contains("[select]"));
        let rect = window
            .field_hits
            .borrow()
            .iter()
            .find(|(index, _)| *index == 0)
            .unwrap()
            .1;
        assert!(matches!(window.click(rect.x, rect.y), Effect::None));
        assert_eq!(window.menu.as_ref().unwrap().key, "tools.profile");
        render(&window, 120, 40);
        let rect = window
            .choice_hits
            .borrow()
            .iter()
            .find(|(index, _)| *index == choice)
            .unwrap()
            .1;
        let Effect::Apply(update) = window.click(rect.x, rect.y) else {
            panic!("profile choice applies")
        };
        assert_eq!(update.changes.len(), 1);
        assert_eq!(update.changes["tools"], json!(expected.tools()));
        update.validate().unwrap();
    }
    let mut window = tools(json!(["read"]));
    window.key(key(KeyCode::Enter));
    window.key(key(KeyCode::End));
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
    assert!(
        window.drafts.is_empty(),
        "Custom keeps individual tool choices"
    );
}

#[test]
fn profile_selection_keeps_the_existing_security_risk_warning() {
    let mut entry = setting("tools", json!(["read"]));
    entry.confirmation = Some("Changing the tool surface requires confirmation".into());
    let mut window = window(vec![entry]);
    window.key(key(KeyCode::Enter));
    window.key(key(KeyCode::Home));
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::Apply(_)));
    assert!(window.message.contains("Risk:"));
    assert!(window.message.contains("Changing the tool surface"));
    assert!(window.saving);
}

#[test]
fn skill_checkboxes_have_independent_click_targets_at_wide_and_narrow_widths() {
    for width in [80, 140] {
        for agent in [true, false] {
            let mut window = skills();
            render(&window, width, 40);
            let rect = window.field_hits.borrow()[0].1;
            let (agent_width, user_width) = if rect.width >= 42 { (16, 12) } else { (5, 5) };
            let x = rect.x + rect.width
                - if agent {
                    agent_width + user_width
                } else {
                    user_width
                };
            let Effect::Apply(update) = window.click(x, rect.y) else {
                panic!("checkbox click applies")
            };
            assert_eq!(update.changes.len(), 1);
            let field = if agent {
                "agent_visible"
            } else {
                "user_visible"
            };
            assert_eq!(update.changes[&format!("skills.example.{field}")], agent);
            update.validate().unwrap();
        }
    }
}

#[test]
fn clicking_a_skill_name_only_selects_and_saving_blocks_checkbox_changes() {
    let mut window = skills();
    render(&window, 140, 40);
    let rect = window.field_hits.borrow()[0].1;
    assert!(matches!(window.click(rect.x, rect.y), Effect::None));
    assert!(window.drafts.is_empty());
    window.saving = true;
    assert!(matches!(
        window.click(rect.x + rect.width - 12, rect.y),
        Effect::None
    ));
    assert!(window.drafts.is_empty());
}

#[test]
fn reactivating_an_inactive_skill_does_not_enable_the_other_checkbox() {
    let mut window = skills();
    window.snapshot.as_mut().unwrap().entries[0].value = json!(false);
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("agent checkbox enables")
    };
    assert_eq!(update.changes["skills.example.enabled"], true);
    assert_eq!(update.changes["skills.example.agent_visible"], true);
    assert_eq!(update.changes["skills.example.user_visible"], false);
}

#[test]
fn search_results_for_visibility_land_on_the_skill_row() {
    let mut window = skills();
    window.key(key(KeyCode::Char('f')));
    for c in "agent_visible".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    assert!(window.search.is_some());
    window.key(key(KeyCode::Enter));
    assert!(window.search.is_none());
    assert_eq!(window.selected, 0);
    assert_eq!(window.active_section(), Some("Skills"));
    render(&window, 120, 30);
    assert_eq!(window.field_hits.borrow().len(), 1);
}
