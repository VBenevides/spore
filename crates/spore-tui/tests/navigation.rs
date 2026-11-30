use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as M};
use spore_protocol::Command;
use spore_tui::{ClientState, navigation};
#[test]
fn repeated_save_keys_do_not_create_additional_toggles() {
    let mut key = KeyEvent::new(KeyCode::Char('s'), M::CONTROL);
    assert!(navigation::favorite_toggle(key));
    key.kind = crossterm::event::KeyEventKind::Repeat;
    assert!(!navigation::favorite_toggle(key));
    key.kind = crossterm::event::KeyEventKind::Release;
    assert!(!navigation::favorite_toggle(key));
}
#[test]
fn shortcuts_distinguish_one_page_from_favorites_and_latest() {
    let mut state = ClientState::default();
    state.snapshot = serde_json::json!({"session":"session"});
    state.pages.index = Some(4);
    state.pages.prompt_id = Some(50);
    for (code, direction) in [
        (KeyCode::Char('h'), -1),
        (KeyCode::Left, -1),
        (KeyCode::Char('l'), 1),
        (KeyCode::Right, 1),
    ] {
        assert!(
            matches!(navigation::command(KeyEvent::new(code,M::ALT),&state),Some(Command::ReadInteraction{index:Some(4),direction:d,tail:true,..}) if d==direction)
        );
        assert!(
            matches!(navigation::command(KeyEvent::new(code,M::ALT|M::CONTROL),&state),Some(Command::ReadFavorite{prompt_id:Some(50),direction:d,..}) if d==direction)
        );
        assert!(navigation::command(KeyEvent::new(code, M::NONE), &state).is_none());
    }
    assert!(matches!(
        navigation::command(KeyEvent::new(KeyCode::End, M::ALT), &state),
        Some(Command::ReadInteraction {
            index: None,
            direction: 0,
            tail: true,
            ..
        })
    ));
    assert!(
        navigation::command(KeyEvent::new(KeyCode::End, M::ALT | M::CONTROL), &state).is_none()
    );
}

#[test]
fn a_detached_page_is_not_reached_from_the_last_main_page() {
    let mut state = ClientState::default();
    state.snapshot = serde_json::json!({"session":"session"});
    state.pages.index = Some(9);
    state.pages.total = 10;
    state.pages.main_total = 10;
    state.pages.detached_pages = vec![spore_tui::pages::DetachedPage {
        session: "side-session".into(),
        index: Some(0),
        total: 1,
        origin: 4,
        origin_total: 5,
        ordinal: 1,
    }];

    assert!(
        matches!(
            navigation::command(KeyEvent::new(KeyCode::Right, M::ALT), &state),
            Some(Command::ReadInteraction {
                index: Some(9),
                direction: 1,
                tail: true,
                session: None,
                ..
            })
        ),
        "a detached page from an earlier main page is not appended after the last page"
    );
}

#[test]
fn detached_pages_interleave_after_their_origin_page() {
    let mut state = ClientState::default();
    state.snapshot = serde_json::json!({"session":"session"});
    state.pages.index = Some(3);
    state.pages.total = 5;
    state.pages.main_total = 5;
    state.pages.detached_pages = vec![
        spore_tui::pages::DetachedPage {
            session: "side-one".into(),
            index: Some(0),
            total: 1,
            origin: 3,
            origin_total: 5,
            ordinal: 1,
        },
        spore_tui::pages::DetachedPage {
            session: "side-two".into(),
            index: Some(0),
            total: 1,
            origin: 3,
            origin_total: 5,
            ordinal: 2,
        },
    ];

    assert!(
        matches!(navigation::command(KeyEvent::new(KeyCode::Right, M::ALT), &state),Some(Command::ReadInteraction{index:Some(0),direction:0,tail:true,session:Some(session),..}) if session=="side-one"),
        "the origin page is followed by Detached [1] at its newest chunk"
    );

    // Holding Detached [1], the same key reads Detached [2].
    state.pages.view_detached = Some("side-one".into());
    state.pages.session = Some("side-one".into());
    state.pages.origin = Some(3);
    assert!(
        matches!(navigation::command(KeyEvent::new(KeyCode::Right, M::ALT), &state),Some(Command::ReadInteraction{index:Some(0),direction:0,tail:true,session:Some(session),..}) if session=="side-two"),
        "Detached [1] is followed by Detached [2] at its newest chunk"
    );

    // The last detached page from this origin is followed by the next main page.
    state.pages.view_detached = Some("side-two".into());
    state.pages.session = Some("side-two".into());
    assert!(
        matches!(
            navigation::command(KeyEvent::new(KeyCode::Right, M::ALT), &state),
            Some(Command::ReadInteraction {
                index: Some(3),
                direction: 1,
                tail: true,
                session: None,
                ..
            })
        ),
        "the last detached page returns to the main sequence"
    );
}

#[test]
fn alt_left_reverses_the_detached_sequence() {
    let mut state = ClientState::default();
    state.snapshot = serde_json::json!({"session":"session"});
    state.pages.index = Some(0);
    state.pages.total = 1;
    state.pages.main_total = 5;
    state.pages.view_detached = Some("side-two".into());
    state.pages.session = Some("side-two".into());
    state.pages.origin = Some(3);
    state.pages.detached_pages = vec![
        spore_tui::pages::DetachedPage {
            session: "side-one".into(),
            index: Some(0),
            total: 1,
            origin: 3,
            origin_total: 5,
            ordinal: 1,
        },
        spore_tui::pages::DetachedPage {
            session: "side-two".into(),
            index: Some(0),
            total: 1,
            origin: 3,
            origin_total: 5,
            ordinal: 2,
        },
    ];

    assert!(
        matches!(navigation::command(KeyEvent::new(KeyCode::Left, M::ALT), &state),Some(Command::ReadInteraction{index:Some(0),direction:0,tail:true,session:Some(session),..}) if session=="side-one"),
        "Detached [2] steps back to Detached [1] at its newest chunk"
    );

    // From Detached [1], the same key returns to the main origin page.
    state.pages.view_detached = Some("side-one".into());
    state.pages.session = Some("side-one".into());
    assert!(matches!(
        navigation::command(KeyEvent::new(KeyCode::Left, M::ALT), &state),
        Some(Command::ReadInteraction {
            index: Some(3),
            direction: 0,
            tail: true,
            session: None,
            ..
        })
    ));
}
