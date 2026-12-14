use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use spore_tui::settings::{TAB_LABELS, Window};

fn press(window: &mut Window, c: char) {
    window.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
}

#[test]
fn ordinary_typing_and_slash_never_start_settings_search() {
    for tab in 0..TAB_LABELS.len() {
        let mut window = Window::default();
        window.open_group(tab);
        for c in ['s', 'q', 'z', '/', 'é', '1'] {
            press(&mut window, c);
            assert!(window.search.is_none(), "{c:?} started search in tab {tab}");
        }
    }
}

#[test]
fn only_explicit_shortcuts_start_an_empty_query_and_then_accept_text() {
    for shortcut in ['f', '\\'] {
        for tab in 0..TAB_LABELS.len() {
            let mut window = Window::default();
            window.open_group(tab);
            window.key(KeyEvent::new(
                KeyCode::Char(shortcut),
                KeyModifiers::CONTROL,
            ));
            assert!(window.search.is_none());
            press(&mut window, shortcut);
            assert_eq!(window.search.as_deref(), Some(""));
            for c in "foo\\bar/".chars() {
                press(&mut window, c);
            }
            assert_eq!(window.search.as_deref(), Some("foo\\bar/"));
            window.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            assert!(window.search.is_none());
        }
    }
}
