use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use spore_tui::{
    Editor,
    vim::{Mode, Vim},
};
fn setup(text: &str) -> (Vim, Editor) {
    let mut editor = Editor::default();
    for c in text.chars() {
        editor.insert(c);
    }
    editor.buffer_start();
    (Vim::default(), editor)
}
fn keys(vim: &mut Vim, editor: &mut Editor, text: &str) {
    for c in text.chars() {
        vim.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), editor);
    }
}
fn esc(vim: &mut Vim, editor: &mut Editor) -> bool {
    vim.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), editor)
}
#[test]
fn unicode_and_large_paste_payloads_survive_vim_undo() {
    let (mut vim, mut editor) = setup("世界 word");
    keys(&mut vim, &mut editor, "dw");
    assert_eq!(editor.text(), "word");
    keys(&mut vim, &mut editor, "u");
    assert_eq!(editor.text(), "世界 word");
    let payload = "long pasted text\n".repeat(1000);
    let (mut vim, mut editor) = setup("");
    keys(&mut vim, &mut editor, "i");
    editor.insert_paste(&payload);
    esc(&mut vim, &mut editor);
    assert_eq!(editor.expanded_text(), payload);
    keys(&mut vim, &mut editor, "u");
    assert_eq!(editor.text(), "");
}

#[test]
fn motions_counts_operators_and_find() {
    for (command, expected) in [
        ("dw", "two three"),
        ("2dw", "three"),
        ("d2w", "three"),
        ("x", "ne two three"),
        ("d$", ""),
    ] {
        let (mut vim, mut editor) = setup("one two three");
        keys(&mut vim, &mut editor, command);
        assert_eq!(editor.text(), expected, "{command}");
    }
    let (mut vim, mut editor) = setup("one two three");
    keys(&mut vim, &mut editor, "w");
    assert_eq!(editor.before_cursor(), "one ");
    keys(&mut vim, &mut editor, "e");
    assert_eq!(editor.before_cursor(), "one tw");
    keys(&mut vim, &mut editor, "b");
    assert_eq!(editor.before_cursor(), "one ");
    keys(&mut vim, &mut editor, "0ft");
    assert_eq!(editor.before_cursor(), "one ");
    keys(&mut vim, &mut editor, "$F ");
    assert_eq!(editor.before_cursor(), "one two");
    keys(&mut vim, &mut editor, "0tt");
    assert_eq!(editor.before_cursor(), "one");
    keys(&mut vim, &mut editor, "$T ");
    assert_eq!(editor.before_cursor(), "one two ");
}
#[test]
fn insertion_change_visual_and_repeat_are_undoable() {
    let (mut vim, mut editor) = setup("one two");
    keys(&mut vim, &mut editor, "cwnew");
    assert_eq!(vim.mode, Mode::Insert);
    assert!(esc(&mut vim, &mut editor));
    assert_eq!(editor.text(), "new two");
    keys(&mut vim, &mut editor, "u");
    assert_eq!(editor.text(), "one two");
    let (mut vim, mut editor) = setup("abc def");
    keys(&mut vim, &mut editor, "x.");
    assert_eq!(editor.text(), "c def");
    keys(&mut vim, &mut editor, "vld");
    assert_eq!(editor.text(), "def");
    let (mut vim, mut editor) = setup("abc");
    keys(&mut vim, &mut editor, "ihello");
    esc(&mut vim, &mut editor);
    keys(&mut vim, &mut editor, "u");
    assert_eq!(editor.text(), "abc");
    vim.key(
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
        &mut editor,
    );
    assert_eq!(editor.text(), "helloabc");
}
#[test]
fn lines_and_yank_put() {
    let (mut vim, mut editor) = setup("one\ntwo\nthree");
    keys(&mut vim, &mut editor, "j");
    assert_eq!(editor.before_cursor(), "one\n");
    keys(&mut vim, &mut editor, "k");
    assert_eq!(editor.before_cursor(), "");
    keys(&mut vim, &mut editor, "G");
    assert_eq!(editor.before_cursor(), "one\ntwo\n");
    keys(&mut vim, &mut editor, "gg");
    assert_eq!(editor.before_cursor(), "");
    keys(&mut vim, &mut editor, "yyp");
    assert_eq!(editor.text(), "one\none\ntwo\nthree");
    keys(&mut vim, &mut editor, "ggdd");
    assert_eq!(editor.text(), "one\ntwo\nthree");
}
#[test]
fn insert_commands_and_line_operators() {
    for (command, expected) in [
        ("i", "Xabc"),
        ("a", "aXbc"),
        ("I", "Xabc"),
        ("A", "abcX"),
        ("o", "abc\nX"),
        ("O", "X\nabc"),
    ] {
        let (mut vim, mut editor) = setup("abc");
        keys(&mut vim, &mut editor, command);
        keys(&mut vim, &mut editor, "X");
        esc(&mut vim, &mut editor);
        assert_eq!(editor.text(), expected, "{command}");
    }
    for (command, expected) in [("dj", "three"), ("dG", ""), ("ccX", "X\ntwo\nthree")] {
        let (mut vim, mut editor) = setup("one\ntwo\nthree");
        keys(&mut vim, &mut editor, command);
        assert_eq!(editor.text(), expected, "{command}");
    }
}

#[test]
fn settings_schema_and_preferences_accept_only_known_modes() {
    use serde_json::json;
    use spore_protocol::settings::{Update, choices, default_value};
    let key = "interface.composer_mode";
    assert_eq!(default_value(key), json!("default"));
    assert_eq!(choices(key), vec![json!("default"), json!("vim")]);
    for value in [json!("default"), json!("vim"), serde_json::Value::Null] {
        assert!(
            Update {
                revision: 1,
                changes: [(key.into(), value)].into()
            }
            .validate()
            .is_ok()
        );
    }
    assert!(
        Update {
            revision: 1,
            changes: [(key.into(), json!("emacs"))].into()
        }
        .validate()
        .is_err()
    );
    let mut preferences = spore_tui::settings::Preferences::default();
    assert!(!preferences.vim);
    preferences.read(&json!({"entries":[{"key":key,"value":"vim"}]}));
    assert!(preferences.vim);
    preferences.read(&json!({"entries":[{"key":key,"value":"default"}]}));
    assert!(!preferences.vim);
}

#[test]
fn escape_leaves_edit_modes_before_host_cancellation() {
    let (mut vim, mut editor) = setup("abc");
    assert!(!esc(&mut vim, &mut editor));
    let mut cancel = spore_tui::CancelGuard::default();
    assert!(!cancel.press(0, Some("turn")));
    for mode in ['i', 'v'] {
        assert!(vim.key_with_cancel(
            KeyEvent::new(KeyCode::Char(mode), KeyModifiers::NONE),
            &mut editor,
            &mut cancel
        ));
        assert!(vim.key_with_cancel(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut editor,
            &mut cancel
        ));
        assert!(
            !cancel.press(100, Some("turn")),
            "mode entry and exit reset interruption"
        );
    }
    keys(&mut vim, &mut editor, "i");
    assert!(esc(&mut vim, &mut editor));
    assert_eq!(vim.mode, Mode::Normal);
    keys(&mut vim, &mut editor, "v");
    assert!(esc(&mut vim, &mut editor));
    assert_eq!(vim.mode, Mode::Normal);
    assert!(!esc(&mut vim, &mut editor));
}
