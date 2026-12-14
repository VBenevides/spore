use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;
use spore_tui::settings::{Focus, TAB_LABELS, Window};

fn window(tab: usize, focus: Focus) -> Window {
    let mut entries: Vec<spore_protocol::settings::Setting> = Vec::new();
    for (group, keys) in [
        ("General", vec!["mode", "max_subagents"]),
        ("Auth & Models", vec!["model", "auth.codex"]),
        ("AI Capabilities", vec!["tools.exec", "tools.read"]),
        ("Sandbox", vec!["backend", "sandbox_network"]),
        ("API Proxy", vec!["api_proxy.enabled", "api_proxy.port"]),
        ("Extensions", vec!["extensions.typst", "extensions.ouro"]),
    ] {
        for key in keys {
            entries.push(
                serde_json::from_value(json!({
                    "key":key,"group":group,"value":true,"saved":null,
                    "source":"test","scope":"test","application":"now",
                    "restriction":null,"choices":[],"kind":"boolean",
                    "description":"test","default":true,"max_length":0,"order":0
                }))
                .unwrap(),
            );
        }
    }
    let mut window = Window {
        snapshot: Some(spore_protocol::settings::Snapshot {
            revision: 0,
            entries,
        }),
        ..Window::default()
    };
    window.open_group(tab);
    window.focus = focus;
    window
}

#[test]
fn hjkl_follow_the_exact_arrow_paths_in_every_tab_and_pane() {
    for tab in 0..TAB_LABELS.len() {
        for focus in [Focus::Sections, Focus::Fields] {
            let mut vim = window(tab, focus);
            let mut arrows = window(tab, focus);
            for (letter, arrow) in [
                ('j', KeyCode::Down),
                ('k', KeyCode::Up),
                ('l', KeyCode::Right),
                ('h', KeyCode::Left),
            ] {
                let a = vim.key(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::NONE));
                let b = arrows.key(KeyEvent::new(arrow, KeyModifiers::NONE));
                assert_eq!(std::mem::discriminant(&a), std::mem::discriminant(&b));
                assert_eq!(
                    (vim.group, vim.section, vim.selected, vim.catalog_column),
                    (
                        arrows.group,
                        arrows.section,
                        arrows.selected,
                        arrows.catalog_column
                    )
                );
                assert_eq!(vim.drafts, arrows.drafts);
                assert!(vim.search.is_none());
            }
        }
    }
}

#[test]
fn hjkl_remain_literal_characters_in_search_and_text_editors() {
    let mut window = window(0, Focus::Fields);
    window.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
    for c in "hjkl".chars() {
        window.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert_eq!(window.search.as_deref(), Some("hjkl"));
    window.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    window.editing = Some(("model".into(), Default::default()));
    for c in "hjkl".chars() {
        window.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert_eq!(window.editing.as_ref().unwrap().1.text(), "hjkl");
}
