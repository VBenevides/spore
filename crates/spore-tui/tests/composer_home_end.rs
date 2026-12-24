//! Home and End move within the drawn row, not the whole logical line.

use spore_tui::Editor;

fn editor(text: &str) -> Editor {
    let mut editor = Editor::default();
    for character in text.chars() {
        editor.insert(character);
    }
    editor
}

/// Put the caret before the character at `index`.
fn caret_at(editor: &mut Editor, index: usize) {
    editor.buffer_start();
    for _ in 0..index {
        editor.right();
    }
}

fn index(editor: &Editor) -> usize {
    editor.before_cursor().chars().count()
}

// Width 10 wraps "aaaa bbbb cccc dddd eeee" into the rows
// "aaaa bbbb ", "cccc dddd ", "eeee".
const TEXT: &str = "aaaa bbbb cccc dddd eeee";

#[test]
fn e1_home_and_end_use_the_row_that_holds_the_caret() {
    let mut e = editor(TEXT);
    caret_at(&mut e, 13);
    e.home_visual(10);
    assert_eq!(index(&e), 10, "start of the second row");
    caret_at(&mut e, 13);
    e.end_visual(10);
    assert_eq!(
        index(&e),
        19,
        "end of the second row, before its trailing space"
    );
}

#[test]
fn e2_home_at_a_row_start_stays_on_that_row() {
    let mut e = editor(TEXT);
    caret_at(&mut e, 10);
    e.home_visual(10);
    assert_eq!(index(&e), 10);
}

#[test]
fn e3_end_never_moves_into_the_next_row() {
    let mut e = editor(TEXT);
    caret_at(&mut e, 12);
    e.end_visual(10);
    let first = index(&e);
    e.end_visual(10);
    assert_eq!(index(&e), first, "End is idempotent");
    assert!(first < 20, "stays inside the second row");
}

#[test]
fn e4_an_empty_or_short_buffer_behaves_as_before() {
    let mut e = Editor::default();
    e.home_visual(10);
    e.end_visual(10);
    assert_eq!(index(&e), 0);
    let mut e = editor("short");
    caret_at(&mut e, 2);
    e.end_visual(10);
    assert_eq!(index(&e), 5);
    e.home_visual(10);
    assert_eq!(index(&e), 0);
}

#[test]
fn e5_wide_characters_and_tabs_follow_the_drawn_rows() {
    // Each wide character is two columns, so five fit in ten columns.
    let mut e = editor("世世世世世世世");
    caret_at(&mut e, 6);
    e.home_visual(10);
    assert_eq!(index(&e), 5);
    caret_at(&mut e, 6);
    e.end_visual(10);
    assert_eq!(index(&e), 7);
    // A tab expands to four columns, so "a\tbbbbbbb" wraps inside the word.
    let mut e = editor("a\tb c d e");
    caret_at(&mut e, 9);
    e.home_visual(6);
    let home = index(&e);
    assert!(home > 0 && home < 9, "{home}");
}

#[test]
fn e6_hard_newlines_still_bound_the_row() {
    let mut e = editor("one\ntwo three four five");
    caret_at(&mut e, 5);
    e.home_visual(10);
    assert_eq!(index(&e), 4, "the row starts after the newline");
    caret_at(&mut e, 5);
    e.end_visual(10);
    assert_eq!(
        index(&e),
        13,
        "the row \"two three \" ends before its space"
    );
    let mut e = editor("one\ntwo");
    caret_at(&mut e, 1);
    e.end_visual(10);
    assert_eq!(index(&e), 3, "a row that ends at a newline ends before it");
}

#[test]
fn e7_a_new_width_gives_new_rows() {
    let mut e = editor(TEXT);
    caret_at(&mut e, 13);
    e.home_visual(10);
    assert_eq!(index(&e), 10);
    caret_at(&mut e, 13);
    e.home_visual(20);
    assert_eq!(index(&e), 0, "one row holds the first twenty columns");
}

#[test]
fn e8_shift_extends_the_selection_to_the_row_edge() {
    let mut e = editor(TEXT);
    caret_at(&mut e, 13);
    e.select_home_visual(10);
    assert_eq!(e.selected_text().as_deref(), Some("ccc"));
    e.select_end_visual(10);
    assert_eq!(
        e.selected_text().as_deref(),
        Some("c dddd"),
        "the anchor stays at the first caret and the selection reaches the row end"
    );
    let mut e = editor(TEXT);
    caret_at(&mut e, 13);
    e.select_end_visual(10);
    assert_eq!(e.selected_text().as_deref(), Some("c dddd"));
}

#[test]
fn e10_a_token_wider_than_the_width_is_split_by_rows() {
    let mut e = editor("abcdefghijklmnopqrstuvwxyz");
    caret_at(&mut e, 13);
    e.home_visual(5);
    assert_eq!(index(&e), 10);
    caret_at(&mut e, 13);
    e.end_visual(5);
    assert_eq!(index(&e), 14);
    e.home_visual(1);
    assert!(index(&e) <= 14, "a one-column width ends");
}

#[test]
fn e9_vim_insert_mode_uses_the_drawn_row_and_normal_mode_keeps_the_line() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use spore_tui::vim::Vim;
    let press = |vim: &mut Vim, e: &mut Editor, code| {
        vim.key(KeyEvent::new(code, KeyModifiers::NONE), e);
    };
    let mut vim = Vim::default();
    vim.set_composer_width(10);
    let mut e = editor(TEXT);
    // Enter insert mode, then Home goes to the row start.
    press(&mut vim, &mut e, KeyCode::Char('i'));
    caret_at(&mut e, 13);
    press(&mut vim, &mut e, KeyCode::Home);
    assert_eq!(index(&e), 10);
    caret_at(&mut e, 13);
    press(&mut vim, &mut e, KeyCode::End);
    assert_eq!(index(&e), 19);
    // Normal mode: `0` still goes to the start of the logical line.
    press(&mut vim, &mut e, KeyCode::Esc);
    caret_at(&mut e, 13);
    press(&mut vim, &mut e, KeyCode::Char('0'));
    assert_eq!(index(&e), 0);
}
