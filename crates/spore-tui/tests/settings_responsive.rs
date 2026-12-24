use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_protocol::settings::{GROUPS, Setting, Snapshot};
use spore_tui::{
    ClientState, Editor,
    commands::Interaction,
    settings::{Effect, Focus, Window},
};
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}
fn window() -> Window {
    let mut w = Window::default();
    w.load(Snapshot {
        revision: 1,
        entries: vec![
            Setting {
                key: "provider".into(),
                group: GROUPS[1].into(),
                value: json!("codex"),
                saved: None,
                source: "launch".into(),
                scope: "user default".into(),
                application: "new trusted launch".into(),
                restriction: None,
                choices: vec![],
                confirmation: None,
                kind: "text".into(),
                description: "Provider identity.".into(),
                default: serde_json::Value::Null,
                max_length: 256,
                order: 1,
            },
            Setting {
                key: "model".into(),
                group: GROUPS[1].into(),
                value: json!("unicode-模型-long"),
                saved: None,
                source: "launch".into(),
                scope: "user default".into(),
                application: "new trusted launch".into(),
                restriction: None,
                choices: vec![],
                confirmation: None,
                kind: "text".into(),
                description: "Model identity.".into(),
                default: serde_json::Value::Null,
                max_length: 256,
                order: 2,
            },
            Setting {
                key: "interface.colors".into(),
                group: GROUPS[4].into(),
                value: json!(true),
                saved: None,
                source: "default".into(),
                scope: "user".into(),
                application: "new trusted launch".into(),
                restriction: None,
                choices: vec![],
                confirmation: None,
                kind: "boolean".into(),
                description: "Use semantic colors.".into(),
                default: json!(true),
                max_length: 0,
                order: 1,
            },
        ],
    });
    w.open_group(1);
    w
}
#[test]
fn focus_toggles_between_sections_and_fields_and_editors_own_letters() {
    let mut w = window();
    // Model rows now open a picker; fallback remains a free-text route editor.
    w.snapshot.as_mut().unwrap().entries[1].key = "fallback".into();
    assert_eq!(w.focus, Focus::Fields);
    w.key(key(KeyCode::Tab));
    assert_eq!(w.focus, Focus::Sections);
    w.key(key(KeyCode::Tab));
    assert_eq!(w.focus, Focus::Fields);
    w.key(key(KeyCode::BackTab));
    assert_eq!(w.focus, Focus::Sections);
    w.key(key(KeyCode::Enter));
    assert_eq!(w.focus, Focus::Fields);
    // The free-text route row lives in `Routing`, which sorts before the model
    // section, so select it by name instead of by position.
    w.select_section("Routing");
    w.selected = 0;
    w.key(key(KeyCode::Enter));
    for c in ['a', 'm', 'l', 'd'] {
        assert!(matches!(w.key(key(KeyCode::Char(c))), Effect::None));
    }
    assert!(w.editing.as_ref().unwrap().1.text().ends_with("amld"));
    let before = w.editing.as_ref().unwrap().1.text();
    w.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert_eq!(w.editing.as_ref().unwrap().1.text(), before);
    w.key(key(KeyCode::Esc));
    assert!(w.editing.is_none());
    assert!(w.drafts.is_empty());
    w.saving = true;
    assert!(matches!(w.key(key(KeyCode::Esc)), Effect::Close));
}
#[test]
fn dirty_exit_has_three_explicit_choices_and_escape_keeps_edits() {
    let mut w = window();
    w.drafts.insert("model".into(), json!("new"));
    w.key(key(KeyCode::Esc));
    assert!(w.confirm_discard);
    w.key(key(KeyCode::Esc));
    assert!(!w.confirm_discard);
    assert!(!w.drafts.is_empty());
    w.key(key(KeyCode::Esc));
    assert!(matches!(w.key(key(KeyCode::Char('s'))), Effect::Apply(_)));
    w.saving = false;
    w.message = "Save failed".into();
    assert!(!w.drafts.is_empty());
    w.confirm_discard = true;
    assert!(matches!(w.key(key(KeyCode::Char('d'))), Effect::Close));
}
#[test]
fn layouts_keep_rail_rows_and_hints_visible_without_panicking() {
    for (width, height) in [
        (120, 40),
        (100, 40),
        (80, 24),
        (60, 16),
        (45, 16),
        (20, 8),
        (12, 5),
    ] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut ui = Interaction::default();
        ui.settings = Some(window());
        terminal
            .draw(|f| {
                spore_tui::ui::draw_interactive(
                    f,
                    &ClientState::default(),
                    &Editor::default(),
                    0,
                    &ui,
                )
            })
            .unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        assert!(text.contains("Settings"));
        if width >= 60 && height >= 16 {
            assert!(text.contains("General"));
            assert!(text.contains("a Save"));
            assert!(text.contains("Enter change"));
            assert!(
                !text.contains("Source:"),
                "technical details start collapsed"
            );
        }
    }
}
#[test]
fn switch_tabs_from_any_pane_and_keep_the_section_selection() {
    use spore_tui::settings::{TAB_INTERFACE, TAB_LABELS};
    assert_eq!(TAB_INTERFACE, 0, "General owns the Interface section");
    assert_eq!(TAB_LABELS[TAB_INTERFACE], "General");
    assert!(!TAB_LABELS.contains(&"Interface"));
    assert_eq!(GROUPS.len(), 8, "extensions join the protocol groups");
    assert_eq!(TAB_LABELS.len(), 7);
    assert_eq!(TAB_LABELS[5], "Extensions");
    assert_eq!(TAB_LABELS[6], "Experimental");
    assert_eq!(GROUPS[5], "Compaction");
    assert!(!TAB_LABELS.contains(&"Compaction"));
    assert_eq!(GROUPS[6], "API Proxy");
    assert_eq!(TAB_LABELS[4], "API Proxy");
    // Sandbox has its own tab between the tools and the proxy.
    assert_eq!(TAB_LABELS[3], "Sandbox");
    assert_eq!(GROUPS[3], "Sandbox");
    let mut w = window();
    w.group = TAB_INTERFACE;
    w.section = 0;
    w.key(key(KeyCode::Left));
    assert_eq!(w.group, 6, "the last tab is Experimental");
    assert_eq!(w.section, 0);
    w.focus = Focus::Sections;
    w.key(key(KeyCode::Right));
    assert_eq!(w.group, 0);
    w.key(key(KeyCode::Down));
    assert_eq!(w.group, 0, "Down moves inside the rail, not between tabs");
}
