use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use spore_protocol::{Command, Question};
use spore_tui::{ClientState, Editor, Entry, commands::Interaction, question::Form, theme::Theme};

fn form(multiple: bool) -> Form {
    Form::new(Question {
        id: "question".into(),
        session_id: "session".into(),
        text: "Choose an option".into(),
        options: (1..=8).map(|index| format!("Choice {index}")).collect(),
        multiple,
        allow_custom: true,
    })
    .unwrap()
}
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}
fn modified_key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn buffer_rows(terminal: &Terminal<TestBackend>) -> Vec<String> {
    let width = usize::from(terminal.backend().buffer().area.width);
    terminal
        .backend()
        .buffer()
        .content
        .chunks(width)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

#[test]
fn keyboard_answers_use_explicit_choices_and_pending_blocks_duplicates() {
    let mut form = form(true);
    assert!(form.key(key(KeyCode::Enter)).is_none());
    form.key(key(KeyCode::Char(' ')));
    form.key(key(KeyCode::Down));
    form.key(key(KeyCode::Char(' ')));
    let Some(Command::AnswerQuestion(answer)) = form.key(key(KeyCode::Enter)) else {
        panic!("expected answer");
    };
    assert_eq!(answer.selections, vec![0, 1]);
    assert!(!answer.cancel);
    assert!(form.key(key(KeyCode::Enter)).is_none());
}

#[test]
fn custom_input_and_paste_are_bounded_and_cancel_is_nonmutating() {
    let mut custom = form(false);
    custom.paste("not in custom mode");
    custom.key(key(KeyCode::Tab));
    custom.key(key(KeyCode::Char('é')));
    custom.paste(" choice\n");
    let Some(Command::AnswerQuestion(answer)) = custom.key(key(KeyCode::Enter)) else {
        panic!("expected custom answer");
    };
    assert!(answer.selections.is_empty());
    assert_eq!(answer.custom.as_deref(), Some("é choice"));
    let mut cancelled = form(false);
    let Some(Command::AnswerQuestion(answer)) = cancelled.key(key(KeyCode::Esc)) else {
        panic!("expected cancellation");
    };
    assert!(answer.cancel);
    assert!(answer.custom.is_none());
    assert!(answer.selections.is_empty());
}

#[test]
fn keyboard_reaches_the_custom_row_with_arrows_and_enter() {
    let mut entered = form(false);
    for _ in 0..8 {
        entered.key(key(KeyCode::Down));
    }
    assert!(
        entered.key(key(KeyCode::Enter)).is_none(),
        "Enter on the custom row starts editing instead of submitting"
    );
    for character in "typed".chars() {
        entered.key(key(KeyCode::Char(character)));
    }
    let Some(Command::AnswerQuestion(answer)) = entered.key(key(KeyCode::Enter)) else {
        panic!("expected custom answer");
    };
    assert!(answer.selections.is_empty());
    assert_eq!(answer.custom.as_deref(), Some("typed"));

    let mut direct = form(false);
    for _ in 0..8 {
        direct.key(key(KeyCode::Down));
    }
    direct.key(key(KeyCode::Char('x')));
    let Some(Command::AnswerQuestion(answer)) = direct.key(key(KeyCode::Enter)) else {
        panic!("expected direct custom answer");
    };
    assert!(answer.selections.is_empty());
    assert_eq!(answer.custom.as_deref(), Some("x"));

    let mut back = form(false);
    for _ in 0..8 {
        back.key(key(KeyCode::Down));
    }
    back.key(key(KeyCode::Up));
    let Some(Command::AnswerQuestion(answer)) = back.key(key(KeyCode::Enter)) else {
        panic!("expected option answer");
    };
    assert_eq!(answer.selections, vec![7]);
    assert!(answer.custom.is_none());
}

#[test]
fn custom_editing_esc_and_arrows_return_to_the_options() {
    let mut up = form(false);
    for _ in 0..8 {
        up.key(key(KeyCode::Down));
    }
    assert!(up.key(key(KeyCode::Enter)).is_none());
    for character in "typed".chars() {
        up.key(key(KeyCode::Char(character)));
    }
    assert!(up.key(key(KeyCode::Up)).is_none());
    assert!(!up.is_editing());
    let Some(Command::AnswerQuestion(answer)) = up.key(key(KeyCode::Enter)) else {
        panic!("expected option answer after Up");
    };
    assert_eq!(answer.selections, vec![7]);
    assert!(answer.custom.is_none());

    let mut esc = form(false);
    for _ in 0..8 {
        esc.key(key(KeyCode::Down));
    }
    assert!(esc.key(key(KeyCode::Enter)).is_none());
    for character in "typed".chars() {
        esc.key(key(KeyCode::Char(character)));
    }
    assert!(esc.key(key(KeyCode::Esc)).is_none());
    assert!(!esc.is_editing());
    let Some(Command::AnswerQuestion(answer)) = esc.key(key(KeyCode::Esc)) else {
        panic!("expected cancellation after leaving custom editing");
    };
    assert!(answer.cancel);

    let mut resume = form(false);
    for _ in 0..8 {
        resume.key(key(KeyCode::Down));
    }
    assert!(resume.key(key(KeyCode::Enter)).is_none());
    for character in "typed".chars() {
        resume.key(key(KeyCode::Char(character)));
    }
    assert!(resume.key(key(KeyCode::Up)).is_none());
    assert!(resume.key(key(KeyCode::Down)).is_none());
    assert!(resume.key(key(KeyCode::Enter)).is_none());
    assert!(resume.is_editing());
    let Some(Command::AnswerQuestion(answer)) = resume.key(key(KeyCode::Enter)) else {
        panic!("expected retained custom answer");
    };
    assert_eq!(answer.custom.as_deref(), Some("typed"));
}

#[test]
fn ctrl_word_deletion_edits_the_custom_answer() {
    fn editing(text: &str) -> Form {
        let mut form = form(false);
        for _ in 0..8 {
            form.key(key(KeyCode::Down));
        }
        assert!(form.key(key(KeyCode::Enter)).is_none());
        for character in text.chars() {
            form.key(key(KeyCode::Char(character)));
        }
        form
    }
    fn submit(mut form: Form) -> Option<String> {
        let Some(Command::AnswerQuestion(answer)) = form.key(key(KeyCode::Enter)) else {
            panic!("expected custom answer");
        };
        assert!(answer.selections.is_empty());
        answer.custom
    }

    let mut ctrl_w = editing("hello brave world");
    assert!(
        ctrl_w
            .key(modified_key(KeyCode::Char('w'), KeyModifiers::CONTROL))
            .is_none()
    );
    // The literal 'w' must not be inserted after the deleted word.
    assert_eq!(submit(ctrl_w).as_deref(), Some("hello brave "));

    let mut ctrl_backspace = editing("hello brave world");
    ctrl_backspace.key(modified_key(KeyCode::Backspace, KeyModifiers::CONTROL));
    assert_eq!(submit(ctrl_backspace).as_deref(), Some("hello brave "));

    let mut alt_backspace = editing("hello brave world");
    alt_backspace.key(modified_key(KeyCode::Backspace, KeyModifiers::ALT));
    assert_eq!(submit(alt_backspace).as_deref(), Some("hello brave "));

    let mut punctuation = editing("one two!");
    punctuation.key(modified_key(KeyCode::Char('w'), KeyModifiers::CONTROL));
    assert_eq!(submit(punctuation).as_deref(), Some("one "));

    let mut uppercase = editing("keep drop");
    uppercase.key(modified_key(
        KeyCode::Char('W'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    assert_eq!(submit(uppercase).as_deref(), Some("keep "));

    let mut plain = editing("hello");
    plain.key(key(KeyCode::Backspace));
    assert_eq!(submit(plain).as_deref(), Some("hell"));
}

#[test]
fn mouse_clicks_select_options_and_start_custom_editing() {
    let area = Rect::new(0, 0, 80, 13);
    let mut terminal = Terminal::new(TestBackend::new(80, 13)).unwrap();
    let mut clickable = form(false);
    terminal
        .draw(|frame| spore_tui::question::draw(frame, &clickable, Theme::current(true), area))
        .unwrap();
    // The header owns row 0, the question rows 1-2, and options start at row 3.
    assert!(!clickable.click(0, 4, area), "the gutter is not clickable");
    assert!(clickable.click(5, 4, area));
    let Some(Command::AnswerQuestion(answer)) = clickable.key(key(KeyCode::Enter)) else {
        panic!("expected option answer");
    };
    assert_eq!(answer.selections, vec![1]);

    let mut multiple = form(true);
    terminal
        .draw(|frame| spore_tui::question::draw(frame, &multiple, Theme::current(true), area))
        .unwrap();
    assert!(multiple.click(5, 3, area));
    assert!(multiple.click(5, 4, area));
    let Some(Command::AnswerQuestion(answer)) = multiple.key(key(KeyCode::Enter)) else {
        panic!("expected toggle answer");
    };
    assert_eq!(answer.selections, vec![0, 1]);

    let mut custom = form(false);
    terminal
        .draw(|frame| spore_tui::question::draw(frame, &custom, Theme::current(true), area))
        .unwrap();
    let custom_row = 3 + 8;
    assert!(custom.click(5, custom_row, area));
    terminal
        .draw(|frame| spore_tui::question::draw(frame, &custom, Theme::current(true), area))
        .unwrap();
    assert!(
        buffer_text(&terminal).contains("Custom: "),
        "clicking the custom row must start editing"
    );
    custom.key(key(KeyCode::Char('h')));
    custom.key(key(KeyCode::Char('i')));
    let Some(Command::AnswerQuestion(answer)) = custom.key(key(KeyCode::Enter)) else {
        panic!("expected custom answer");
    };
    assert!(answer.selections.is_empty());
    assert_eq!(answer.custom.as_deref(), Some("hi"));
}

#[test]
fn custom_text_stays_visible_after_leaving_edit_mode() {
    let area = Rect::new(0, 0, 80, 13);
    let mut terminal = Terminal::new(TestBackend::new(80, 13)).unwrap();
    let mut form = form(false);
    for _ in 0..8 {
        form.key(key(KeyCode::Down));
    }
    assert!(form.key(key(KeyCode::Enter)).is_none());
    for character in "hello".chars() {
        form.key(key(KeyCode::Char(character)));
    }
    assert!(form.key(key(KeyCode::Up)).is_none());
    assert!(!form.is_editing());
    terminal
        .draw(|frame| spore_tui::question::draw(frame, &form, Theme::current(true), area))
        .unwrap();
    assert!(buffer_text(&terminal).contains("Custom: hello"));
}

#[test]
fn long_custom_answer_wraps_inside_the_form() {
    let area = Rect::new(0, 0, 40, 20);
    let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
    let mut form = form(false);
    for _ in 0..8 {
        form.key(key(KeyCode::Down));
    }
    assert!(form.key(key(KeyCode::Enter)).is_none());
    for character in "an answer far too long to fit on one single row".chars() {
        form.key(key(KeyCode::Char(character)));
    }
    terminal
        .draw(|frame| spore_tui::question::draw(frame, &form, Theme::current(true), area))
        .unwrap();
    let rows = buffer_rows(&terminal);
    let start = rows
        .iter()
        .position(|row| row.contains("Custom:"))
        .expect("the custom row is drawn");
    assert!(
        rows[start].contains("Custom: an answer"),
        "the first row keeps the prefix and the first words: {:?}",
        rows[start]
    );
    assert!(
        !rows[start + 1].trim().is_empty(),
        "the answer continues on the next row: {rows:?}"
    );
    let written = rows[start..]
        .iter()
        .map(|row| row.chars().skip(2).collect::<String>())
        .map(|row| row.trim().to_owned())
        .filter(|row| !row.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        written.contains("one single row_"),
        "the whole answer stays visible with the cursor after it: {written:?}"
    );
}

#[test]
fn clicking_a_wrapped_custom_row_keeps_editing_it() {
    let area = Rect::new(0, 0, 40, 20);
    let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
    let mut form = form(false);
    for _ in 0..8 {
        form.key(key(KeyCode::Down));
    }
    form.key(key(KeyCode::Enter));
    for character in "an answer far too long to fit on one single row".chars() {
        form.key(key(KeyCode::Char(character)));
    }
    form.key(key(KeyCode::Esc));
    assert!(!form.is_editing());
    terminal
        .draw(|frame| spore_tui::question::draw(frame, &form, Theme::current(true), area))
        .unwrap();
    // Header 0, question rows 1-2, eight options 3-10, the wrapped answer below.
    assert!(form.click(5, 3 + 8 + 1, area));
    assert!(form.is_editing());
    form.key(key(KeyCode::Char('!')));
    let Some(Command::AnswerQuestion(answer)) = form.key(key(KeyCode::Enter)) else {
        panic!("expected custom answer");
    };
    assert_eq!(
        answer.custom.as_deref(),
        Some("an answer far too long to fit on one single row!")
    );
}

#[test]
fn small_areas_keep_the_header_question_and_selected_choice_visible() {
    for (width, height) in [(120, 35), (80, 24), (60, 20), (45, 16)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut form = form(false);
        for _ in 0..7 {
            form.key(key(KeyCode::Down));
        }
        let area = Rect::new(0, height - 13, width, 13);
        terminal
            .draw(|frame| spore_tui::question::draw(frame, &form, Theme::current(true), area))
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(text.contains("QUESTION"), "{width}x{height}");
        assert!(text.contains("not a permission grant"), "{width}x{height}");
        assert!(text.contains("Choose an option"), "{width}x{height}");
        assert!(text.contains("Choice 8"), "{width}x{height}");
    }
}

#[test]
fn composer_sized_area_scrolls_the_selected_choice_into_view() {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let mut form = form(false);
    for _ in 0..7 {
        form.key(key(KeyCode::Down));
    }
    let area = Rect::new(0, 12, 80, 8);
    terminal
        .draw(|frame| spore_tui::question::draw(frame, &form, Theme::current(true), area))
        .unwrap();
    let rows = buffer_rows(&terminal);
    let inside = rows[12..20].join("\n");
    assert!(inside.contains("QUESTION"), "{inside}");
    assert!(inside.contains("Choose an option"), "{inside}");
    assert!(inside.contains("Choice 8"), "{inside}");
    assert!(
        !inside.contains("Choice 1"),
        "selection should scroll earlier rows out: {inside}"
    );
    assert!(
        rows[..12].iter().all(|row| row.trim().is_empty())
            && rows[20..].iter().all(|row| row.trim().is_empty()),
        "draw must stay inside the composer area: {rows:#?}"
    );
}

#[test]
fn footer_hint_shows_question_controls_then_pending_state() {
    let mut state = ClientState::default();
    let interaction = Interaction::default();
    state.question = Some(form(true));
    assert_eq!(
        spore_tui::footer::hint(&state, &interaction, 120),
        "↑↓ select · Space toggle · Enter answer · Tab/Enter custom · Esc cancel"
    );
    state.question.as_mut().unwrap().key(key(KeyCode::Tab));
    assert!(state.question.as_ref().unwrap().is_editing());
    let hint = spore_tui::footer::hint(&state, &interaction, 120);
    assert!(hint.contains("Esc back"), "{hint}");
    assert!(!hint.contains("Esc cancel"), "{hint}");
    state.question.as_mut().unwrap().key(key(KeyCode::Esc));
    state
        .question
        .as_mut()
        .unwrap()
        .key(key(KeyCode::Char(' ')));
    assert!(
        state
            .question
            .as_mut()
            .unwrap()
            .key(key(KeyCode::Enter))
            .is_some()
    );
    assert!(state.question.as_ref().unwrap().is_pending());
    assert_eq!(
        spore_tui::footer::hint(&state, &interaction, 120),
        "Waiting for answer confirmation"
    );
}

#[test]
fn draw_interactive_replaces_the_composer_and_keeps_the_transcript_visible() {
    let mut state = ClientState::default();
    state.ready = true;
    state.pages.total = 2;
    state.entries = vec![Entry {
        role: "user".into(),
        text: "TRANSCRIPT STAYS VISIBLE".into(),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    }];
    state.question = Some(form(false));
    let mut editor = Editor::default();
    for character in "draft must not render".chars() {
        editor.insert(character);
    }
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(frame, &state, &editor, 0, &Interaction::default())
        })
        .unwrap();
    let text = buffer_text(&terminal);
    assert!(text.contains("TRANSCRIPT STAYS VISIBLE"), "{text}");
    assert!(text.contains("QUESTION"), "{text}");
    assert!(text.contains("Choose an option"), "{text}");
    assert!(text.contains("Choice 8"), "{text}");
    assert!(
        !text.contains("draft must not render"),
        "the question must replace the editor: {text}"
    );
}
