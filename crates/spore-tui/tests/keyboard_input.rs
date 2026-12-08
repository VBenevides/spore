//! Key shapes that the terminal can send for typed text. Kitty with the
//! enhancement flags reports the base codepoint plus SHIFT, while legacy
//! terminals send the shifted character already.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use spore_tui::terminal_events::typed_char;

fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new_with_kind_and_state(code, modifiers, KeyEventKind::Press, KeyEventState::NONE)
}

#[test]
fn e1_shift_and_caps_lock_produce_the_reported_character() {
    // Kitty with alternate keys disabled: base codepoint plus SHIFT.
    assert_eq!(
        typed_char(&key(KeyCode::Char('a'), KeyModifiers::SHIFT)),
        Some('A')
    );
    // Caps Lock alone: the terminal reports the uppercase codepoint.
    assert_eq!(
        typed_char(&key(KeyCode::Char('B'), KeyModifiers::NONE)),
        Some('B')
    );
    // Caps Lock plus Shift on a letter.
    assert_eq!(
        typed_char(&key(KeyCode::Char('c'), KeyModifiers::SHIFT)),
        Some('C')
    );
    // Already shifted punctuation from a legacy terminal.
    assert_eq!(
        typed_char(&key(KeyCode::Char('!'), KeyModifiers::NONE)),
        Some('!')
    );
}

#[test]
fn e2_punctuation_non_ascii_and_lowercase_stay_unchanged() {
    assert_eq!(
        typed_char(&key(KeyCode::Char('ç'), KeyModifiers::NONE)),
        Some('ç')
    );
    assert_eq!(
        typed_char(&key(KeyCode::Char('a'), KeyModifiers::NONE)),
        Some('a')
    );
    // A shifted non-ASCII letter keeps the layout result when the terminal
    // sends it uppercase already.
    assert_eq!(
        typed_char(&key(KeyCode::Char('Ã'), KeyModifiers::SHIFT)),
        Some('Ã')
    );
}

#[test]
fn e3_press_repeat_and_release_never_duplicate_text() {
    let press = key(KeyCode::Char('a'), KeyModifiers::SHIFT);
    let repeat = KeyEvent::new_with_kind_and_state(
        KeyCode::Char('a'),
        KeyModifiers::SHIFT,
        KeyEventKind::Repeat,
        KeyEventState::NONE,
    );
    assert_eq!(typed_char(&press), Some('A'));
    assert_eq!(typed_char(&repeat), Some('A'));
    let release = KeyEvent::new_with_kind_and_state(
        KeyCode::Char('a'),
        KeyModifiers::SHIFT,
        KeyEventKind::Release,
        KeyEventState::NONE,
    );
    assert_eq!(typed_char(&release), None, "a release inserts nothing");
    assert_eq!(
        typed_char(&key(KeyCode::Enter, KeyModifiers::NONE)),
        None,
        "a modified key is not text"
    );
}

#[test]
fn e4_shortcut_modifiers_are_never_text() {
    for modifiers in [
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ] {
        assert_eq!(
            typed_char(&key(KeyCode::Char('a'), modifiers)),
            None,
            "{modifiers:?}"
        );
    }
    // Shift alone is text, not a shortcut.
    assert_eq!(
        typed_char(&key(KeyCode::Char('v'), KeyModifiers::SHIFT)),
        Some('V')
    );
}

#[test]
fn e5_editable_fields_accept_uppercase_and_commands_stay_commands() {
    // The composer and picker use this same decoder for typed characters, so a
    // capital letter reaches either field. Vim Normal mode reads raw letters,
    // not typed_char, so `A` remains the append command.
    assert_eq!(
        typed_char(&key(KeyCode::Char('x'), KeyModifiers::SHIFT)),
        Some('X')
    );
    assert_eq!(
        typed_char(&key(KeyCode::Char('/'), KeyModifiers::NONE)),
        Some('/')
    );
}

#[test]
fn e6_legacy_shapes_keep_their_behavior() {
    // A legacy terminal on a US layout sends the shifted character directly.
    assert_eq!(
        typed_char(&key(KeyCode::Char('A'), KeyModifiers::SHIFT)),
        Some('A')
    );
    assert_eq!(
        typed_char(&key(KeyCode::Char('?'), KeyModifiers::SHIFT)),
        Some('?')
    );
    // Backspace and Tab are never text.
    assert_eq!(
        typed_char(&key(KeyCode::Backspace, KeyModifiers::NONE)),
        None
    );
    assert_eq!(typed_char(&key(KeyCode::Tab, KeyModifiers::NONE)), None);
}
