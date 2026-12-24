use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_protocol::settings::{
    DEFAULT_STATUS_SEGMENTS, GROUPS, STATUS_PRESETS, Setting, Snapshot, THEME_CHOICES,
};
use spore_tui::{
    ClientState, Editor,
    commands::Interaction,
    settings::{Effect, Focus, Window},
};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn setting(key: &str, group: &str, value: serde_json::Value) -> Setting {
    Setting {
        key: key.into(),
        group: group.into(),
        value,
        saved: None,
        source: "launch".into(),
        scope: "user default".into(),
        application: "new trusted launch".into(),
        restriction: None,
        choices: vec![],
        confirmation: None,
        kind: "text".into(),
        description: format!("{} setting.", spore_protocol::settings::title(key)),
        default: serde_json::Value::Null,
        max_length: 256,
        order: spore_protocol::settings::order(key),
    }
}

fn snapshot() -> Snapshot {
    Snapshot {
        revision: 7,
        entries: vec![
            setting("provider", GROUPS[1], json!("codex")),
            setting("model", GROUPS[1], json!("gpt-5")),
            setting("workspace", GROUPS[0], json!("/work")),
            setting("interface.colors", GROUPS[4], json!(true)),
        ],
    }
}

fn render(window: &Window, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| spore_tui::settings::draw(frame, window, true))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect()
}

#[test]
fn ai_capabilities_general_offers_both_backends_and_applies_the_selected_preset() {
    use spore_protocol::settings::{choices, default_value, kind};
    use spore_tui::settings::TAB_CAPABILITIES;
    for (current, selected, navigation) in [
        ("spore-regular", "spore-slim", KeyCode::Home),
        ("spore-slim", "spore-regular", KeyCode::End),
    ] {
        let mut backend = setting("agent_backend", GROUPS[2], json!(current));
        backend.kind = kind("agent_backend").into();
        backend.choices = choices("agent_backend");
        backend.default = default_value("agent_backend");
        let mut window = Window::default();
        window.load(Snapshot {
            revision: 9,
            entries: vec![
                setting("job_budget_ms", GROUPS[2], json!(0)),
                setting("tools", GROUPS[2], json!(["read"])),
                backend,
            ],
        });
        window.open_group(TAB_CAPABILITIES);
        assert_eq!(window.sections(), ["General", "Automation", "Tools"]);
        assert_eq!(window.active_section(), Some("General"));
        let text = render(&window, 120, 32);
        assert!(text.contains("Backend") && text.contains(current), "{text}");
        window.focus = Focus::Fields;
        window.key(key(KeyCode::Enter));
        assert_eq!(
            window.menu.as_ref().unwrap().choices,
            choices("agent_backend")
        );
        window.key(key(navigation));
        let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
            panic!("backend selection must save");
        };
        assert_eq!(update.revision, 9);
        assert_eq!(update.changes.len(), 1);
        assert_eq!(update.changes["agent_backend"], selected);
        update.validate().unwrap();
    }
}

#[test]
fn window_has_separate_drafts_and_requires_discard_confirmation() {
    let mut w = Window::default();
    w.load(snapshot());
    w.drafts.insert("model".into(), "saved".into());
    assert!(matches!(w.key(key(KeyCode::Esc)), Effect::None));
    assert!(w.confirm_discard);
    assert!(matches!(w.key(key(KeyCode::Char('d'))), Effect::Close));
    let mut w = Window::default();
    w.load(snapshot());
    w.drafts.insert("model".into(), "saved".into());
    let Effect::Apply(update) = w.key(key(KeyCode::Char('a'))) else {
        panic!("Apply")
    };
    assert_eq!(update.revision, 7);
    assert_eq!(update.changes["model"], "saved");
    assert_eq!(w.snapshot.as_ref().unwrap().entries[1].value, "gpt-5");
}

#[test]
fn full_screen_sheet_renders_tab_bar_section_rail_and_value_pane() {
    let mut w = Window::default();
    w.load(snapshot());
    w.open_group(1);
    let text = render(&w, 120, 32);
    assert!(text.contains("Settings"));
    assert!(!text.contains("Settings * unsaved"));
    for tab in [
        "General",
        "Auth & Models",
        "Auth & Models",
        "AI Capabilities",
        "API Proxy",
    ] {
        assert!(text.contains(tab), "tab bar shows {tab}");
    }
    assert!(text.contains("General"), "tab bar shows General");
    assert!(
        text.contains("Model"),
        "section rail shows the model section"
    );
    assert!(text.contains("Model"), "right pane shows the Model row");
    assert!(text.contains("gpt-5"), "value is rendered");
    assert!(text.contains("Enter change · Tab sections"));
    assert!(text.contains("a Save · r Default · d Details"));
    assert!(!text.contains("Tab focus |"));
    assert!(!text.contains("[a Save]"));
}

#[test]
fn the_general_tab_owns_storage_workspace_and_startup_rows() {
    let mut w = Window::default();
    w.load(Snapshot {
        revision: 1,
        entries: vec![
            setting("session_retention_days", GROUPS[0], json!(7)),
            setting("archived_tool_limit_kb", GROUPS[0], json!(32)),
            setting("workspace", GROUPS[0], json!("/work")),
            setting("state_dir", GROUPS[0], json!("/state")),
            setting("auto_resume", GROUPS[0], json!(true)),
            setting("profile", GROUPS[0], json!("default")),
            setting("model", GROUPS[1], json!("gpt-5")),
        ],
    });
    assert_eq!(w.group, 0, "a fresh window opens on General");
    assert_eq!(w.sections(), ["Startup", "Storage", "Workspace"]);
    for (section, keys) in [
        ("Startup", ["auto_resume", "profile"]),
        (
            "Storage",
            ["session_retention_days", "archived_tool_limit_kb"],
        ),
        ("Workspace", ["workspace", "state_dir"]),
    ] {
        w.select_section(section);
        assert_eq!(
            w.entries()
                .iter()
                .map(|entry| entry.key.as_str())
                .collect::<Vec<_>>(),
            keys,
            "{section} owns its rows"
        );
    }
    w.select_section("Storage");
    let text = render(&w, 110, 30);
    assert!(text.contains("Startup"), "{text}");
    assert!(text.contains("Keep sessions for (days)"), "{text}");
    assert!(text.contains("Prune archived tools (KB)"), "{text}");
    assert!(
        !text.contains("168"),
        "the retention row shows days, not hours: {text}"
    );
    assert!(
        !text.contains("32768"),
        "the archive cap shows KB, not bytes: {text}"
    );
    assert_eq!(spore_tui::settings::storage_tab(), w.group);
}

#[test]
fn git_identity_has_a_general_section_with_name_and_email_rows() {
    let mut w = Window::default();
    w.load(Snapshot {
        revision: 1,
        entries: vec![
            setting("git.name", GROUPS[0], json!("Agent User")),
            setting("git.email", GROUPS[0], json!("agent@example.test")),
        ],
    });
    assert_eq!(w.group, 0, "Git belongs to General");
    assert_eq!(w.sections(), ["Git"]);
    w.select_section("Git");
    assert_eq!(
        w.entries()
            .iter()
            .map(|entry| entry.key.as_str())
            .collect::<Vec<_>>(),
        ["git.name", "git.email"]
    );
    let text = render(&w, 110, 30);
    assert!(text.contains("Git"), "{text}");
    assert!(text.contains("Name"), "{text}");
    assert!(text.contains("Email"), "{text}");
    assert!(text.contains("Agent User"), "{text}");
    assert!(text.contains("agent@example.test"), "{text}");
    w.load(Snapshot {
        revision: 2,
        entries: vec![
            setting("git.name", GROUPS[0], serde_json::Value::Null),
            setting("git.email", GROUPS[0], serde_json::Value::Null),
        ],
    });
    w.select_section("Git");
    let text = render(&w, 110, 30);
    assert!(
        text.lines()
            .any(|line| line.contains("Name") && line.contains("Inherit")),
        "an unset value shows Inherit: {text}"
    );
}

#[test]
fn clicking_git_identity_opens_modes_and_empty_name_warns_without_blocking() {
    let mut w = Window::default();
    w.load(Snapshot {
        revision: 1,
        entries: vec![
            setting("git.name", GROUPS[0], json!(null)),
            setting("git.email", GROUPS[0], json!(null)),
        ],
    });
    w.select_section("Git");
    render(&w, 110, 30);
    let row = w.field_hits.borrow()[0].1;
    assert!(matches!(w.click(row.x, row.y), Effect::None));
    let text = render(&w, 110, 30);
    for label in ["Inherit (Default)", "Empty", "Custom"] {
        assert!(text.contains(label), "{text}");
    }
    assert_eq!(w.menu.as_ref().unwrap().current, Some(0));
    let empty_row = w
        .choice_hits
        .borrow()
        .iter()
        .find(|(index, _)| *index == 1)
        .unwrap()
        .1;
    let Effect::Apply(update) = w.click(empty_row.x, empty_row.y) else {
        panic!("Empty must be allowed");
    };
    assert_eq!(update.changes["git.name"], "");
    assert!(!update.changes.contains_key("git.email"));
    assert!(render(&w, 110, 30).contains("Warning: Git name is empty"));
}

#[test]
fn git_custom_name_and_empty_email_are_independent_and_do_not_warn() {
    let mut w = Window::default();
    w.load(Snapshot {
        revision: 1,
        entries: vec![
            setting("git.name", GROUPS[0], json!("Agent User")),
            setting("git.email", GROUPS[0], json!(null)),
        ],
    });
    w.select_section("Git");
    w.focus = Focus::Fields;
    w.key(key(KeyCode::Enter));
    assert_eq!(w.menu.as_ref().unwrap().current, Some(2));
    w.key(key(KeyCode::Enter));
    assert_eq!(w.editing.as_ref().unwrap().1.text(), "Agent User");
    w.key(key(KeyCode::Esc));
    assert!(w.drafts.is_empty());
    w.key(key(KeyCode::Down));
    w.key(key(KeyCode::Enter));
    w.key(key(KeyCode::Down));
    let Effect::Apply(update) = w.key(key(KeyCode::Enter)) else {
        panic!("empty email must apply");
    };
    assert_eq!(update.changes["git.email"], "");
    assert!(!update.changes.contains_key("git.name"));
    let text = render(&w, 110, 30);
    assert!(text.contains("Agent User"), "{text}");
    assert!(text.contains("Empty"), "{text}");
    assert!(!text.contains("Warning: Git name is empty"), "{text}");
}

#[test]
fn git_custom_opens_text_input_and_inherit_stays_null() {
    for name in ["git.name", "git.email"] {
        let mut w = Window::default();
        w.load(Snapshot {
            revision: 1,
            entries: vec![setting(name, GROUPS[0], json!(""))],
        });
        w.select_section("Git");
        w.focus = Focus::Fields;
        w.key(key(KeyCode::Enter));
        assert_eq!(w.menu.as_ref().unwrap().current, Some(1));
        w.key(key(KeyCode::End));
        w.key(key(KeyCode::Enter));
        assert_eq!(w.editing.as_ref().unwrap().1.text(), "");
        let custom = if name == "git.name" {
            "Agent User"
        } else {
            "agent@example.test"
        };
        for character in custom.chars() {
            w.key(key(KeyCode::Char(character)));
        }
        let Effect::Apply(update) = w.key(key(KeyCode::Enter)) else {
            panic!("custom must apply");
        };
        assert_eq!(update.changes[name], custom);
        w.load(Snapshot {
            revision: 2,
            entries: vec![setting(name, GROUPS[0], json!(custom))],
        });
        w.select_section("Git");
        w.focus = Focus::Fields;
        w.key(key(KeyCode::Enter));
        w.key(key(KeyCode::Home));
        let Effect::Apply(update) = w.key(key(KeyCode::Enter)) else {
            panic!("inherit must apply");
        };
        assert!(update.changes[name].is_null());
    }
}

#[test]
fn invalid_custom_email_shows_the_error_and_can_be_corrected_without_reopening() {
    let mut w = Window::default();
    w.load(Snapshot {
        revision: 1,
        entries: vec![setting("git.email", GROUPS[0], json!(null))],
    });
    w.select_section("Git");
    w.focus = Focus::Fields;
    w.key(key(KeyCode::Enter));
    w.key(key(KeyCode::End));
    w.key(key(KeyCode::Enter));
    for character in "<>".chars() {
        w.key(key(KeyCode::Char(character)));
    }
    for _ in 0..3 {
        assert!(matches!(w.key(key(KeyCode::Enter)), Effect::None));
        assert_eq!(w.editing.as_ref().unwrap().1.text(), "<>");
        assert!(w.drafts.is_empty());
        for width in [60, 100] {
            let text = render(&w, width, 30);
            assert!(text.contains("Invalid email"), "{text}");
            assert!(text.contains("Empty"), "{text}");
        }
    }
    w.key(key(KeyCode::Backspace));
    w.key(key(KeyCode::Backspace));
    assert!(w.message.is_empty());
    for character in "agent@example.test".chars() {
        w.key(key(KeyCode::Char(character)));
    }
    let Effect::Apply(update) = w.key(key(KeyCode::Enter)) else {
        panic!("corrected email must save");
    };
    assert_eq!(update.changes["git.email"], "agent@example.test");
    assert!(w.editing.is_none());
}

#[test]
fn unsaved_title_marks_drafts() {
    let mut w = Window::default();
    w.load(snapshot());
    w.open_group(1);
    w.drafts.insert("model".into(), json!("claude"));
    let text = render(&w, 100, 24);
    assert!(text.contains("Settings * unsaved"));
    assert!(text.contains("[unsaved]"));
}

#[test]
fn overlay_renders_at_small_and_standard_sizes_without_panicking() {
    for (width, height) in [(120, 40), (80, 24), (60, 16), (40, 15), (12, 5)] {
        let mut w = Window::default();
        w.load(snapshot());
        let text = render(&w, width, height);
        assert!(
            text.contains("Settings") || text.contains("small"),
            "{width}x{height}"
        );
    }
}

#[test]
fn ui_draw_interactive_opens_the_full_screen_sheet() {
    let mut terminal = Terminal::new(TestBackend::new(100, 32)).unwrap();
    let state = ClientState::default();
    let mut i = Interaction::default();
    let mut w = Window::default();
    w.load(snapshot());
    i.settings = Some(w);
    terminal
        .draw(|f| spore_tui::ui::draw_interactive(f, &state, &Editor::default(), 0, &i))
        .unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    assert!(text.contains("Settings"));
    assert!(text.contains("Enter change"));
}

fn interface_setting(
    key: &str,
    kind: &str,
    value: serde_json::Value,
    choices: Vec<serde_json::Value>,
) -> Setting {
    Setting {
        key: key.into(),
        group: GROUPS[3].into(),
        value: value.clone(),
        saved: None,
        source: "default".into(),
        scope: "user default".into(),
        application: "immediate after Apply".into(),
        restriction: None,
        choices,
        confirmation: None,
        kind: kind.into(),
        description: format!("{} setting.", spore_protocol::settings::title(key)),
        default: spore_protocol::settings::default_value(key),
        max_length: spore_protocol::settings::max_length(key),
        order: spore_protocol::settings::order(key),
    }
}

fn interface_window() -> Window {
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 1,
        entries: vec![
            interface_setting(
                "interface.theme",
                "enum",
                json!("dark"),
                THEME_CHOICES.iter().map(|choice| json!(choice)).collect(),
            ),
            interface_setting(
                "interface.status_preset",
                "enum",
                json!("compact"),
                STATUS_PRESETS.iter().map(|choice| json!(choice)).collect(),
            ),
            interface_setting(
                "interface.status_segments",
                "list",
                json!(["mode", "provider", "model"]),
                vec![],
            ),
        ],
    });
    window.group = 0;
    window.select_section("Interface");
    window.focus = Focus::Fields;
    window
}

#[test]
fn interface_keys_stay_in_general_with_a_conflicting_server_group() {
    let mut window = Window::default();
    let mut entry = interface_setting("interface.theme", "enum", json!("dark"), vec![]);
    entry.group = "AI Capabilities".into();
    window.load(Snapshot {
        revision: 1,
        entries: vec![entry],
    });
    window.group = 0;
    window.select_section("Interface");
    let text = render(&window, 120, 32);
    assert!(text.contains("Theme"), "{text}");
    assert!(text.contains("dark"), "{text}");
    window.group = 2;
    assert!(!render(&window, 120, 32).contains("Theme"));
}

#[test]
fn interface_preview_follows_the_fields_without_a_large_blank_gap() {
    let window = interface_window();
    let text = render(&window, 120, 50);
    let fields = text.find("Status line segments").unwrap();
    let preview = text.find("Preview").unwrap();
    let distance = text[fields..preview].chars().count();
    assert!(
        distance <= 240,
        "preview should follow the last field: {text}"
    );
}

#[test]
fn interface_theme_and_preset_enums_render_and_change() {
    let mut window = interface_window();
    let text = render(&window, 120, 32);
    assert!(text.contains("Theme"));
    assert!(text.contains("dark"));
    assert!(text.contains("Status line preset"));
    assert!(text.contains("compact"));
    assert!(text.contains("Status line segments"));
    assert!(text.contains("mode, provider, model"));

    window.key(key(KeyCode::Enter));
    let menu = window.menu.as_ref().expect("theme choice menu");
    assert_eq!(menu.choices.len(), THEME_CHOICES.len());
    window.key(key(KeyCode::Down));
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("theme choice applies");
    };
    assert_eq!(update.changes["interface.theme"], "light");
}

#[test]
fn malformed_interface_defaults_are_normalized_and_use_protocol_editors() {
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 2,
        entries: vec![
            interface_setting("interface.theme", "boolean", json!(true), vec![]),
            interface_setting("interface.status_segments", "boolean", json!(true), vec![]),
        ],
    });
    window.group = 0;
    window.select_section("Interface");
    window.focus = Focus::Fields;
    let text = render(&window, 120, 32);
    assert!(text.contains("dark"));
    assert!(!text.contains("true"), "{text}");

    window.key(key(KeyCode::Enter));
    assert!(
        window.menu.is_some(),
        "protocol enum choices override a bogus boolean kind"
    );
    window.key(key(KeyCode::Esc));
    window.key(key(KeyCode::Down));
    window.key(key(KeyCode::Enter));
    let editor = window
        .editing
        .as_ref()
        .expect("segment list opens the inline editor");
    assert_eq!(
        editor.1.text(),
        DEFAULT_STATUS_SEGMENTS.join(","),
        "normalized defaults open as a comma-separated list"
    );
    let mut replacement = Editor::default();
    for character in "mode, ctx, mode".chars() {
        replacement.insert(character);
    }
    window.editing = Some(("interface.status_segments".into(), replacement));
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("segment list applies");
    };
    assert_eq!(
        update.changes["interface.status_segments"],
        json!(["mode", "ctx"])
    );
}

#[test]
fn ctrl_v_targets_the_settings_window_before_the_composer() {
    let mut ui = Interaction::default();
    assert!(!ui.menu_accepts_paste());
    ui.settings = Some(spore_tui::settings::Window::default());
    assert!(ui.menu_accepts_paste());
    // With no active field the text is consumed, not sent to the hidden composer.
    assert!(ui.paste_into_menu("read_only_roots"));
}
