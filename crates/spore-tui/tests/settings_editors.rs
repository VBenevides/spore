use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use spore_protocol::settings::{GROUP_COMPACTION, GROUPS, Setting, Snapshot};
use spore_tui::settings::{Effect, Window};

fn setting(key: &str, kind: &str, value: Value, default: Value, max_length: usize) -> Setting {
    Setting {
        key: key.into(),
        group: GROUPS[2].into(),
        value,
        saved: None,
        source: "default".into(),
        scope: "user".into(),
        application: "new launch".into(),
        restriction: None,
        choices: vec![],
        confirmation: None,
        kind: kind.into(),
        description: format!("{key} explanation"),
        default,
        max_length,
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

fn modified(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn render(window: &Window) -> String {
    render_at(window, 120, 32)
}

fn render_at(window: &Window, width: u16, height: u16) -> String {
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

fn paths_window(workspace: &str) -> Window {
    let mut window = window(vec![
        setting("read_only_roots", "list", json!([]), json!([]), 512),
        setting("workspace", "text", json!(workspace), json!(workspace), 512),
    ]);
    window.group = 2;
    window.selected = window
        .entries()
        .iter()
        .position(|entry| entry.key == "read_only_roots")
        .expect("paths row");
    window
}

fn open_paths_editor(window: &mut Window) {
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
    assert!(
        window
            .editing
            .as_ref()
            .is_some_and(|(name, _)| name == "read_only_roots"),
        "read_only_roots opens the inline editor"
    );
}

fn compaction_window(value: u64) -> Window {
    let mut entry = setting("compact_after_tokens", "number", json!(value), json!(0), 7);
    entry.group = GROUP_COMPACTION.into();
    let mut window = window(vec![entry]);
    window.group = 2;
    window
}

#[test]
fn compaction_presets_store_numeric_tokens_and_keep_disabled() {
    for tokens in [0, 64_000, 128_000, 256_000, 512_000] {
        let mut window = compaction_window(96_000);
        window.key(key(KeyCode::Enter));
        let menu = window.menu.as_mut().expect("context size presets");
        assert_eq!(menu.current, Some(menu.choices.len() - 1));
        menu.selected = menu
            .choices
            .iter()
            .position(|value| value == &json!(tokens))
            .unwrap();
        let text = render(&window);
        for label in ["64k", "128k", "256k", "512k", "Custom"] {
            assert!(text.contains(label), "missing {label}: {text}");
        }
        let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
            panic!("a preset must apply");
        };
        assert_eq!(update.changes["compact_after_tokens"], json!(tokens));
    }
}

#[test]
fn compaction_custom_accepts_k_and_validates_bounds() {
    for (text, expected) in [
        ("96k", 96_000),
        ("128K", 128_000),
        ("1000k", 1_000_000),
        ("96001", 96_001),
    ] {
        let mut window = compaction_window(128_000);
        window.key(key(KeyCode::Enter));
        window.key(key(KeyCode::End));
        assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
        assert!(window.menu.is_none());
        assert_eq!(window.editing.as_ref().unwrap().1.text(), "128000");
        window.key(modified(KeyCode::Char('u'), KeyModifiers::CONTROL));
        for c in text.chars() {
            window.key(key(KeyCode::Char(c)));
        }
        let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
            panic!("custom value {text} must apply");
        };
        assert_eq!(update.changes["compact_after_tokens"], json!(expected));
    }
    for text in ["1001k", "-1k", "1kk", "1.5k", "", "999999999999999999k"] {
        let mut window = compaction_window(0);
        window.key(key(KeyCode::Enter));
        window.key(key(KeyCode::End));
        window.key(key(KeyCode::Enter));
        window.key(modified(KeyCode::Char('u'), KeyModifiers::CONTROL));
        for c in text.chars() {
            window.key(key(KeyCode::Char(c)));
        }
        assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
        assert!(
            window.editing.is_some(),
            "invalid value {text} closed the editor"
        );
        assert!(window.drafts.is_empty());
    }
}

#[test]
fn compaction_preset_filter_and_custom_cancel_preserve_the_value() {
    let mut window = compaction_window(128_000);
    window.key(key(KeyCode::Enter));
    for c in "256k".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    let menu = window.menu.as_ref().unwrap();
    assert_eq!(menu.selected_choice(), Some(&json!(256_000)));
    window.key(key(KeyCode::Esc));
    window.key(key(KeyCode::Enter));
    window.key(key(KeyCode::End));
    window.key(key(KeyCode::Enter));
    window.key(key(KeyCode::Esc));
    assert!(window.editing.is_none());
    assert!(window.drafts.is_empty());
}

#[test]
fn mouse_clicks_and_wheel_change_the_selection() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let mut window = window(vec![
        setting(
            "delegation_enabled",
            "boolean",
            json!(true),
            json!(false),
            0,
        ),
        setting("max_subagents", "number", json!(2), json!(2), 1),
    ]);
    window.list_y.set(4);
    window.list_start.set(0);
    // Rendering records one hit area per visible row; emulate rows 4 and 5.
    *window.field_hits.borrow_mut() = vec![
        (0, ratatui::layout::Rect::new(0, 4, 40, 1)),
        (1, ratatui::layout::Rect::new(0, 5, 40, 1)),
    ];
    let click = |row| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 2,
        row,
        modifiers: KeyModifiers::NONE,
    };
    assert!(window.mouse(click(5)));
    assert_eq!(window.selected, 1);
    assert!(!window.mouse(click(3)));
    assert_eq!(window.selected, 1);
    assert!(!window.mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: 40,
        row: 20,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(window.selected, 1);
    window.mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 2,
        row: 5,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(window.selected, 0);
    window.mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 2,
        row: 5,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(window.selected, 1);
    window.mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 2,
        row: 5,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(window.selected, 1);
}

#[test]
fn page_keys_page_rows_and_scroll_open_details() {
    let mut window = window(vec![
        setting(
            "delegation_enabled",
            "boolean",
            json!(true),
            json!(false),
            0,
        ),
        setting("max_subagents", "number", json!(2), json!(2), 1),
    ]);
    assert_eq!(window.entries()[0].key, "delegation_enabled");
    window.key(key(KeyCode::PageDown));
    assert_eq!(window.entries()[window.selected].key, "max_subagents");
    window.key(key(KeyCode::PageUp));
    assert_eq!(window.entries()[window.selected].key, "delegation_enabled");
    window.details = true;
    window.detail_scroll = 0;
    window.key(key(KeyCode::PageDown));
    assert_eq!(window.detail_scroll, 2);
    window.key(key(KeyCode::PageUp));
    assert_eq!(window.detail_scroll, 0);
}

#[test]
fn restore_sets_a_null_draft_and_null_removes_the_override() {
    let mut window = window(vec![setting(
        "max_subagents",
        "number",
        json!(4),
        json!(2),
        1,
    )]);
    assert!(matches!(window.key(key(KeyCode::Char('r'))), Effect::None));
    assert_eq!(window.drafts.get("max_subagents"), Some(&Value::Null));
    let update: spore_protocol::settings::Update =
        serde_json::from_value(json!({"revision":1,"changes":{"max_subagents":null}})).unwrap();
    update.validate().unwrap();
    let invalid: spore_protocol::settings::Update =
        serde_json::from_value(json!({"revision":1,"changes":{"workspace":null}})).unwrap();
    assert!(invalid.validate().is_err());
}

#[test]
fn search_filters_across_tabs_and_enter_selects_the_entry() {
    let mut window = window(vec![
        setting("max_subagents", "number", json!(2), json!(2), 1),
        Setting {
            key: "model".into(),
            group: GROUPS[1].into(),
            value: json!("gpt"),
            saved: None,
            source: "default".into(),
            scope: "user".into(),
            application: "new launch".into(),
            restriction: None,
            choices: vec![],
            confirmation: None,
            kind: "text".into(),
            description: "model".into(),
            default: json!("gpt"),
            max_length: 256,
            order: 1,
        },
    ]);
    window.group = 1;
    window.key(key(KeyCode::Char('/')));
    for c in "max".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    assert_eq!(window.entries().len(), 1);
    assert_eq!(window.entries()[0].key, "max_subagents");
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
    assert!(window.search.is_none());
    assert_eq!(window.entries()[window.selected].key, "max_subagents");
    window.key(key(KeyCode::Char('/')));
    window.key(key(KeyCode::Char('z')));
    assert!(window.entries().is_empty());
    window.key(key(KeyCode::Esc));
    assert!(window.search.is_none());
}

#[test]
fn booleans_toggle_without_opening_a_text_editor() {
    let mut window = window(vec![setting(
        "delegation_enabled",
        "boolean",
        json!(false),
        json!(false),
        0,
    )]);
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("boolean changes commit on Enter")
    };
    assert_eq!(update.changes["delegation_enabled"], json!(true));
    assert!(window.editing.is_none());
}

#[test]
fn numbers_accept_only_digits_and_respect_the_entry_length_limit() {
    let mut window = window(vec![setting(
        "max_subagents",
        "number",
        json!(2),
        json!(2),
        1,
    )]);
    window.key(key(KeyCode::Enter));
    window.key(key(KeyCode::Char('x')));
    assert_eq!(window.editing.as_ref().unwrap().1.text(), "2");
    window.key(key(KeyCode::Backspace));
    window.key(key(KeyCode::Char('4')));
    assert_eq!(window.editing.as_ref().unwrap().1.text(), "4");
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("number changes commit on Enter")
    };
    assert_eq!(update.changes["max_subagents"], json!(4));
}

#[test]
fn execution_limits_have_separate_rows_and_preserve_the_quota_object() {
    let quota = json!({
        "max_processes": 4,
        "memory_bytes": 134_217_728,
        "cpu_millis": 2_000,
        "tmp_bytes": 1_048_576,
    });
    let mut window = window(vec![
        setting("quota", "quota", quota, json!({}), 96),
        setting("backend", "enum", json!("bubblewrap"), json!("none"), 32),
    ]);
    window.section = window
        .sections()
        .iter()
        .position(|name| *name == "Tool execution limits")
        .unwrap();
    assert_eq!(window.entries().len(), 4);
    for entry in window.entries() {
        assert!(entry.key.starts_with("quota."));
        assert!(entry.description.contains("bubblewrap backend"));
        assert!(entry.description.contains("not a model or provider quota"));
    }
    let text = render(&window);
    for label in [
        "Tool execution limits",
        "Max concurrent processes",
        "Memory limit (bytes)",
        "CPU limit (millicores)",
        "Temporary storage limit (bytes)",
    ] {
        assert!(text.contains(label), "{label}: {text}");
    }
    assert!(!text.contains('{') && !text.contains('}'), "{text}");

    window.selected = 3;
    window.key(key(KeyCode::Enter));
    assert_eq!(window.editing.as_ref().unwrap().1.text(), "1048576");
    window.key(modified(KeyCode::Char('u'), KeyModifiers::CONTROL));
    for c in "2097152".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("quota changes commit on Enter")
    };
    assert_eq!(update.revision, 2);
    assert_eq!(update.changes.len(), 1);
    assert_eq!(
        update.changes["quota"],
        json!({
            "max_processes": 4,
            "memory_bytes": 134_217_728,
            "cpu_millis": 2_000,
            "tmp_bytes": 2_097_152,
        })
    );
    assert!(update.validate().is_ok());
}

#[test]
fn execution_limits_support_unset_values_and_preserve_saved_limits() {
    let mut quota = setting("quota", "quota", json!({}), json!({}), 96);
    quota.saved = Some(json!({"max_processes": 4, "cpu_millis": 2000}));
    let mut window = window(vec![quota]);
    assert!(render(&window).contains("none"));
    window.key(key(KeyCode::Enter));
    window.key(modified(KeyCode::Char('u'), KeyModifiers::CONTROL));
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("clearing a limit saves it")
    };
    assert_eq!(update.changes["quota"], json!({"cpu_millis": 2000}));
    window.load(Snapshot {
        revision: 3,
        entries: vec![setting(
            "quota",
            "quota",
            update.changes["quota"].clone(),
            json!({}),
            96,
        )],
    });

    window.selected = 1;
    window.key(key(KeyCode::Enter));
    assert_eq!(window.editing.as_ref().unwrap().1.text(), "");
    for c in "16777216".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("an unset limit can be configured")
    };
    assert_eq!(
        update.changes["quota"],
        json!({"memory_bytes": 16777216, "cpu_millis": 2000})
    );
}

#[test]
fn execution_limits_keep_restrictions_and_reject_zero() {
    let mut quota = setting("quota", "quota", json!({}), json!({}), 96);
    quota.restriction = Some("Backend cannot enforce these limits".into());
    let mut restricted = window(vec![quota]);
    assert!(
        restricted
            .entries()
            .iter()
            .all(|entry| entry.restriction.is_some())
    );
    restricted.key(key(KeyCode::Enter));
    assert!(restricted.editing.is_none());

    let mut window = window(vec![setting("quota", "quota", json!({}), json!({}), 96)]);
    window.key(key(KeyCode::Enter));
    window.key(key(KeyCode::Char('0')));
    assert!(matches!(window.key(key(KeyCode::Enter)), Effect::None));
    assert!(window.editing.is_some());
    assert!(window.drafts.is_empty());
}

#[test]
fn list_editors_split_on_commas_and_descriptions_replace_generic_help() {
    let mut window = window(vec![setting(
        "modules",
        "list",
        json!(["read"]),
        json!(["read"]),
        128,
    )]);
    window.key(key(KeyCode::Enter));
    for c in ", write".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("list changes commit on Enter")
    };
    assert_eq!(update.changes["modules"], json!(["read", "write"]));
    let entry = window
        .entries()
        .into_iter()
        .find(|e| e.key == "modules")
        .unwrap();
    assert!(entry.description.contains("modules explanation"));
}

#[test]
fn inline_editor_supports_readline_bindings() {
    let mut window = window(vec![setting(
        "modules",
        "list",
        json!(["alpha", "beta", "gamma"]),
        json!(["alpha", "beta", "gamma"]),
        128,
    )]);
    window.key(key(KeyCode::Enter));
    assert_eq!(
        window.editing.as_ref().unwrap().1.text(),
        "alpha,beta,gamma"
    );
    window.key(modified(KeyCode::Char('w'), KeyModifiers::CONTROL));
    assert_eq!(window.editing.as_ref().unwrap().1.text(), "alpha,beta,");
    window.key(modified(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(window.editing.as_ref().unwrap().1.text(), "");
    for c in "one two".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    window.key(modified(KeyCode::Char('a'), KeyModifiers::CONTROL));
    for c in "X ".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    window.key(modified(KeyCode::Char('e'), KeyModifiers::CONTROL));
    window.key(key(KeyCode::Char('!')));
    assert_eq!(window.editing.as_ref().unwrap().1.text(), "X one two!");
    window.key(modified(KeyCode::Backspace, KeyModifiers::ALT));
    assert_eq!(window.editing.as_ref().unwrap().1.text(), "X one ");
    window.key(modified(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert_eq!(window.editing.as_ref().unwrap().1.text(), "X one two!");
    window.key(modified(
        KeyCode::Char('z'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    assert_eq!(window.editing.as_ref().unwrap().1.text(), "X one ");
    window.key(modified(KeyCode::Char('z'), KeyModifiers::CONTROL));
    window.key(modified(KeyCode::Char('y'), KeyModifiers::CONTROL));
    assert_eq!(window.editing.as_ref().unwrap().1.text(), "X one two!two!");
}

#[test]
fn search_input_supports_readline_bindings() {
    let mut window = window(vec![setting(
        "max_subagents",
        "number",
        json!(2),
        json!(2),
        1,
    )]);
    window.key(key(KeyCode::Char('/')));
    for c in "alpha beta".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    assert_eq!(window.search.as_deref(), Some("alpha beta"));
    window.key(modified(KeyCode::Char('w'), KeyModifiers::CONTROL));
    assert_eq!(window.search.as_deref(), Some("alpha "));
    window.key(modified(KeyCode::Backspace, KeyModifiers::ALT));
    assert_eq!(window.search.as_deref(), Some(""));
    for c in "one two".chars() {
        window.key(key(KeyCode::Char(c)));
    }
    window.key(modified(KeyCode::Char('a'), KeyModifiers::CONTROL));
    window.key(key(KeyCode::Char('X')));
    assert_eq!(window.search.as_deref(), Some("Xone two"));
    window.key(modified(KeyCode::Char('e'), KeyModifiers::CONTROL));
    window.key(modified(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(window.search.as_deref(), Some(""));
}

#[test]
fn path_editor_draws_a_bordered_panel_with_suggestions_and_cursor() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(directory.path().join("data")).unwrap();
    std::fs::create_dir_all(directory.path().join("docs")).unwrap();
    let workspace = directory.path().display().to_string();
    let mut window = paths_window(&workspace);
    open_paths_editor(&mut window);
    window.key(key(KeyCode::Char('d')));

    let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
    terminal
        .draw(|frame| spore_tui::settings::draw(frame, &window, true))
        .unwrap();
    let cursor = terminal.get_cursor_position().unwrap();
    let buffer = terminal.backend().buffer();
    let text = buffer
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(text.contains("Edit Read-only mounts"), "{text}");
    assert!(text.contains("Value: d"), "{text}");
    assert!(text.contains('▸'), "{text}");
    let active = window.path_suggestion % window.path_suggestions.len();
    let suggestion = &window.path_suggestions[active];
    assert!(text.contains(suggestion.as_str()), "{text}");
    assert!(
        text.contains("Tab next · comma-separated · Enter save · Esc cancel"),
        "{text}"
    );
    assert!(!text.contains("Edit read_only_roots:"), "{text}");

    let title_row = (0..32u16)
        .find(|&y| {
            let row = (0..120u16)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>();
            row.contains("Edit Read-only mounts")
        })
        .expect("editor panel title");
    assert_eq!(cursor.y, title_row + 1, "cursor is on the value line");
    let value_row = (0..120)
        .map(|x| buffer[(x, cursor.y)].symbol())
        .collect::<String>();
    let byte = value_row.find("Value: ").expect("value label");
    let value_x = u16::try_from(value_row[..byte].chars().count()).unwrap();
    assert!(
        cursor.x >= value_x + 7,
        "cursor is after the value label: {cursor:?}"
    );
}

#[test]
fn read_only_roots_suggests_workspace_directories_and_tab_cycles() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(directory.path().join("data")).unwrap();
    std::fs::create_dir_all(directory.path().join("docs").join("sub")).unwrap();
    let workspace = directory.path().display().to_string();
    let mut window = paths_window(&workspace);
    open_paths_editor(&mut window);

    window.key(key(KeyCode::Char('d')));
    let suggestions = window.path_suggestions.clone();
    assert_eq!(suggestions.len(), 2, "{suggestions:?}");
    assert!(
        suggestions.iter().any(|path| path.ends_with("data/")),
        "{suggestions:?}"
    );
    assert!(
        suggestions.iter().any(|path| path.ends_with("docs/")),
        "{suggestions:?}"
    );
    let text = render(&window);
    assert!(text.contains("Tab: "), "{text}");
    assert!(text.contains("Tab next"), "{text}");

    window.key(key(KeyCode::Tab));
    let first = window.editing.as_ref().unwrap().1.text();
    assert!(first.ends_with("data/"), "{first}");
    window.key(key(KeyCode::Tab));
    let second = window.editing.as_ref().unwrap().1.text();
    assert!(second.ends_with("docs/"), "{second}");
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("completed paths save like today")
    };
    assert_eq!(update.changes["read_only_roots"], json!([second]));
    assert!(window.path_suggestions.is_empty());
}

#[test]
fn read_only_roots_completes_absolute_tokens() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(directory.path().join("data")).unwrap();
    std::fs::create_dir_all(directory.path().join("docs")).unwrap();
    let workspace = directory.path().display().to_string();
    let mut window = paths_window(&workspace);
    open_paths_editor(&mut window);

    let prefix = format!("{}/d", directory.path().display());
    for character in prefix.chars() {
        window.key(key(KeyCode::Char(character)));
    }
    let suggestions = window.path_suggestions.clone();
    assert!(
        suggestions.iter().any(|path| path.ends_with("data/")),
        "{suggestions:?}"
    );
    assert!(
        suggestions.iter().any(|path| path.ends_with("docs/")),
        "{suggestions:?}"
    );
    let expected = suggestions
        .iter()
        .find(|path| path.ends_with("data/"))
        .unwrap()
        .clone();
    window.key(key(KeyCode::Tab));
    assert_eq!(window.editing.as_ref().unwrap().1.text(), expected);
    let Effect::Apply(update) = window.key(key(KeyCode::Enter)) else {
        panic!("absolute completed paths save")
    };
    assert_eq!(update.changes["read_only_roots"], json!([expected]));
}

#[test]
fn path_completion_preserves_earlier_comma_entries() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(directory.path().join("data")).unwrap();
    std::fs::create_dir_all(directory.path().join("docs")).unwrap();
    let workspace = directory.path().display().to_string();
    let mut window = paths_window(&workspace);
    open_paths_editor(&mut window);

    let first = format!("{}/data", directory.path().display());
    for character in format!("{first}, d").chars() {
        window.key(key(KeyCode::Char(character)));
    }
    let expected = window
        .path_suggestions
        .first()
        .expect("a directory suggestion")
        .clone();
    window.key(key(KeyCode::Tab));
    assert_eq!(
        window.editing.as_ref().unwrap().1.text(),
        format!("{first}, {expected}")
    );
}

#[test]
fn ctrl_backspace_deletes_a_word_like_ctrl_w() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().display().to_string();
    let mut ctrl_w = paths_window(&workspace);
    let mut ctrl_backspace = paths_window(&workspace);
    open_paths_editor(&mut ctrl_w);
    open_paths_editor(&mut ctrl_backspace);
    for window in [&mut ctrl_w, &mut ctrl_backspace] {
        for character in "alpha beta gamma".chars() {
            window.key(key(KeyCode::Char(character)));
        }
    }

    ctrl_w.key(modified(KeyCode::Char('w'), KeyModifiers::CONTROL));
    ctrl_backspace.key(modified(KeyCode::Backspace, KeyModifiers::CONTROL));

    let by_ctrl_w = ctrl_w.editing.as_ref().unwrap().1.text();
    let by_ctrl_backspace = ctrl_backspace.editing.as_ref().unwrap().1.text();
    assert_eq!(
        by_ctrl_backspace, by_ctrl_w,
        "Ctrl+Backspace must delete the same word as Ctrl+W"
    );
    assert_eq!(by_ctrl_w.trim_end(), "alpha beta", "{by_ctrl_w}");
}
