use ratatui::{Terminal, backend::TestBackend};
use spore_tui::{ClientState, Editor, commands::Interaction};

fn render_rows(state: &ClientState, editor: &Editor) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(frame, state, editor, 0, &Interaction::default())
        })
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .chunks(100)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

fn drafted(text: &str) -> Editor {
    let mut editor = Editor::default();
    for character in text.chars() {
        editor.insert(character);
    }
    editor
}

#[test]
fn queue_strip_shows_the_header_and_only_the_last_three_messages() {
    let mut state = ClientState::default();
    state.ready = true;
    for text in ["first queue", "second queue", "third queue", "fourth queue"] {
        state.queued.push_back(text.into());
    }
    let rows = render_rows(&state, &drafted("composer draft"));
    let text = rows.join("\n");

    assert!(text.contains("Queue (4)"), "{text}");
    assert!(text.contains("Alt+Up recalls the last"), "{text}");
    assert!(text.contains("[2/4] second queue"), "{text}");
    assert!(text.contains("[3/4] third queue"), "{text}");
    assert!(text.contains("[4/4] fourth queue"), "{text}");
    assert!(!text.contains("first queue"), "{text}");
    assert!(text.contains("composer draft"), "{text}");
}

#[test]
fn queue_strip_renders_a_single_item_and_keeps_the_composer_draft() {
    let mut state = ClientState::default();
    state.ready = true;
    state.queued.push_back("only queued".into());
    let rows = render_rows(&state, &drafted("keep this draft"));
    let text = rows.join("\n");

    assert!(text.contains("Queue (1)"), "{text}");
    assert!(text.contains("[1/1] only queued"), "{text}");
    assert!(text.contains("keep this draft"), "{text}");
}
