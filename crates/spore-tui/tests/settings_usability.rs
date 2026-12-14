use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use spore_protocol::settings::{
    GROUP_API_PROXY, GROUP_COMPACTION, GROUP_EXTENSIONS, GROUP_INTERFACE, GROUP_SANDBOX, GROUPS,
    Setting, Snapshot,
};
use spore_tui::settings::{Effect, Focus, Window};
use spore_tui::settings::{TAB_LABELS, TAB_SANDBOX};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}
fn setting(key: &str, group: &str, kind: &str, value: Value, default: Value) -> Setting {
    Setting {
        key: key.into(),
        group: group.into(),
        value,
        saved: None,
        source: "default".into(),
        scope: "user".into(),
        application: "new trusted launch".into(),
        restriction: None,
        choices: vec![],
        confirmation: None,
        kind: kind.into(),
        description: format!("{key} setting."),
        default,
        max_length: 256,
        order: spore_protocol::settings::order(key),
    }
}
fn load_window(entries: Vec<Setting>) -> Window {
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 5,
        entries,
    });
    window
}
#[test]
fn sandbox_keys_land_in_their_own_sections() {
    let entries = [
        "backend",
        "sandbox_scan_limit",
        "shell_environment",
        "shell_home",
        "mode",
    ]
    .map(|name| setting(name, GROUP_SANDBOX, "text", json!("value"), json!("value")))
    .to_vec();
    let mut window = load_window(entries);
    window.open_group(TAB_SANDBOX);
    assert_eq!(
        window.sections(),
        ["Isolation", "Shell", "Tool limits", "Tools"]
    );
    window.select_section("Shell");
    assert_eq!(window.entries().len(), 2);
    assert!(window.entries().iter().all(|entry| entry.key != "mode"));
    window.select_section("Tool limits");
    assert_eq!(window.entries()[0].key, "sandbox_scan_limit");
    window.select_section("Isolation");
    assert_eq!(window.entries()[0].key, "backend");
    window.select_section("Tools");
    assert_eq!(window.entries()[0].key, "mode");
}

fn type_query(window: &mut Window, query: &str) {
    if window.search.is_none() {
        window.key(key(KeyCode::Char('f')));
    }
    for c in query.chars() {
        window.key(key(KeyCode::Char(c)));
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

fn select(window: &mut Window, key: &str) {
    window.selected = window
        .entries()
        .iter()
        .position(|entry| entry.key == key)
        .unwrap_or_else(|| panic!("missing {key}"));
}

fn all_groups() -> Vec<Setting> {
    vec![
        setting(
            "session_retention_days",
            GROUPS[0],
            "number",
            json!(7),
            json!(7),
        ),
        setting("model", GROUPS[1], "text", json!("gpt-5"), json!("gpt-5")),
        setting(
            "auth.codex",
            GROUPS[1],
            "status",
            json!("present"),
            Value::Null,
        ),
        setting("tools", GROUPS[2], "list", json!(["read"]), json!(["read"])),
        setting(
            "backend",
            GROUP_SANDBOX,
            "enum",
            json!("bubblewrap"),
            json!("bubblewrap"),
        ),
        setting(
            "interface.colors",
            GROUP_INTERFACE,
            "boolean",
            json!(true),
            json!(true),
        ),
        setting(
            "compact_threshold_percent",
            GROUP_COMPACTION,
            "number",
            json!(80),
            json!(80),
        ),
        setting(
            "api_proxy.port",
            GROUP_API_PROXY,
            "number",
            json!(9001),
            json!(9001),
        ),
        setting(
            "extensions.typst",
            GROUP_EXTENSIONS,
            "boolean",
            json!(true),
            json!(true),
        ),
    ]
}

#[test]
fn tab_bar_uses_short_labels_and_left_right_switch_tabs() {
    let mut window = load_window(all_groups());
    let text = render(&window, 120, 32);
    for label in TAB_LABELS {
        assert!(text.contains(label), "tab bar shows {label}");
    }
    // One entry per tab, so each tab owns a visible row after the switch.
    for (index, group) in [
        GROUPS[0],
        GROUPS[1],
        GROUPS[2],
        GROUP_SANDBOX,
        GROUP_API_PROXY,
        GROUP_EXTENSIONS,
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(window.group, index);
        let expected = match index {
            0 => GROUPS[4],
            2 => GROUP_COMPACTION,
            _ => *group,
        };
        assert_eq!(window.entries()[0].group, expected);
        window.key(key(KeyCode::Right));
    }
    assert_eq!(window.group, 0, "Right wraps to the first tab");
    window.key(key(KeyCode::Left));
    assert_eq!(
        window.group,
        TAB_LABELS.len() - 1,
        "Left wraps to the last tab"
    );
}

#[test]
fn tools_tab_lists_compaction_thresholds_and_edits_apply_typed_updates() {
    let mut window = load_window(vec![
        setting(
            "compact_reserve_tokens",
            GROUP_COMPACTION,
            "number",
            json!(16_384),
            json!(16_384),
        ),
        setting(
            "compact_threshold_percent",
            GROUP_COMPACTION,
            "number",
            json!(80),
            json!(80),
        ),
        setting(
            "compact_after_tokens",
            GROUP_COMPACTION,
            "number",
            json!(0),
            json!(0),
        ),
        setting(
            "compact_background",
            GROUP_COMPACTION,
            "boolean",
            json!(false),
            json!(false),
        ),
    ]);
    window.open_group(2);
    window.select_section("Compaction");
    assert_eq!(window.group, 2, "Compaction belongs to AI Capabilities");
    assert_eq!(window.sections(), vec!["Compaction"]);
    assert_eq!(window.entries().len(), 4);
    let text = render(&window, 110, 32);
    for title in [
        "Compaction reserve tokens",
        "Compaction threshold percent",
        "Compaction after tokens",
        "Background compaction",
    ] {
        assert!(text.contains(title), "row for {title}");
    }
    assert!(text.contains("Compaction"));
    assert_eq!(
        window.rail_hits.borrow().len(),
        1,
        "the rail lists only the Compaction section"
    );

    select(&mut window, "compact_threshold_percent");
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
    window.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    for c in "75".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("percent edit applies")
    };
    assert_eq!(update.changes["compact_threshold_percent"], json!(75));
    window.saving = false;

    select(&mut window, "compact_after_tokens");
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
    // The threshold opens a preset menu. Custom opens its numeric editor.
    window.key(key(KeyCode::End));
    window.key(key(KeyCode::Enter));
    window.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    for c in "12000".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("absolute threshold edit applies")
    };
    assert_eq!(update.changes["compact_after_tokens"], json!(12_000));
    window.saving = false;

    select(&mut window, "compact_background");
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("boolean toggle applies")
    };
    assert_eq!(update.changes["compact_background"], json!(true));
}

#[test]
fn section_rail_lists_unique_sections_and_right_pane_filters_to_selection() {
    let mut tools = setting("tools", GROUPS[2], "list", json!(["read"]), json!(["read"]));
    tools.choices = vec![json!("read")];
    let mut window = load_window(vec![
        tools,
        setting(
            "compact_threshold_percent",
            GROUPS[2],
            "number",
            json!(80),
            json!(80),
        ),
    ]);
    window.group = 2;
    assert_eq!(window.sections(), vec!["Compaction", "Tools"]);
    window.section = 1;
    assert_eq!(window.entries().len(), 1);
    assert_eq!(window.entries()[0].key, "tools");
    window.selected = 1; // First tool, after the selectable profile field.
    let first = render(&window, 100, 24);
    assert!(first.contains("Tools"));
    assert!(first.contains("Compaction"));
    assert!(first.contains("Core tools"));
    assert!(first.contains("read"));
    assert!(!first.contains("Compaction threshold percent"));

    window.section = 0;
    assert_eq!(window.entries().len(), 1);
    assert_eq!(window.entries()[0].key, "compact_threshold_percent");
    let second = render(&window, 100, 24);
    assert!(second.contains("Compaction threshold percent"));
    assert!(!second.contains("Core tools"));
}

#[test]
fn execution_tab_groups_bubblewrap_controls_and_keeps_typed_editors() {
    let mut backend = setting(
        "backend",
        GROUP_SANDBOX,
        "enum",
        json!("bubblewrap"),
        json!("bubblewrap"),
    );
    backend.choices = ["bubblewrap", "none"]
        .into_iter()
        .map(|choice| json!(choice))
        .collect();
    let mut window = load_window(vec![
        backend,
        setting(
            "sandbox_network",
            GROUP_SANDBOX,
            "boolean",
            json!(true),
            json!(true),
        ),
        setting(
            "read_only_roots",
            GROUP_SANDBOX,
            "list",
            json!(["/one", "/two"]),
            json!([]),
        ),
        setting(
            "quota",
            GROUP_SANDBOX,
            "read-only",
            json!("default"),
            json!("default"),
        ),
    ]);
    window.group = TAB_SANDBOX;
    assert_eq!(
        window.sections(),
        vec!["Isolation", "Tool execution limits"]
    );
    window.section = window
        .sections()
        .iter()
        .position(|name| *name == "Isolation")
        .unwrap();
    let keys = window
        .entries()
        .iter()
        .map(|entry| entry.key.as_str())
        .collect::<Vec<_>>();
    assert_eq!(keys, ["backend", "sandbox_network", "read_only_roots"]);

    let text = render(&window, 120, 32);
    assert!(text.contains("Isolation"));
    assert!(text.contains("Sandbox backend"));
    assert!(text.contains("Sandbox network"));
    assert!(text.contains("Read-only mounts"));

    select(&mut window, "sandbox_network");
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("sandbox network toggles as a boolean");
    };
    assert_eq!(update.changes["sandbox_network"], json!(false));
    window.saving = false;

    select(&mut window, "read_only_roots");
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
    let (name, editor) = window
        .editing
        .as_ref()
        .expect("read-only roots opens the inline list editor");
    assert_eq!(name, "read_only_roots");
    assert_eq!(editor.text(), "/one,/two");
}

#[test]
fn tab_and_backtab_toggle_focus_and_enter_on_the_rail_opens_fields() {
    let mut window = load_window(all_groups());
    window.group = 2;
    assert_eq!(window.focus, Focus::Fields);
    window.key(key(KeyCode::Tab));
    assert_eq!(window.focus, Focus::Sections);
    window.key(key(KeyCode::Tab));
    assert_eq!(window.focus, Focus::Fields);
    window.key(key(KeyCode::BackTab));
    assert_eq!(window.focus, Focus::Sections);
    window.key(key(KeyCode::Enter));
    assert_eq!(window.focus, Focus::Fields);
}

#[test]
fn home_end_and_page_keys_move_in_the_focused_pane() {
    let mut tools = setting("tools", GROUPS[2], "list", json!(["read"]), json!(["read"]));
    tools.choices = spore_protocol::settings::TOOL_CHOICES
        .iter()
        .map(|name| json!(name))
        .collect();
    let mut window = load_window(vec![
        tools,
        setting("modules", GROUPS[2], "list", json!([]), json!([])),
        setting(
            "compact_threshold_percent",
            GROUPS[2],
            "number",
            json!(80),
            json!(80),
        ),
    ]);
    window.group = 2;
    window.section = 1;
    assert_eq!(window.entries().len(), 2);
    let last_row = spore_protocol::settings::TOOL_CHOICES.len() + 1;
    window.key(key(KeyCode::End));
    assert_eq!(window.selected, last_row);
    window.key(key(KeyCode::Home));
    assert_eq!(window.selected, 0);
    window.focus = Focus::Sections;
    window.section = 0;
    window.key(key(KeyCode::Down));
    assert_eq!(window.section, 1);
    window.key(key(KeyCode::End));
    assert_eq!(window.section, 1);
    window.key(key(KeyCode::Home));
    assert_eq!(window.section, 0);
    window.key(key(KeyCode::PageDown));
    assert_eq!(window.section, 1);
    window.focus = Focus::Fields;
    window.section = 1;
    window.key(key(KeyCode::PageDown));
    assert_eq!(window.selected, 5, "paging moves through catalog rows");
    window.details = true;
    window.detail_scroll = 0;
    window.key(key(KeyCode::PageDown));
    assert_eq!(window.detail_scroll, 2, "details own PgUp/PgDn when open");
}

#[test]
fn explicit_search_counts_tab_jump_and_enter_selects() {
    let mut entries = all_groups();
    let backend = entries
        .iter_mut()
        .find(|entry| entry.key == "backend")
        .expect("backend setting");
    backend.description = "Execution sandbox for tools.".into();
    let mut window = load_window(entries);
    type_query(&mut window, "sand");
    assert!(window.search.is_some());
    assert!(window.entries().iter().any(|entry| entry.key == "backend"));
    assert_eq!(window.search_matches(), Some(1));
    assert_eq!(window.search_counts()[TAB_SANDBOX], 1);
    let text = render(&window, 120, 32);
    assert!(text.contains("Sandbox (1)"));

    window.key(key(KeyCode::Tab));
    assert_eq!(
        window.group, TAB_SANDBOX,
        "Tab jumps to the tab with matches"
    );
    window.key(key(KeyCode::Esc));
    assert!(window.search.is_none());

    type_query(&mut window, "tool");
    let count = window.entries().len();
    assert!(count >= 2);
    let counts = window.search_counts();
    assert_eq!(
        counts.len(),
        TAB_LABELS.len(),
        "one search count per UI tab"
    );
    assert!(counts[2] >= 2, "both tool keys sit in the merged tab");
    window.key(key(KeyCode::Tab));
    let first_tab = window.group;
    assert!(counts[first_tab] > 0, "jump lands on a matching tab");
    window.key(key(KeyCode::Down));
    window.key(key(KeyCode::Enter));
    assert!(window.search.is_none());
    assert_eq!(window.focus, Focus::Fields);
    let selected = window.entries()[window.selected].clone();
    assert!(
        window
            .entries()
            .iter()
            .any(|entry| entry.key == selected.key),
        "the jump lands on a tab that shows the selected key"
    );
    let expected_section = match selected.key.as_str() {
        "tools" => "Tools",
        "backend" => "Isolation",
        "interface.tool_details" | "adhd" => "Interface",
        k if k.starts_with("compact_") => "Compaction",
        k if k.starts_with("permissions.") => "File Permissions",
        k if k.starts_with("quota") => "Tool execution limits",
        k if k.starts_with("compact_") => "Compaction",
        _ => "Automation",
    };
    assert_eq!(window.active_section().unwrap(), expected_section);
}

#[test]
fn search_backspace_edits_the_query_and_escape_clears_it() {
    let mut window = load_window(all_groups());
    type_query(&mut window, "tool");
    assert_eq!(window.search.as_deref(), Some("tool"));
    let before = window.entries().len();
    assert!(before >= 1);
    window.key(key(KeyCode::Backspace));
    assert_eq!(window.search.as_deref(), Some("too"));
    window.key(key(KeyCode::Backspace));
    window.key(key(KeyCode::Backspace));
    window.key(key(KeyCode::Backspace));
    assert_eq!(window.search.as_deref(), Some(""));
    window.key(key(KeyCode::Esc));
    assert!(window.search.is_none());
}

#[test]
fn backslash_opens_search_and_empty_results_have_their_own_message() {
    let mut window = load_window(all_groups());
    window.key(key(KeyCode::Char('\\')));
    assert_eq!(window.search.as_deref(), Some(""));
    type_query(&mut window, "zzzz");
    assert!(window.entries().is_empty());
    let text = render(&window, 100, 32);
    assert!(text.contains("(0)"));
    assert!(text.contains("No settings match \"zzzz\". Esc clears search."));
    window.key(key(KeyCode::Esc));
    assert!(window.search.is_none());
    assert_eq!(window.entries().len(), 1);
}

#[test]
fn enum_opens_a_framed_choice_menu_with_filter_and_immediate_apply() {
    let mut backend = setting(
        "backend",
        GROUP_SANDBOX,
        "enum",
        json!("bubblewrap"),
        json!("bubblewrap"),
    );
    backend.choices = ["bubblewrap", "none", "docker", "podman"]
        .into_iter()
        .map(|choice| json!(choice))
        .collect();
    backend.confirmation = Some("Disabling isolation exposes host files.".into());
    let mut window = load_window(vec![backend]);
    window.group = TAB_SANDBOX;
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
    assert!(window.drafts.is_empty(), "Enter opens a menu, not a cycle");
    let text = render(&window, 80, 24);
    assert!(text.contains("Select Sandbox backend (4)"));
    assert!(text.contains("↑↓ move · Enter select · Esc back"));
    assert!(text.contains("current"));

    for c in "doc".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    let menu = window.menu.as_ref().unwrap();
    assert_eq!(menu.filter, "doc");
    assert_eq!(menu.visible().len(), 1);
    let text = render(&window, 80, 24);
    assert!(text.contains("Select Sandbox backend (1/4)"));
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("choice applies immediately")
    };
    assert!(window.menu.is_none());
    assert_eq!(window.drafts["backend"], json!("docker"));
    assert_eq!(update.revision, 5);
    assert_eq!(update.changes["backend"], "docker");
    assert!(window.saving);
    assert!(
        window
            .message
            .contains("Disabling isolation exposes host files."),
        "risk text stays visible in the message: {}",
        window.message
    );
    let text = render(&window, 120, 32);
    assert!(text.contains("Disabling isolation exposes host files."));
    assert!(!text.contains("Review privilege defaults"));
    window.saving = false;
}

#[test]
fn rows_show_values_unsaved_and_read_only_at_wide_and_compact_widths() {
    let mut model = setting("model", GROUPS[1], "text", json!("gpt-5"), json!("gpt-5"));
    model.description = "Model identity.".into();
    let mut workspace = setting(
        "workspace",
        GROUPS[0],
        "read-only",
        json!("/work"),
        json!("/home"),
    );
    workspace.restriction = Some("Set only at launch.".into());
    let mut window = load_window(vec![model, workspace]);
    window.drafts.insert("model".into(), json!("sonnet"));
    window.search = Some(String::new());

    let wide = render(&window, 120, 32);
    assert!(wide.contains("sonnet"));
    assert!(wide.contains("[unsaved]"));
    assert!(wide.contains("/work"));
    assert!(wide.contains("[read-only]"));
    assert!(wide.contains("a Save · r Default · d Details"));

    let compact = render(&window, 56, 20);
    assert!(compact.contains("sonnet"));
    assert!(compact.contains("[unsaved]"));
    assert!(compact.contains("/work"));
    assert!(compact.contains("[read-only]"));
}

#[test]
fn footer_details_toggle_and_interface_preview() {
    let mut window = load_window(vec![
        setting(
            "provider",
            GROUPS[1],
            "text",
            json!("codex"),
            json!("codex"),
        ),
        setting("model", GROUPS[1], "text", json!("gpt-5"), json!("gpt-5")),
        setting(
            "workspace",
            GROUPS[0],
            "text",
            json!("/work"),
            json!("/work"),
        ),
        setting(
            "interface.colors",
            GROUP_INTERFACE,
            "boolean",
            json!(true),
            json!(true),
        ),
    ]);
    window.open_group(0);
    window.select_section("Interface");
    window.context_used = 1_200;
    window.context_limit = 200_000;
    let text = render(&window, 120, 40);
    assert!(
        text.contains("Enter change · Tab sections · hjkl arrows · f or \\ Search · Esc close")
    );
    assert!(text.contains("a Save · r Default · d Details"));
    assert!(text.contains("Preview"));
    assert!(text.contains("codex/gpt-5"), "{text}");
    assert!(text.contains("/work"), "{text}");
    assert!(text.contains("ctx 1.2k/200k"), "{text}");
    assert!(!text.contains("Source:"), "details start collapsed");
    window.key(key(KeyCode::Char('d')));
    assert!(window.details);
    let text = render(&window, 120, 40);
    assert!(text.contains("Source: default"));
    assert!(text.contains("Scope: user"));
    window.key(key(KeyCode::PageDown));
    assert_eq!(window.detail_scroll, 2);
}

#[test]
fn save_discard_and_cancel_keep_their_existing_semantics() {
    let mut window = load_window(vec![setting(
        "model",
        GROUPS[1],
        "text",
        json!("gpt-5"),
        json!("gpt-5"),
    )]);
    window.drafts.insert("model".into(), json!("claude"));
    assert!(matches!(window.key(key(KeyCode::Esc)), Effect::None));
    assert!(window.confirm_discard);
    assert!(matches!(window.key(key(KeyCode::Char('c'))), Effect::None));
    assert!(!window.confirm_discard);
    assert_eq!(window.drafts["model"], json!("claude"));

    window.key(key(KeyCode::Esc));
    let Effect::Apply(update) = window.key(key(KeyCode::Char('s'))) else {
        panic!("save dialog applies drafts")
    };
    assert_eq!(update.revision, 5);
    assert_eq!(update.changes["model"], "claude");
    assert_eq!(window.snapshot.as_ref().unwrap().entries[0].value, "gpt-5");

    let mut discard = load_window(vec![setting(
        "model",
        GROUPS[1],
        "text",
        json!("gpt-5"),
        json!("gpt-5"),
    )]);
    discard.drafts.insert("model".into(), json!("claude"));
    discard.key(key(KeyCode::Esc));
    assert!(matches!(
        discard.key(key(KeyCode::Char('d'))),
        Effect::Close
    ));
}

#[test]
fn pasted_text_fills_the_open_search_and_never_starts_one() {
    let mut entries = all_groups();
    entries[3].description = "Execution sandbox for tools.".into();
    let mut window = load_window(entries);
    // A closed search stays closed, so paste cannot start one by accident.
    window.paste_search("sand");
    assert!(window.search.is_none());
    type_query(&mut window, "s");
    window.paste_search("and\tbox");
    assert_eq!(window.search.as_deref(), Some("sandbox"));
    assert!(window.search_matches().is_some());
    // The query stays bounded.
    window.paste_search(&"x".repeat(200));
    assert_eq!(
        window.search.as_deref().unwrap().chars().count(),
        128,
        "search text is bounded"
    );
}
