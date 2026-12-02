use ratatui::{Terminal, backend::TestBackend};
use spore_tui::{ClientState, Editor};

fn draw(state: &ClientState, editor: &Editor) -> String {
    let mut terminal = Terminal::new(TestBackend::new(60, 30)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw(frame, state, editor, 0))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn overflow_scrolls_without_changing_the_draft_and_keyboard_follow_returns() {
    let state = ClientState::default();
    let mut editor = Editor::default();
    let text = (0..20)
        .map(|row| format!("line-{row:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    for character in text.chars() {
        editor.insert(character);
    }
    let tail = draw(&state, &editor);
    assert!(tail.contains("line-19"));
    assert!(!tail.contains("line-00"));
    assert!(state.composer_max_scroll.get() > 0);
    let area = state.composer_area.get().unwrap();
    assert_eq!(
        area.width, 57,
        "overflow reserves an inner scrollbar column"
    );
    state.composer_manual_scroll.set(Some(0));
    let head = draw(&state, &editor);
    assert!(head.contains("line-00"));
    assert!(!head.contains("line-19"));
    assert_eq!(editor.text(), text);
    state.composer_manual_scroll.set(None);
    assert!(draw(&state, &editor).contains("line-19"));
}

#[test]
fn short_drafts_need_no_scrollbar() {
    let state = ClientState::default();
    let editor = Editor::default();
    draw(&state, &editor);
    assert_eq!(state.composer_max_scroll.get(), 0);
    assert_eq!(state.composer_area.get().unwrap().width, 58);
}
