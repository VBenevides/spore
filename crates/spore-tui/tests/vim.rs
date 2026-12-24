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
fn arrow(vim: &mut Vim, editor: &mut Editor, code: KeyCode) -> bool {
    vim.key(KeyEvent::new(code, KeyModifiers::NONE), editor)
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
fn normal_r_replaces_characters_with_counts_and_one_step_undo() {
    for (text, command, expected, before) in [
        ("abc", "rX", "Xbc", ""),
        ("abc", "2rX", "XXc", "X"),
        ("abc", "3r世", "世世世", "世世"),
        ("世界!", "lr🙂", "世🙂!", "世"),
        ("abc", "r ", " bc", ""),
        ("abc", "r2", "2bc", ""),
        ("abc", "rr", "rbc", ""),
        ("abc", "r:", ":bc", ""),
    ] {
        let (mut vim, mut editor) = setup(text);
        keys(&mut vim, &mut editor, command);
        assert_eq!(editor.text(), expected, "{command}");
        assert_eq!(editor.before_cursor(), before, "{command}");
        assert_eq!(vim.mode, Mode::Normal);
        assert!(vim.command_line().is_none());
        keys(&mut vim, &mut editor, "u");
        assert_eq!(editor.text(), text, "{command} must undo in one step");
    }
}

#[test]
fn replacement_is_repeatable_even_when_the_character_is_u_or_dot() {
    for character in ['X', 'u', '.'] {
        let (mut vim, mut editor) = setup("abc");
        keys(&mut vim, &mut editor, &format!("r{character}l."));
        assert_eq!(editor.text(), format!("{character}{character}c"));
        keys(&mut vim, &mut editor, "u");
        assert_eq!(editor.text(), format!("{character}bc"));
    }
    let (mut vim, mut editor) = setup("abcdef");
    keys(&mut vim, &mut editor, "2rXl.");
    assert_eq!(editor.text(), "XXXXef");
}

#[test]
fn replacement_does_not_cross_line_boundaries_or_leave_pending_counts() {
    for (text, command) in [
        ("", "rX"),
        ("\nabc", "rX"),
        ("ab\ncd", "3rX"),
        ("abc", "$2rX"),
    ] {
        let (mut vim, mut editor) = setup(text);
        keys(&mut vim, &mut editor, command);
        assert_eq!(editor.text(), text, "{command}");
        keys(&mut vim, &mut editor, "0x");
        assert_eq!(vim.mode, Mode::Normal);
        assert!(!editor.text().contains('X'));
    }
    let (mut vim, mut editor) = setup("abc");
    keys(&mut vim, &mut editor, "2r");
    let mut cancel = spore_tui::CancelGuard::default();
    assert!(vim.key_with_cancel(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut editor,
        &mut cancel,
    ));
    assert!(
        !cancel.press(0, Some("turn")),
        "Esc cancels replace, not the turn"
    );
    assert_eq!(editor.text(), "abc");
    keys(&mut vim, &mut editor, "x");
    assert_eq!(editor.text(), "bc", "Esc clears the replacement count");
}

#[test]
fn replacement_enter_and_tab_edit_instead_of_submitting_or_completing() {
    let (mut vim, mut editor) = setup("abcd");
    keys(&mut vim, &mut editor, "2r");
    assert!(vim.key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut editor
    ));
    assert_eq!(editor.text(), "\ncd");
    assert_eq!(editor.before_cursor(), "\n");
    keys(&mut vim, &mut editor, "u2r");
    assert!(vim.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &mut editor));
    assert_eq!(editor.text(), "\t\tcd");
    keys(&mut vim, &mut editor, "u");
    assert_eq!(editor.text(), "abcd");
}

#[test]
fn r_still_types_normally_in_insert_mode() {
    let (mut vim, mut editor) = setup("abc");
    keys(&mut vim, &mut editor, "ir");
    assert_eq!(editor.text(), "rabc");
    assert_eq!(vim.mode, Mode::Insert);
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

fn at(text: &str, cursor: usize) -> (Vim, Editor) {
    let (vim, mut editor) = setup(text);
    for _ in 0..cursor {
        editor.right();
    }
    (vim, editor)
}

#[test]
fn insert_mode_arrows_browse_history_at_line_boundaries() {
    let mut editor = Editor::default();
    editor.load_history(vec!["first\nentry".to_owned(), "second".to_owned()]);
    for c in "draft\nline".chars() {
        editor.insert(c);
    }
    editor.buffer_start();
    let mut vim = Vim::default();
    keys(&mut vim, &mut editor, "i");
    assert_eq!(vim.mode, Mode::Insert);

    assert!(arrow(&mut vim, &mut editor, KeyCode::Up));
    assert_eq!(editor.text(), "second");
    assert_eq!(editor.before_cursor(), "second");
    assert!(arrow(&mut vim, &mut editor, KeyCode::Up));
    assert_eq!(editor.text(), "first\nentry");
    assert_eq!(editor.before_cursor(), "first\nentry");

    assert!(arrow(&mut vim, &mut editor, KeyCode::Down));
    assert_eq!(editor.text(), "second");
    assert!(arrow(&mut vim, &mut editor, KeyCode::Down));
    assert_eq!(editor.text(), "draft\nline");
    assert_eq!(editor.before_cursor(), "draft\nline");
    assert_eq!(vim.mode, Mode::Insert, "recall stays in Insert mode");
}

#[test]
fn insert_mode_arrows_move_within_multiline_draft_before_history() {
    let mut editor = Editor::default();
    editor.load_history(vec!["older".to_owned()]);
    for c in "abc\ndef\nghi".chars() {
        editor.insert(c);
    }
    editor.buffer_start();
    editor.right();
    editor.right();
    let mut vim = Vim::default();
    keys(&mut vim, &mut editor, "i");

    assert!(arrow(&mut vim, &mut editor, KeyCode::Down));
    assert_eq!(editor.before_cursor(), "abc\nde", "column is preserved");
    assert_eq!(editor.text(), "abc\ndef\nghi");
    assert!(arrow(&mut vim, &mut editor, KeyCode::Down));
    assert_eq!(editor.before_cursor(), "abc\ndef\ngh");
    assert_eq!(
        editor.text(),
        "abc\ndef\nghi",
        "history waits for the last line"
    );
    assert!(arrow(&mut vim, &mut editor, KeyCode::Up));
    assert_eq!(editor.before_cursor(), "abc\nde");
    assert!(arrow(&mut vim, &mut editor, KeyCode::Up));
    assert_eq!(editor.before_cursor(), "ab");
    assert_eq!(editor.text(), "abc\ndef\nghi");
    assert!(arrow(&mut vim, &mut editor, KeyCode::Up));
    assert_eq!(
        editor.text(),
        "older",
        "Up on the first line browses history"
    );
}

#[test]
fn normal_mode_k_and_j_never_browse_history() {
    let mut editor = Editor::default();
    editor.load_history(vec!["older".to_owned()]);
    for c in "ab\ncd".chars() {
        editor.insert(c);
    }
    editor.buffer_start();
    let mut vim = Vim::default();
    keys(&mut vim, &mut editor, "kjj");
    assert_eq!(editor.text(), "ab\ncd");
    assert_eq!(vim.mode, Mode::Normal);
}

#[test]
fn normal_mode_arrows_move_within_a_multiline_draft_and_browse_at_edges() {
    let mut editor = Editor::default();
    editor.load_history(vec!["older".to_owned()]);
    for c in "abc\ndef\nghi".chars() {
        editor.insert(c);
    }
    editor.buffer_start();
    editor.right();
    editor.right();
    let mut vim = Vim::default();

    assert_eq!(vim.mode, Mode::Normal);
    assert!(arrow(&mut vim, &mut editor, KeyCode::Down));
    assert_eq!(editor.before_cursor(), "abc\nde", "column is preserved");
    assert!(arrow(&mut vim, &mut editor, KeyCode::Down));
    assert_eq!(editor.before_cursor(), "abc\ndef\ngh");
    assert_eq!(editor.text(), "abc\ndef\nghi");
    assert!(arrow(&mut vim, &mut editor, KeyCode::Up));
    assert_eq!(editor.before_cursor(), "abc\nde");
    assert!(arrow(&mut vim, &mut editor, KeyCode::Up));
    assert_eq!(editor.before_cursor(), "ab");
    assert_eq!(editor.text(), "abc\ndef\nghi");
    assert!(arrow(&mut vim, &mut editor, KeyCode::Down));
    assert_eq!(editor.before_cursor(), "abc\nde");
    assert!(arrow(&mut vim, &mut editor, KeyCode::Down));
    assert_eq!(editor.before_cursor(), "abc\ndef\ngh");
    assert_eq!(
        editor.text(),
        "abc\ndef\nghi",
        "the multiline draft is kept"
    );
    assert_eq!(vim.mode, Mode::Normal);
}

#[test]
fn normal_mode_up_browses_history_from_the_first_line() {
    let mut editor = Editor::default();
    editor.load_history(vec!["older".to_owned()]);
    for c in "draft".chars() {
        editor.insert(c);
    }
    let mut vim = Vim::default();
    assert!(arrow(&mut vim, &mut editor, KeyCode::Up));
    assert_eq!(editor.text(), "older");
    assert_eq!(vim.mode, Mode::Normal);
}

#[test]
fn word_text_objects_delete_whole_words_and_keep_punctuation_rules() {
    for (text, cursor, command, expected) in [
        ("one two three", 5, "diw", "one  three"),
        ("one two three", 5, "daw", "one three"),
        ("one two", 5, "daw", "one"),
        ("one  two three", 3, "diw", "onetwo three"),
        ("one  two three", 3, "daw", "one three"),
        ("hello.world next", 7, "diw", "hello. next"),
        ("hello.world next", 7, "diW", " next"),
        ("one two three", 1, "d2iw", " three"),
        ("one two three", 1, "2diw", " three"),
        ("héllo 世界 next", 7, "diw", "héllo  next"),
    ] {
        let (mut vim, mut editor) = at(text, cursor);
        keys(&mut vim, &mut editor, command);
        assert_eq!(editor.text(), expected, "{command} in {text}");
        assert_eq!(vim.mode, Mode::Normal);
        assert!(!editor.has_selection());
        keys(&mut vim, &mut editor, "u");
        assert_eq!(
            editor.text(),
            text,
            "text object edits must undo in one step"
        );
    }
}

#[test]
fn quote_text_objects_preserve_or_remove_delimiters_and_skip_escaped_quotes() {
    for (text, cursor, command, expected) in [
        ("say \"hello world\" now", 7, "di\"", "say \"\" now"),
        ("say \"hello world\" now", 7, "da\"", "say  now"),
        ("say 'hello' now", 6, "di'", "say '' now"),
        ("say `hello` now", 6, "di`", "say `` now"),
        ("say \"héllo\" now", 0, "di\"", "say \"\" now"),
        (r#"say "a\"b" now"#, 7, "di\"", "say \"\" now"),
        ("'one' 'two'", 8, "di'", "'one' ''"),
    ] {
        let (mut vim, mut editor) = at(text, cursor);
        keys(&mut vim, &mut editor, command);
        assert_eq!(editor.text(), expected, "{command} in {text}");
    }
}

#[test]
fn paired_text_objects_handle_nesting_multiline_ranges_and_aliases() {
    for (text, cursor, command, expected) in [
        ("a (one (two) three) z", 9, "di(", "a (one () three) z"),
        ("a (one (two) three) z", 9, "d2i(", "a () z"),
        ("a (one (two) three) z", 9, "da)", "a (one  three) z"),
        ("(one\ntwo)", 4, "dib", "()"),
        ("[one]", 0, "di]", "[]"),
        ("[one]", 4, "da[", ""),
        ("{one}", 2, "diB", "{}"),
        ("{one}", 2, "da}", ""),
    ] {
        let (mut vim, mut editor) = at(text, cursor);
        keys(&mut vim, &mut editor, command);
        assert_eq!(editor.text(), expected, "{command} in {text}");
    }
}

#[test]
fn text_objects_support_change_visual_selection_and_clipboard_yanks() {
    let (mut vim, mut editor) = at("a \"hello\" z", 5);
    keys(&mut vim, &mut editor, "ci\"new");
    assert_eq!(vim.mode, Mode::Insert);
    esc(&mut vim, &mut editor);
    assert_eq!(editor.text(), "a \"new\" z");
    keys(&mut vim, &mut editor, "u");
    assert_eq!(editor.text(), "a \"hello\" z");

    let (mut vim, mut editor) = at("one two three", 5);
    keys(&mut vim, &mut editor, "viwy");
    assert_eq!(vim.take_clipboard_yank().as_deref(), Some("two"));
    assert_eq!(editor.text(), "one two three");
    keys(&mut vim, &mut editor, "yiw");
    assert_eq!(vim.take_clipboard_yank().as_deref(), Some("two"));

    let (mut vim, mut editor) = at("a [hello] z", 5);
    keys(&mut vim, &mut editor, "va[d");
    assert_eq!(editor.text(), "a  z");
    let (mut vim, mut editor) = at("\"\"", 0);
    keys(&mut vim, &mut editor, "ci\"X");
    esc(&mut vim, &mut editor);
    assert_eq!(editor.text(), "\"X\"");
}

#[test]
fn missing_or_cancelled_objects_do_not_edit_or_leave_a_pending_operator() {
    for (text, command) in [
        ("plain", "di\""),
        ("(unclosed", "di("),
        ("plain", "di#"),
        ("\"one\ntwo\"", "di\""),
    ] {
        let (mut vim, mut editor) = setup(text);
        keys(&mut vim, &mut editor, command);
        assert_eq!(editor.text(), text);
        assert_eq!(vim.mode, Mode::Normal);
        assert!(vim.take_clipboard_yank().is_none());
        keys(&mut vim, &mut editor, "l");
        assert_eq!(editor.text(), text, "failed object must clear its operator");
    }
    let (mut vim, mut editor) = setup("one two three");
    keys(&mut vim, &mut editor, "2di");
    assert!(esc(&mut vim, &mut editor));
    keys(&mut vim, &mut editor, "dw");
    assert_eq!(editor.text(), "two three");
}

#[test]
fn text_object_delete_repeats_with_dot() {
    let (mut vim, mut editor) = setup("one two three");
    keys(&mut vim, &mut editor, "diww.");
    assert_eq!(editor.text(), "  three");
}

#[test]
fn find_colon_remains_a_motion_not_a_command_prompt() {
    let (mut vim, mut editor) = setup("key:value");
    keys(&mut vim, &mut editor, "f:");
    assert_eq!(editor.before_cursor(), "key");
    assert!(vim.command_line().is_none());
}

#[test]
fn visual_yanks_request_clipboard_copy_and_keep_the_local_register() {
    let (mut vim, mut editor) = setup("héllo 世界\nsecond");
    keys(&mut vim, &mut editor, "vly");
    assert_eq!(vim.take_clipboard_yank().as_deref(), Some("hé"));
    assert!(
        vim.take_clipboard_yank().is_none(),
        "copy requests are consumed once"
    );
    assert_eq!(editor.text(), "héllo 世界\nsecond");
    assert_eq!(vim.mode, Mode::Normal);
    keys(&mut vim, &mut editor, "p");
    assert_eq!(editor.text(), "hhééllo 世界\nsecond");

    let (mut vim, mut editor) = setup("one\ntwo");
    keys(&mut vim, &mut editor, "yy");
    assert_eq!(vim.take_clipboard_yank().as_deref(), Some("one\n"));
    keys(&mut vim, &mut editor, "dw");
    assert!(
        vim.take_clipboard_yank().is_none(),
        "deletes do not write the system clipboard"
    );
}

#[test]
fn visual_vertical_arrows_keep_the_anchor_and_never_recall_history() {
    let original = "abc\ndef\nghi";
    let (mut vim, mut editor) = setup(original);
    editor.load_history(vec!["older message".into()]);
    keys(&mut vim, &mut editor, "Glv");
    assert!(arrow(&mut vim, &mut editor, KeyCode::Up));
    assert_eq!(editor.before_cursor(), "abc\nd");
    assert_eq!(vim.mode, Mode::Visual);
    assert!(arrow(&mut vim, &mut editor, KeyCode::Up));
    assert_eq!(editor.before_cursor(), "a");
    assert!(arrow(&mut vim, &mut editor, KeyCode::Up));
    assert_eq!(editor.before_cursor(), "a");
    assert_eq!(editor.text(), original);
    keys(&mut vim, &mut editor, "y");
    assert_eq!(vim.take_clipboard_yank().as_deref(), Some("bc\ndef\ngh"));

    let (mut vim, mut editor) = setup(original);
    keys(&mut vim, &mut editor, "lv");
    for _ in 0..3 {
        assert!(arrow(&mut vim, &mut editor, KeyCode::Down));
    }
    assert_eq!(editor.before_cursor(), "abc\ndef\ng");
    keys(&mut vim, &mut editor, "y");
    assert_eq!(vim.take_clipboard_yank().as_deref(), Some("bc\ndef\ngh"));
}

#[test]
fn visual_horizontal_arrows_cross_newlines_in_both_directions() {
    let original = "ab\n\n世界";
    let (mut vim, mut editor) = setup(original);
    keys(&mut vim, &mut editor, "v");
    for _ in 0..20 {
        assert!(arrow(&mut vim, &mut editor, KeyCode::Right));
    }
    assert_eq!(editor.before_cursor(), "ab\n\n世");
    keys(&mut vim, &mut editor, "y");
    assert_eq!(vim.take_clipboard_yank().as_deref(), Some(original));
    let (mut vim, mut editor) = setup(original);
    keys(&mut vim, &mut editor, "G$v");
    for _ in 0..20 {
        assert!(arrow(&mut vim, &mut editor, KeyCode::Left));
    }
    assert_eq!(editor.before_cursor(), "");
    keys(&mut vim, &mut editor, "y");
    assert_eq!(vim.take_clipboard_yank().as_deref(), Some(original));
}

#[test]
fn visual_arrows_follow_wrapped_rows_and_keep_the_preferred_column() {
    let original = "abcdefghij\nxy\nklmnopqrst";
    let (mut vim, mut editor) = setup(original);
    vim.set_composer_width(5);
    keys(&mut vim, &mut editor, "lllv");
    for expected in [
        "abcdefgh",
        "abcdefghij\nxy",
        "abcdefghij\nxy\nklm",
        "abcdefghij\nxy\nklmnopqr",
    ] {
        assert!(arrow(&mut vim, &mut editor, KeyCode::Down));
        assert_eq!(editor.before_cursor(), expected);
    }
    for expected in ["abcdefghij\nxy\nklm", "abcdefghij\nxy", "abcdefgh", "abc"] {
        assert!(arrow(&mut vim, &mut editor, KeyCode::Up));
        assert_eq!(editor.before_cursor(), expected);
    }
    keys(&mut vim, &mut editor, "y");
    assert_eq!(vim.take_clipboard_yank().as_deref(), Some("d"));
    assert_eq!(editor.text(), original);
}

#[test]
fn visual_arrows_use_the_rendered_composer_width_with_unicode_and_tabs() {
    let original = format!("{}\nlast", "ab\t世界 words ".repeat(12));
    for width in [24, 40, 80] {
        let (mut vim, mut editor) = setup(&original);
        keys(&mut vim, &mut editor, "llv");
        let mut state = spore_tui::ClientState::default();
        state.preferences.vim = true;
        state.preferences.composer_line_numbers = true;
        state.vim_mode.set(vim.mode);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 24)).unwrap();
        terminal
            .draw(|frame| {
                spore_tui::ui::draw_interactive(
                    frame,
                    &state,
                    &editor,
                    0,
                    &spore_tui::commands::Interaction::default(),
                );
            })
            .unwrap();
        let text_width = usize::from(state.composer_area.get().unwrap().width);
        assert!(text_width < usize::from(width));
        vim.set_composer_width(text_width);
        let anchor = editor.before_cursor().chars().count();
        let (row, _) = spore_tui::components::caret_position(&editor.before_cursor(), text_width);
        keys(&mut vim, &mut editor, "2");
        assert!(arrow(&mut vim, &mut editor, KeyCode::Down));
        assert_eq!(
            spore_tui::components::caret_position(&editor.before_cursor(), text_width).0,
            row + 2
        );
        let end = editor.before_cursor().chars().count();
        let expected: String = original
            .chars()
            .skip(anchor)
            .take(end + 1 - anchor)
            .collect();
        keys(&mut vim, &mut editor, "y");
        assert_eq!(
            vim.take_clipboard_yank().as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(editor.text(), original);
    }
}

#[test]
fn visual_yanks_expand_complete_long_paste_markers() {
    let (mut vim, mut editor) = setup("");
    let payload = "Unicode 世界\n".repeat(500);
    editor.insert_paste(&payload);
    editor.buffer_start();
    keys(&mut vim, &mut editor, "v$y");
    assert_eq!(vim.take_clipboard_yank().as_deref(), Some(payload.as_str()));
    assert_eq!(editor.expanded_text(), payload);
}

fn enter(vim: &mut Vim, editor: &mut Editor) -> bool {
    vim.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), editor)
}

#[test]
fn colon_line_addresses_move_without_editing_or_submitting_the_draft() {
    let text = "first\n世界\nthird\nfourth\nfifth";
    let (mut vim, mut editor) = setup(text);
    for (command, before) in [
        (":+3", "first\n世界\nthird\n"),
        (":-1", "first\n世界\n"),
        (":2", "first\n"),
        (":$", "first\n世界\nthird\nfourth\n"),
        (":-99999", ""),
        (":+99999", "first\n世界\nthird\nfourth\n"),
        (":.", "first\n世界\nthird\nfourth\n"),
    ] {
        keys(&mut vim, &mut editor, command);
        assert_eq!(vim.command_line(), Some(&command[1..]));
        assert!(enter(&mut vim, &mut editor), "command Enter must not send");
        assert!(vim.command_line().is_none());
        assert_eq!(editor.before_cursor(), before, "{command}");
        assert_eq!(editor.text(), text);
    }
    assert!(
        !enter(&mut vim, &mut editor),
        "ordinary Enter remains a host send"
    );
}

#[test]
fn invalid_and_cancelled_colon_commands_never_change_the_draft() {
    let (mut vim, mut editor) = setup("one\ntwo");
    for command in [
        ":w",
        ":!echo no",
        ":0",
        ":999999999999999999999999999999999",
        ":",
    ] {
        keys(&mut vim, &mut editor, command);
        assert!(enter(&mut vim, &mut editor));
        assert!(vim.take_notice().is_some());
        assert_eq!(editor.before_cursor(), "");
        assert_eq!(editor.text(), "one\ntwo");
    }
    let mut cancel = spore_tui::CancelGuard::default();
    keys(&mut vim, &mut editor, ":+1");
    assert!(vim.key_with_cancel(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut editor,
        &mut cancel
    ));
    assert!(vim.command_line().is_none());
    assert!(
        !cancel.press(0, Some("turn")),
        "command Esc must not arm interruption"
    );
    assert_eq!(editor.before_cursor(), "");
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
    assert!(!preferences.composer_line_numbers);
    preferences.read(&json!({"entries":[{"key":"interface.composer_line_numbers","value":true}]}));
    assert!(preferences.composer_line_numbers);
    preferences.read(&json!({"entries":[{"key":"interface.composer_line_numbers","value":false}]}));
    assert!(!preferences.composer_line_numbers);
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

#[test]
fn a_vim_history_recall_leaves_the_completion_closed_until_the_user_types() {
    use spore_tui::completion::Completion;
    let mut editor = Editor::default();
    editor.load_history(vec!["older prompt".to_owned(), "/goal".to_owned()]);
    let mut vim = Vim::default();
    let mut completion = Completion::default();
    // The host mirrors main: compare the text and close the menu on a recall.
    assert!(arrow(&mut vim, &mut editor, KeyCode::Up));
    assert_eq!(editor.text(), "/goal");
    assert!(
        vim.take_history_recall(),
        "the client dismisses only on a recall"
    );
    completion.dismiss(&editor);
    completion.refresh_with_workspace(&editor, true, &[], None);
    assert!(
        !completion.is_open(),
        "a recalled command must not open the menu"
    );
    // Typing one character reopens it, because the text changed again.
    vim.mode = Mode::Insert;
    vim.key(
        KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        &mut editor,
    );
    completion.refresh_with_workspace(&editor, true, &[], None);
    assert!(completion.is_open(), "typing opens the menu");
}

#[test]
fn typing_a_slash_in_vim_insert_mode_is_not_a_history_recall() {
    use spore_tui::completion::Completion;
    let mut editor = Editor::default();
    let mut vim = Vim::default();
    let mut completion = Completion::default();
    vim.key(
        KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
        &mut editor,
    );
    for character in "/goal".chars() {
        vim.key(
            KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
            &mut editor,
        );
        assert!(
            !vim.take_history_recall(),
            "typing must not count as a recall"
        );
        completion.refresh_with_workspace(&editor, true, &[], None);
    }
    assert_eq!(editor.text(), "/goal");
    assert!(completion.is_open(), "typing a command opens the menu");
}

#[test]
fn a_second_key_clears_the_recall_flag() {
    let mut editor = Editor::default();
    editor.load_history(vec!["older".to_owned()]);
    let mut vim = Vim::default();
    assert!(arrow(&mut vim, &mut editor, KeyCode::Up));
    assert!(vim.take_history_recall());
    assert!(
        !vim.take_history_recall(),
        "the flag is consumed once, so a later keystroke is not a recall"
    );
}

#[test]
fn repeat_count_9999_stays_bounded_and_keeps_the_capacity_limit() {
    let (mut vim, mut editor) = setup("a");
    keys(&mut vim, &mut editor, "yy");
    let started = std::time::Instant::now();
    keys(&mut vim, &mut editor, "9999p");
    let elapsed = started.elapsed();
    assert_eq!(editor.text().chars().count(), 19_999);
    assert!(editor.text().chars().count() <= 65_536);
    assert!(editor.text().chars().all(|c| c == 'a' || c == '\n'));
    assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");

    let (mut vim, mut editor) = setup(&"abcdefghij".repeat(500));
    keys(&mut vim, &mut editor, "x");
    let started = std::time::Instant::now();
    keys(&mut vim, &mut editor, "9999.");
    let elapsed = started.elapsed();
    assert_eq!(editor.text(), "");
    assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
}
