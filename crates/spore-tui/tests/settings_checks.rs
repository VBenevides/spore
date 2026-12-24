use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use spore_protocol::settings::{GROUPS, Setting, Snapshot, TOOL_CHOICES, choices};
use spore_tui::settings::{Effect, ToolProfile, Window};

fn setting(key: &str, kind: &str, value: Value, options: Vec<Value>) -> Setting {
    Setting {
        key: key.into(),
        group: GROUPS[2].into(),
        value,
        saved: None,
        source: "default".into(),
        scope: "user".into(),
        application: "new launch".into(),
        restriction: None,
        choices: options,
        confirmation: None,
        kind: kind.into(),
        description: format!("{key} explanation"),
        default: json!([]),
        max_length: 512,
        order: 1,
    }
}

fn window(entries: Vec<Setting>) -> Window {
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 2,
        entries,
    });
    window.group = 2;
    window
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn tool_settings(value: Value) -> Setting {
    setting("tools", "list", value, choices("tools"))
}

fn tools(names: &[&str]) -> Vec<Value> {
    names.iter().map(|name| json!(name)).collect()
}

// Exercise the shared checkbox/dependency engine directly. Tools now use
// inline catalog rows; modules still use this multi-select surface.
fn open_tools(window: &mut Window) {
    let entry = window
        .entries()
        .into_iter()
        .find(|entry| entry.key == "tools")
        .unwrap();
    let choices = entry.choices.clone();
    let value = window.drafts.get("tools").unwrap_or(&entry.value);
    let checked = choices
        .iter()
        .map(|choice| value.as_array().is_some_and(|items| items.contains(choice)))
        .collect();
    window.checks = Some(spore_tui::settings::CheckMenu {
        key: "tools".into(),
        title: "Select Enabled tools".into(),
        selected: 0,
        choices,
        checked,
        filter: String::new(),
        note: String::new(),
    });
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

#[test]
fn tools_open_as_checkboxes_and_apply_a_stable_array() {
    let mut window = window(vec![
        tool_settings(json!(["read"])),
        setting(
            "modules",
            "list",
            json!([]),
            vec![json!("ext-a"), json!("ext-b")],
        ),
    ]);
    open_tools(&mut window);
    let menu = window.checks.as_ref().expect("tools dependency model");
    assert_eq!(menu.choices.len(), TOOL_CHOICES.len());
    assert_eq!(menu.checked_count(), 1);
    assert!(menu.checked[0]);
    window.key(key(KeyCode::Char(' ')));
    for c in "checks".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    window.key(key(KeyCode::Char(' ')));
    let menu = window.checks.as_ref().unwrap();
    assert!(menu.note.contains("jobs") && menu.note.contains("bash"));
    assert_eq!(
        window.checks.as_ref().unwrap().checked_count(),
        4,
        "checks adds discover_tools, jobs, and bash"
    );
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("expected apply");
    };
    assert_eq!(
        update.changes["tools"],
        json!(["bash", "jobs", "discover_tools", "checks"]),
        "choices order is stable"
    );
}

#[test]
fn clearing_bash_clears_jobs_services_and_checks() {
    let mut window = window(vec![tool_settings(json!([
        "bash", "jobs", "service", "checks"
    ]))]);
    open_tools(&mut window);
    for c in "bash".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    window.key(key(KeyCode::Char(' ')));
    let menu = window.checks.as_ref().unwrap();
    assert!(menu.note.contains("Cleared"));
    let index = |name: &str| {
        menu.choices
            .iter()
            .position(|choice| choice.as_str() == Some(name))
            .unwrap()
    };
    assert!(!menu.checked[index("bash")]);
    assert!(!menu.checked[index("jobs")]);
    assert!(!menu.checked[index("service")]);
    assert!(!menu.checked[index("checks")]);
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("expected apply");
    };
    assert_eq!(update.changes["tools"], json!([]));
}

#[test]
fn services_can_be_selected_and_disabled_without_changing_jobs() {
    for (initial, expected) in [
        (json!(["read"]), json!(["read", "bash", "service"])),
        (
            json!(["read", "bash", "jobs", "service"]),
            json!(["read", "bash", "jobs"]),
        ),
        (json!(["bash", "service"]), json!(["bash"])),
    ] {
        let mut window = window(vec![tool_settings(initial)]);
        open_tools(&mut window);
        for c in "service".chars() {
            window.key(key(KeyCode::Char(c)));
        }
        window.key(key(KeyCode::Char(' ')));
        let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
            panic!("expected apply")
        };
        assert_eq!(update.changes["tools"], expected);
        update.validate().unwrap();
    }
}

#[test]
fn unknown_and_mcp_call_names_are_not_offered() {
    let mut window = window(vec![tool_settings(json!(["read", "mcp__fixture__touch"]))]);
    open_tools(&mut window);
    let menu = window.checks.as_ref().unwrap();
    assert_eq!(menu.choices.len(), TOOL_CHOICES.len());
    assert!(
        !menu
            .choices
            .iter()
            .any(|choice| choice.as_str() == Some("mcp__fixture__touch"))
    );
    assert_eq!(menu.checked_count(), 1);
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("expected apply");
    };
    assert_eq!(update.changes["tools"], json!(["read"]));
}

#[test]
fn modules_and_rendering_use_the_same_checkbox_surface() {
    let mut window = window(vec![setting(
        "modules",
        "list",
        json!(["ext-a"]),
        vec![json!("ext-a"), json!("ext-b")],
    )]);
    window.key(key(KeyCode::Enter));
    let menu = window.checks.as_ref().unwrap();
    assert_eq!(menu.checked, [true, false]);
    window.key(key(KeyCode::Char(' ')));
    window.key(key(KeyCode::Down));
    window.key(key(KeyCode::Char(' ')));
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("expected apply");
    };
    assert_eq!(update.changes["modules"], json!(["ext-b"]));
}

#[test]
fn checkbox_menu_renders_at_narrow_width_and_escape_cancels() {
    let mut window = window(vec![tool_settings(json!(["read"]))]);
    open_tools(&mut window);
    let backend = TestBackend::new(60, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| spore_tui::settings::draw(frame, &window, true))
        .unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(text.contains("[x]"), "{text}");
    assert!(text.contains("[ ]"), "{text}");
    assert!(text.contains("selected"), "{text}");
    assert!(text.contains("Space toggle"), "{text}");
    window.key(key(KeyCode::Esc));
    assert!(window.checks.is_none());
}

#[test]
fn page_keys_and_filter_move_inside_the_checkbox_menu() {
    let mut window = window(vec![tool_settings(json!([]))]);
    open_tools(&mut window);
    window.key(key(KeyCode::End));
    assert_eq!(
        window.checks.as_ref().unwrap().selected,
        TOOL_CHOICES.len() - 1
    );
    window.key(key(KeyCode::Home));
    assert_eq!(window.checks.as_ref().unwrap().selected, 0);
    window.key(key(KeyCode::PageDown));
    assert_eq!(window.checks.as_ref().unwrap().selected, 5);
    window.key(key(KeyCode::PageUp));
    assert_eq!(window.checks.as_ref().unwrap().selected, 0);
    for c in "web_search".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    let menu = window.checks.as_ref().unwrap();
    assert_eq!(menu.visible().len(), 1);
    assert_eq!(
        menu.selected_choice()
            .and_then(|index| menu.choices.get(index))
            .and_then(Value::as_str),
        Some("web_search")
    );
}

#[test]
fn tool_profiles_match_exact_order_insensitive_sets() {
    let default = tools(&[
        "ask_user_question",
        "web_search",
        "resources",
        "read",
        "search",
        "discover_tools",
        "bash",
        "jobs",
        "service",
        "write",
        "edit",
    ]);
    assert_eq!(ToolProfile::from_tools(&default), ToolProfile::Default);
    assert_eq!(
        ToolProfile::from_tools(&tools(ToolProfile::Default.tools())),
        ToolProfile::Default
    );
    assert_eq!(
        ToolProfile::from_tools(&tools(&[
            "bash", "edit", "read", "search", "write", "jobs", "service"
        ])),
        ToolProfile::Minimal
    );
    assert_eq!(
        ToolProfile::from_tools(&tools(ToolProfile::Minimal.tools())),
        ToolProfile::Minimal
    );
    // The factory list is not a named preset, and extras, subsets, duplicates,
    // and non-string entries are all Custom.
    for custom in [
        tools(&["read", "write", "edit", "bash", "search"]),
        tools(&[
            "read",
            "write",
            "edit",
            "bash",
            "search",
            "discover_tools",
            "web_search",
            "ask_user_question",
        ]),
        tools(&["read"]),
        tools(&["read", "read", "write", "edit", "bash"]),
        vec![json!("read"), json!(1)],
        vec![],
    ] {
        assert_eq!(ToolProfile::from_tools(&custom), ToolProfile::Custom);
    }
}

#[test]
fn p_cycles_profiles_and_enter_applies_exact_preset_arrays() {
    let mut window = window(vec![tool_settings(json!([
        "read", "write", "edit", "bash", "search"
    ]))]);
    open_tools(&mut window);
    assert_eq!(
        window.checks.as_ref().unwrap().profile(),
        Some(ToolProfile::Custom)
    );
    window.key(key(KeyCode::Char('p')));
    let menu = window.checks.as_ref().unwrap();
    assert_eq!(menu.profile(), Some(ToolProfile::Default));
    assert_eq!(menu.checked_count(), 11);
    assert_eq!(menu.note, "Default profile applied.");
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("expected apply");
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
        ]),
        "Default applies exactly the preset in choices order"
    );

    window.saving = false;
    open_tools(&mut window);
    assert_eq!(
        window.checks.as_ref().unwrap().profile(),
        Some(ToolProfile::Default)
    );
    window.key(key(KeyCode::Char('p')));
    assert_eq!(
        window.checks.as_ref().unwrap().profile(),
        Some(ToolProfile::Minimal)
    );
    assert_eq!(window.checks.as_ref().unwrap().checked_count(), 7);
    window.key(key(KeyCode::Char('p')));
    assert_eq!(
        window.checks.as_ref().unwrap().profile(),
        Some(ToolProfile::Default)
    );
    window.key(key(KeyCode::Char('p')));
    assert_eq!(
        window.checks.as_ref().unwrap().profile(),
        Some(ToolProfile::Minimal)
    );
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("expected apply");
    };
    assert_eq!(
        update.changes["tools"],
        json!(["read", "search", "write", "edit", "bash", "jobs", "service"]),
        "Minimal applies exactly the preset"
    );
}

#[test]
fn p_types_into_a_nonempty_filter_instead_of_cycling() {
    let mut window = window(vec![tool_settings(json!([
        "read", "search", "write", "edit", "bash", "jobs", "service"
    ]))]);
    open_tools(&mut window);
    window.key(key(KeyCode::Char('w')));
    window.key(key(KeyCode::Char('e')));
    window.key(key(KeyCode::Char('p')));
    let menu = window.checks.as_ref().unwrap();
    assert_eq!(menu.filter, "wep");
    assert_eq!(menu.profile(), Some(ToolProfile::Minimal));
}

#[test]
fn manual_toggle_after_a_preset_derives_custom() {
    let mut window = window(vec![tool_settings(json!([
        "read", "write", "edit", "bash", "search"
    ]))]);
    open_tools(&mut window);
    window.key(key(KeyCode::Char('p')));
    assert_eq!(
        window.checks.as_ref().unwrap().profile(),
        Some(ToolProfile::Default)
    );
    window.key(key(KeyCode::Char(' ')));
    let menu = window.checks.as_ref().unwrap();
    assert_eq!(menu.checked_count(), 10);
    assert_eq!(menu.profile(), Some(ToolProfile::Custom));
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("expected apply");
    };
    assert_eq!(
        update.changes["tools"],
        json!([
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
}

#[test]
fn tools_row_and_checkbox_menu_draw_the_derived_profile() {
    let mut window = window(vec![tool_settings(json!([
        "read", "search", "write", "edit", "bash", "jobs", "service"
    ]))]);
    let text = render(&window, 100, 40);
    assert!(text.contains("Minimal · 7 enabled"), "{text}");

    open_tools(&mut window);
    let text = render(&window, 100, 40);
    assert!(text.contains("Profile: Minimal"), "{text}");
    assert!(text.contains("p profile"), "{text}");

    window.key(key(KeyCode::Char('p')));
    let text = render(&window, 100, 40);
    assert!(text.contains("Profile: Default"), "{text}");

    window.key(key(KeyCode::Char('p')));
    let text = render(&window, 100, 40);
    assert!(text.contains("Profile: Minimal"), "{text}");
}

#[test]
fn the_tools_menu_draws_minimal_and_optional_sections() {
    use spore_protocol::settings::MINIMAL_TOOL_CHOICES;

    let mut window = window(vec![tool_settings(json!(["discover_tools"]))]);
    open_tools(&mut window);
    let menu = window.checks.as_ref().unwrap();
    let position = |name: &str| {
        menu.choices
            .iter()
            .position(|choice| choice.as_str() == Some(name))
            .unwrap_or_else(|| panic!("missing {name}"))
    };
    assert_eq!(menu.section_start(0), Some("Minimal"));
    assert_eq!(menu.section_start(position("jobs")), None);
    assert_eq!(menu.section_start(position("service")), None);
    assert_eq!(
        menu.section_start(position("discover_tools")),
        Some("Optional")
    );
    assert_eq!(menu.section_start(position("web_search")), None);
    let first_optional = menu
        .choices
        .iter()
        .position(|choice| {
            choice
                .as_str()
                .is_some_and(|name| !MINIMAL_TOOL_CHOICES.contains(&name))
        })
        .unwrap();
    assert_eq!(
        menu.choices[first_optional].as_str(),
        Some("discover_tools"),
        "discovery is the first optional row"
    );

    let text = render(&window, 100, 40);
    let minimal = text.find("Minimal").expect("a Minimal heading");
    let optional = text.find("Optional").expect("an Optional heading");
    let read = text.find("read").expect("the first minimal row");
    let jobs = text.find("jobs").expect("the jobs row");
    let service = text.find("service").expect("the last minimal row");
    let discovery = text.find("discover_tools").expect("the first optional row");
    let search = text.find("search").expect("the native search row");
    assert!(minimal < read, "{text}");
    assert!(read < jobs, "{text}");
    assert!(jobs < service, "{text}");
    assert!(service < optional, "{text}");
    assert!(optional < discovery, "{text}");
    assert!(read < search && search < jobs, "{text}");
}

#[test]
fn a_space_press_on_a_disabled_optional_row_enables_discovery_and_the_row() {
    let mut window = window(vec![tool_settings(json!(["read"]))]);
    open_tools(&mut window);
    for c in "web_search".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    let index = window.checks.as_ref().unwrap().visible()[0];
    assert!(
        !window.checks.as_ref().unwrap().row_enabled(index),
        "web_search is disabled without discovery"
    );
    window.key(key(KeyCode::Char(' ')));
    let menu = window.checks.as_ref().unwrap();
    let checked = |name: &str| {
        let index = menu
            .choices
            .iter()
            .position(|choice| choice.as_str() == Some(name))
            .unwrap();
        menu.checked[index]
    };
    assert!(checked("discover_tools"), "the press enables discovery");
    assert!(checked("web_search"), "the press enables the row");
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("expected apply");
    };
    assert_eq!(
        update.changes["tools"],
        json!(["read", "discover_tools", "web_search"])
    );
}

#[test]
fn turning_discovery_off_clears_every_optional_row() {
    let mut window = window(vec![tool_settings(json!([
        "read",
        "discover_tools",
        "web_search",
        "ask_user_question"
    ]))]);
    open_tools(&mut window);
    let menu = window.checks.as_mut().unwrap();
    let index = menu
        .choices
        .iter()
        .position(|choice| choice.as_str() == Some("discover_tools"))
        .unwrap();
    menu.toggle(index);
    assert!(menu.note.contains("discover_tools is off"), "{}", menu.note);
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("expected apply");
    };
    assert_eq!(
        update.changes["tools"],
        json!(["read"]),
        "optional rows cannot be saved without discovery"
    );
}
