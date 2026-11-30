//! Composer rendering regression: a wrapped line must show each character once.

use ratatui::{Terminal, backend::TestBackend};
use spore_tui::{ClientState, Editor, commands::Interaction};

fn rows(width: u16, height: u16, state: &ClientState, editor: &Editor) -> Vec<String> {
    let ui = Interaction::default();
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw_interactive(frame, state, editor, 0, &ui))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|row| {
            (0..width)
                .map(|column| buffer[(column, row)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

fn typed(text: &str) -> Editor {
    let mut editor = Editor::default();
    for character in text.chars() {
        editor.insert(character);
    }
    editor
}

/// Composer payload rows, one entry per rendered row, with the gutter removed.
fn composer_rows(screen: &[String]) -> Vec<String> {
    screen
        .iter()
        .filter(|row| row.contains('▎'))
        .map(|row| {
            row.split_once('▎')
                .map(|(_, text)| text.trim_start().to_string())
                .unwrap_or_default()
        })
        .collect()
}

/// Concatenated payload, used for inputs without word wrapping.
fn composer_payload(screen: &[String]) -> String {
    composer_rows(screen).concat()
}

#[test]
fn a_wrapped_composer_line_renders_each_character_once() {
    let state = ClientState::default();
    let text = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let screen = rows(40, 20, &state, &typed(text));
    let payload = composer_payload(&screen);
    assert_eq!(payload, text, "wrapped rows must concatenate to the input");
    assert_eq!(
        screen.iter().filter(|row| row.contains('▎')).count(),
        2,
        "38 columns of payload need two rows: {screen:?}"
    );
}

#[test]
fn word_wrapped_composer_rows_do_not_repeat_text() {
    let state = ClientState::default();
    let text = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike";
    let screen = rows(40, 20, &state, &typed(text));
    let payload = composer_rows(&screen)
        .iter()
        .flat_map(|row| row.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(payload, text, "no word may repeat across rows: {screen:?}");
}

#[test]
fn a_tall_wrapped_composer_keeps_the_tail_visible() {
    let state = ClientState::default();
    let text = "0123456789".repeat(40);
    let screen = rows(40, 20, &state, &typed(&text));
    let payload = composer_payload(&screen);
    assert!(
        text.ends_with(payload.trim_end()),
        "the visible rows must be the tail of the input: {screen:?}"
    );
    assert_eq!(
        screen.iter().filter(|row| row.contains('▎')).count(),
        8,
        "the composer clamps to eight rows: {screen:?}"
    );
}
