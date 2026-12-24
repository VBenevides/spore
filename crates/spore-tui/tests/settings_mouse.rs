use std::cell::RefCell;

use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use serde_json::{Value, json};
use spore_protocol::settings::{
    GROUP_INTERFACE, GROUP_SANDBOX, GROUPS, Setting, Snapshot, THEME_CHOICES, TOOL_CHOICES,
};
use spore_tui::settings::{Effect, Focus, Window};

fn setting(key: &str, group: &str, kind: &str, value: Value, options: Vec<Value>) -> Setting {
    Setting {
        key: key.into(),
        group: group.into(),
        value: value.clone(),
        saved: None,
        source: "default".into(),
        scope: "user".into(),
        application: "new trusted launch".into(),
        restriction: None,
        choices: options,
        confirmation: None,
        kind: kind.into(),
        description: format!("{key} setting."),
        default: value,
        max_length: 4096,
        order: spore_protocol::settings::order(key),
    }
}

fn choices(names: &[&str]) -> Vec<Value> {
    names.iter().map(|name| json!(name)).collect()
}

fn load_window(entries: Vec<Setting>) -> Window {
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 5,
        entries,
    });
    window
}

fn draw(window: &Window) {
    draw_at(window, 120, 32);
}

fn draw_at(window: &Window, width: u16, height: u16) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| spore_tui::settings::draw(frame, window, true))
        .unwrap();
}

fn hit(hits: &RefCell<Vec<(usize, Rect)>>, index: usize) -> Rect {
    hits.borrow()
        .iter()
        .find(|(hit_index, _)| *hit_index == index)
        .map(|(_, rect)| *rect)
        .unwrap_or_else(|| panic!("missing hit target {index}"))
}

fn entry_index(window: &Window, key: &str) -> usize {
    window
        .entries()
        .iter()
        .position(|entry| entry.key == key)
        .unwrap_or_else(|| panic!("missing entry {key}"))
}

fn all_groups() -> Vec<Setting> {
    vec![
        setting("model", GROUPS[1], "text", json!("gpt-5"), vec![]),
        setting("auth.codex", GROUPS[1], "status", json!("present"), vec![]),
        setting(
            "tools",
            GROUPS[2],
            "list",
            json!(["read"]),
            choices(&TOOL_CHOICES),
        ),
        setting(
            "backend",
            GROUP_SANDBOX,
            "enum",
            json!("bubblewrap"),
            choices(&["bubblewrap", "none"]),
        ),
        setting(
            "interface.colors",
            GROUP_INTERFACE,
            "boolean",
            json!(true),
            vec![],
        ),
        setting(
            "interface.theme",
            GROUP_INTERFACE,
            "enum",
            json!("dark"),
            choices(&THEME_CHOICES),
        ),
        setting(
            "compact_threshold_percent",
            GROUPS[5],
            "number",
            json!(80),
            vec![],
        ),
    ]
}

#[test]
fn clicking_each_tab_switches_group_and_resets_the_pane_state() {
    let mut window = load_window(all_groups());
    draw(&window);
    for index in 0..spore_tui::settings::TAB_LABELS.len() {
        let rect = hit(&window.tab_hits, index);
        assert!(matches!(window.click(rect.x, rect.y), Effect::None));
        assert_eq!(window.group, index, "tab {index} click switches group");
        draw(&window);
    }
    window.section = 1;
    window.selected = 1;
    window.focus = Focus::Sections;
    let rect = hit(&window.tab_hits, 0);
    assert!(matches!(window.click(rect.x, rect.y), Effect::None));
    assert_eq!(window.group, 0);
    assert_eq!(window.section, 0);
    assert_eq!(window.selected, 0);
    assert_eq!(window.focus, Focus::Fields);
}

#[test]
fn clicking_a_section_rail_row_selects_that_section() {
    let mut window = load_window(vec![
        setting(
            "tools",
            GROUPS[2],
            "list",
            json!(["read"]),
            choices(&TOOL_CHOICES),
        ),
        setting(
            "compact_threshold_percent",
            GROUPS[2],
            "number",
            json!(80),
            Vec::new(),
        ),
    ]);
    window.group = 2;
    window.section = 1;
    draw(&window);
    assert_eq!(window.sections(), vec!["Compaction", "Tools"]);
    let rect = hit(&window.rail_hits, 0);
    assert!(matches!(window.click(rect.x, rect.y), Effect::None));
    assert_eq!(window.section, 0);
    assert_eq!(window.selected, 0);
    assert_eq!(window.focus, Focus::Fields);
    assert_eq!(window.entries()[0].key, "compact_threshold_percent");
}

#[test]
fn clicking_a_boolean_field_toggles_its_draft_on_the_first_click() {
    let mut window = load_window(vec![setting(
        "interface.colors",
        GROUPS[3],
        "boolean",
        json!(true),
        vec![],
    )]);
    window.group = 0;
    draw(&window);
    let index = entry_index(&window, "interface.colors");
    let rect = hit(&window.field_hits, index);
    let Effect::Apply(update) = window.click(rect.x, rect.y) else {
        panic!("boolean field activates as a toggle")
    };
    assert_eq!(update.changes["interface.colors"], json!(false));
    assert_eq!(window.drafts["interface.colors"], json!(false));
    assert_eq!(window.selected, index);
    assert_eq!(window.focus, Focus::Fields);
}

#[test]
fn clicking_enum_and_list_fields_opens_their_menus() {
    let mut window = load_window(vec![setting(
        "interface.theme",
        GROUPS[3],
        "enum",
        json!("dark"),
        choices(&THEME_CHOICES),
    )]);
    window.group = 0;
    draw(&window);
    let index = entry_index(&window, "interface.theme");
    let rect = hit(&window.field_hits, index);
    assert!(matches!(window.click(rect.x, rect.y), Effect::None));
    let menu = window.menu.as_ref().expect("enum field opens choice menu");
    assert_eq!(menu.key, "interface.theme");
    assert!(window.checks.is_none());

    let mut window = load_window(vec![setting(
        "modules",
        GROUPS[2],
        "list",
        json!(["read"]),
        choices(&TOOL_CHOICES),
    )]);
    window.group = 2;
    draw(&window);
    let index = entry_index(&window, "modules");
    let rect = hit(&window.field_hits, index);
    assert!(matches!(window.click(rect.x, rect.y), Effect::None));
    let checks = window.checks.as_ref().expect("list field opens check menu");
    assert_eq!(checks.key, "modules");
    assert!(window.menu.is_none());
}

#[test]
fn clicking_a_checkbox_row_toggles_that_choice() {
    let mut window = load_window(vec![setting(
        "modules",
        GROUPS[2],
        "list",
        json!(["read"]),
        choices(&TOOL_CHOICES),
    )]);
    window.group = 2;
    draw(&window);
    let index = entry_index(&window, "modules");
    let rect = hit(&window.field_hits, index);
    assert!(matches!(window.click(rect.x, rect.y), Effect::None));
    draw(&window);

    let target = window
        .checks
        .as_ref()
        .unwrap()
        .choices
        .iter()
        .position(|choice| choice == &json!("write"))
        .expect("tools offer write");
    let visible = window.checks.as_ref().unwrap().visible();
    let position = visible
        .iter()
        .position(|visible_index| *visible_index == target)
        .expect("write is visible");
    let before = window.checks.as_ref().unwrap().checked[target];
    let rect = hit(&window.check_hits, position);
    assert!(matches!(window.click(rect.x, rect.y), Effect::None));
    let checks = window.checks.as_ref().unwrap();
    assert_eq!(checks.selected, position);
    assert_eq!(checks.checked[target], !before);
    assert!(window.menu.is_none());
}

#[test]
fn clicking_a_choice_row_applies_that_choice() {
    let mut window = load_window(vec![setting(
        "interface.theme",
        GROUPS[3],
        "enum",
        json!("dark"),
        choices(&THEME_CHOICES),
    )]);
    window.group = 0;
    draw(&window);
    let index = entry_index(&window, "interface.theme");
    let rect = hit(&window.field_hits, index);
    assert!(matches!(window.click(rect.x, rect.y), Effect::None));
    draw(&window);

    let target = window
        .menu
        .as_ref()
        .unwrap()
        .choices
        .iter()
        .position(|choice| choice == &json!("light"))
        .expect("theme offers light");
    let visible = window.menu.as_ref().unwrap().visible();
    let position = visible
        .iter()
        .position(|visible_index| *visible_index == target)
        .expect("light is visible");
    let rect = hit(&window.choice_hits, position);
    let Effect::Apply(update) = window.click(rect.x, rect.y) else {
        panic!("choice click applies through Enter")
    };
    assert_eq!(update.changes["interface.theme"], "light");
    assert_eq!(window.drafts["interface.theme"], "light");
    assert!(window.menu.is_none());
}

#[test]
fn clicking_outside_the_panel_is_a_no_op() {
    let mut window = load_window(all_groups());
    window.group = 2;
    draw(&window);
    let group = window.group;
    let section = window.section;
    let selected = window.selected;
    let focus = window.focus;
    assert!(matches!(window.click(0, 0), Effect::None));
    assert_eq!(window.group, group);
    assert_eq!(window.section, section);
    assert_eq!(window.selected, selected);
    assert_eq!(window.focus, focus);
    assert!(window.drafts.is_empty());
    assert!(window.menu.is_none() && window.checks.is_none());
}

#[test]
fn wheel_scrolling_moves_the_open_menu_selection() {
    let wheel = |kind| MouseEvent {
        kind,
        column: 1,
        row: 1,
        modifiers: KeyModifiers::NONE,
    };
    let mut window = load_window(vec![setting(
        "interface.theme",
        GROUPS[3],
        "enum",
        json!("dark"),
        choices(&THEME_CHOICES),
    )]);
    window.group = 0;
    draw(&window);
    let index = entry_index(&window, "interface.theme");
    let rect = hit(&window.field_hits, index);
    window.click(rect.x, rect.y);
    let start = window.menu.as_ref().unwrap().selected;
    assert!(window.mouse(wheel(MouseEventKind::ScrollDown)));
    assert_eq!(window.menu.as_ref().unwrap().selected, start + 1);
    assert!(window.mouse(wheel(MouseEventKind::ScrollUp)));
    assert_eq!(window.menu.as_ref().unwrap().selected, start);

    let mut window = load_window(vec![setting(
        "modules",
        GROUPS[2],
        "list",
        json!(["read"]),
        choices(&TOOL_CHOICES),
    )]);
    window.group = 2;
    draw(&window);
    let index = entry_index(&window, "modules");
    let rect = hit(&window.field_hits, index);
    window.click(rect.x, rect.y);
    assert_eq!(window.checks.as_ref().unwrap().selected, 0);
    assert!(window.mouse(wheel(MouseEventKind::ScrollDown)));
    assert_eq!(window.checks.as_ref().unwrap().selected, 1);
    assert!(window.mouse(wheel(MouseEventKind::ScrollUp)));
    assert_eq!(window.checks.as_ref().unwrap().selected, 0);
}

#[test]
fn scrolled_menus_register_rows_at_their_rendered_positions() {
    let mut window = load_window(vec![setting(
        "modules",
        GROUPS[2],
        "list",
        json!(["read"]),
        choices(&TOOL_CHOICES),
    )]);
    window.group = 2;
    draw(&window);
    let index = entry_index(&window, "modules");
    let rect = hit(&window.field_hits, index);
    window.click(rect.x, rect.y);
    window.checks.as_mut().unwrap().selected = 14;
    draw_at(&window, 120, 24);
    let target = window.checks.as_ref().unwrap().visible()[14];
    let before = window.checks.as_ref().unwrap().checked[target];
    let rect = hit(&window.check_hits, 14);
    assert!(matches!(window.click(rect.x, rect.y), Effect::None));
    let checks = window.checks.as_ref().unwrap();
    assert_eq!(checks.selected, 14);
    assert_eq!(checks.checked[target], !before);
    assert_eq!(checks.choices[target], TOOL_CHOICES[14]);

    let many = (0..30)
        .map(|number| json!(format!("choice-{number}")))
        .collect::<Vec<_>>();
    let mut window = load_window(vec![setting(
        "backend",
        GROUP_SANDBOX,
        "enum",
        json!("choice-0"),
        many,
    )]);
    // The sandbox tab owns the backend key.
    window.group = spore_tui::settings::TAB_SANDBOX;
    draw(&window);
    let index = entry_index(&window, "backend");
    let rect = hit(&window.field_hits, index);
    window.click(rect.x, rect.y);
    window.menu.as_mut().unwrap().selected = 25;
    draw_at(&window, 120, 24);
    let rect = hit(&window.choice_hits, 25);
    let Effect::Apply(update) = window.click(rect.x, rect.y) else {
        panic!("scrolled choice applies")
    };
    assert_eq!(update.changes["backend"], "choice-25");
}
