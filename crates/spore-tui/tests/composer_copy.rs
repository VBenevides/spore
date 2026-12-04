use spore_tui::Editor;

#[test]
fn selection_copy_preserves_unicode_and_the_draft() {
    let mut editor = Editor::default();
    for character in "hello 世界".chars() {
        editor.insert(character);
    }
    assert_eq!(editor.selected_text(), None);
    editor.select_all();
    assert_eq!(editor.selected_text().as_deref(), Some("hello 世界"));
    assert_eq!(editor.text(), "hello 世界");
    editor.insert_paste("replacement");
    assert_eq!(editor.text(), "replacement");
}

#[test]
fn selection_copy_expands_a_complete_paste_marker() {
    let mut editor = Editor::default();
    let payload = "long paste\n".repeat(1000);
    editor.insert_paste(&payload);
    editor.select_all();
    assert_eq!(editor.selected_text(), Some(payload));
}
