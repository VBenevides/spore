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

/// Composer payload rows, one entry per rendered row, with the border removed.
/// The composer is the bottom-most box on the screen.
fn composer_rows(screen: &[String]) -> Vec<String> {
    let bottom = screen
        .iter()
        .rposition(|row| row.starts_with('╰'))
        .expect("composer bottom border");
    let top = screen[..bottom]
        .iter()
        .rposition(|row| row.starts_with('╭'))
        .expect("composer top border");
    let payload = &screen[top + 1..bottom];
    let scrollbar = payload
        .iter()
        .any(|row| row.chars().rev().nth(1) == Some('█'));
    payload
        .iter()
        .map(|row| {
            let mut cells = row.chars().collect::<Vec<_>>();
            cells.remove(0);
            cells.pop();
            if scrollbar {
                cells.pop();
            }
            cells.into_iter().collect::<String>().trim_end().to_string()
        })
        .collect()
}

/// Concatenated payload, used for inputs without word wrapping.
fn composer_payload(screen: &[String]) -> String {
    composer_rows(screen).concat()
}

#[test]
fn idle_escape_keeps_the_composer_draft_visible() {
    let mut state = ClientState::default();
    let editor = typed("Keep this draft");
    let mut cancel = spore_tui::CancelGuard::default();
    for now in [0, 100] {
        assert!(!state.composer_escape(&mut cancel, now));
        assert!(!state.cancel_prompt);
        assert_eq!(editor.text(), "Keep this draft");
        assert_eq!(
            composer_payload(&rows(80, 20, &state, &editor)),
            editor.text()
        );
    }
}

#[test]
fn busy_escape_requires_two_presses_and_idle_escape_resets_the_guard() {
    let mut state = ClientState::default();
    let mut cancel = spore_tui::CancelGuard::default();
    state.busy = true;
    state.active_turn = Some("turn-1".into());
    assert!(!state.composer_escape(&mut cancel, 0));
    assert!(state.cancel_prompt);
    state.busy = false;
    assert!(!state.composer_escape(&mut cancel, 10));
    state.busy = true;
    assert!(!state.composer_escape(&mut cancel, 20));
    assert!(state.composer_escape(&mut cancel, 30));
    assert!(!state.cancel_prompt);
}

#[test]
fn a_wrapped_composer_line_renders_each_character_once() {
    let state = ClientState::default();
    let text = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let screen = rows(40, 20, &state, &typed(text));
    let payload = composer_payload(&screen);
    assert_eq!(payload, text, "wrapped rows must concatenate to the input");
    assert_eq!(
        composer_rows(&screen).len(),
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

/// Selected composer cells carry a background so the shift range is visible.
#[test]
fn selected_composer_text_renders_with_a_selection_background() {
    let state = ClientState::default();
    let mut editor = typed("hello world");
    editor.buffer_start();
    editor.select_right();
    editor.select_right();
    let ui = Interaction::default();
    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw_interactive(frame, &state, &editor, 0, &ui))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let row = (0..20)
        .find(|row| buffer[(0, *row)].symbol() == "│" && buffer[(1, *row)].symbol() == "h")
        .expect("composer row");
    let start = (0..60)
        .find(|column| buffer[(*column, row)].symbol() == "h")
        .expect("first payload cell");
    let plain = buffer[(start + 2, row)].bg;
    assert_ne!(
        buffer[(start, row)].bg,
        plain,
        "selected cell is highlighted"
    );
    assert_ne!(buffer[(start + 1, row)].bg, plain);
    assert_eq!(
        buffer[(start + 2, row)].bg,
        plain,
        "cells after the selection stay plain"
    );
    assert_eq!(
        buffer[(start + 2, row)].symbol(),
        "l",
        "highlight covers exactly the selected characters"
    );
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
        composer_rows(&screen).len(),
        8,
        "the composer clamps to eight rows: {screen:?}"
    );
}
