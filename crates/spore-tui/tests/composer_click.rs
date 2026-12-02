use spore_tui::Editor;

fn editor(text: &str) -> Editor {
    let mut editor = Editor::default();
    for character in text.chars() {
        editor.insert(character);
    }
    editor
}

#[test]
fn click_places_the_caret_and_drops_a_selection() {
    let mut editor = editor("hello\nworld");
    editor.select_all();
    editor.place_caret(1, 2, 20);
    assert_eq!(editor.before_cursor(), "hello\nwo");
    assert!(!editor.has_selection());
    editor.place_caret(0, 18, 20);
    assert_eq!(editor.before_cursor(), "hello");
}

#[test]
fn clicks_follow_wrapped_rows_tabs_and_wide_characters() {
    let mut editor = editor("abcdefghij");
    editor.place_caret(1, 2, 5);
    assert_eq!(editor.before_cursor(), "abcdefg");
    let mut editor = self::editor("世a\tend");
    editor.place_caret(0, 2, 20);
    assert_eq!(editor.before_cursor(), "世");
    editor.place_caret(0, 4, 20);
    assert_eq!(editor.before_cursor(), "世a\t");
}
