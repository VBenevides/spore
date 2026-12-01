use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use spore_tui::{
    ClientState, Editor,
    commands::Interaction,
    completion::{Completion, popup_rect},
    theme::{Theme, Token},
};

#[test]
fn composer_gutter_and_text_share_fixed_left_origin() {
    let mut fixed_gutter = None;
    for width in [80, 100, 120, 200] {
        let height = 30;
        let state = ClientState::default();
        let mut editor = Editor::default();
        for c in "draft a reply".chars() {
            editor.insert(c);
        }
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| spore_tui::ui::draw(frame, &state, &editor, 0))
            .unwrap();
        let cursor = terminal.get_cursor_position().unwrap();
        let buffer = terminal.backend().buffer();
        let theme = Theme::current(state.preferences.colors);
        let accent = theme.color(Token::Emerald);
        let surface = theme.color(Token::Surface);
        let gutters: Vec<(u16, u16)> = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .filter(|&(x, y)| buffer[(x, y)].symbol() == "▎" && buffer[(x, y)].fg == accent)
            .collect();
        assert!(!gutters.is_empty(), "no composer gutter at width {width}");

        let gutter_x = gutters[0].0;
        assert!(
            gutters.iter().all(|&(x, _)| x == gutter_x),
            "gutter x moved at width {width}: {gutters:?}"
        );
        assert_eq!(
            *fixed_gutter.get_or_insert(gutter_x),
            gutter_x,
            "gutter origin changed at width {width}"
        );
        assert_eq!(gutter_x, 0, "gutter is not at the terminal origin");

        let row = gutters[0].1;
        assert_eq!(
            buffer[(gutter_x, row)].bg,
            surface,
            "composer background does not start at gutter origin at width {width}"
        );
        let text_x = (gutter_x + 1..width)
            .find(|&x| buffer[(x, row)].symbol() == "d")
            .unwrap_or_else(|| panic!("no input text at width {width}"));
        assert_eq!(
            text_x,
            gutter_x + 2,
            "input text is not two columns right of the gutter at width {width}"
        );
        let rendered: String = (text_x..text_x + 13)
            .map(|x| buffer[(x, row)].symbol())
            .collect();
        assert_eq!(
            rendered, "draft a reply",
            "input text shifted at width {width}"
        );
        assert_eq!(
            (cursor.x, cursor.y),
            (text_x + 13, row),
            "cursor is not at the end of input at width {width}"
        );
    }
}

#[test]
fn composer_wrap_preserves_leading_spaces_and_tab_indentation() {
    assert_eq!(
        spore_tui::components::wrap_lines("  indented", 20),
        ["  indented"]
    );
    assert_eq!(
        spore_tui::components::wrap_lines("\tindented", 20),
        ["    indented"]
    );
    assert_eq!(
        spore_tui::components::wrap_lines(" \tindented", 20),
        ["    indented"]
    );
    assert_eq!(
        spore_tui::components::wrap_lines("first\n  second\n\tthird", 20),
        ["first", "  second", "    third"]
    );
}

#[test]
fn composer_caret_accounts_for_leading_whitespace() {
    assert_eq!(spore_tui::components::caret_position("  text", 20), (0, 6));
    assert_eq!(spore_tui::components::caret_position("\ttext", 20), (0, 8));
}

#[test]
fn composer_wrap_breaks_at_word_boundaries() {
    assert_eq!(
        spore_tui::components::wrap_lines("hello big world", 10),
        ["hello big ", "world"]
    );
    assert_eq!(
        spore_tui::components::wrap_lines("abcdefghij", 4),
        ["abcd", "efgh", "ij"]
    );
    assert_eq!(
        spore_tui::components::wrap_lines("one\ntwo", 10),
        ["one", "two"]
    );
}

#[test]
fn composer_caret_follows_the_word_wrapped_rows() {
    assert_eq!(
        spore_tui::components::caret_position("hello big world", 10),
        (1, 5)
    );
    assert_eq!(
        spore_tui::components::caret_position("hello big wor", 10),
        (1, 3)
    );
    assert_eq!(spore_tui::components::caret_position("", 10), (0, 0));
    // A line that exactly fills the width puts the caret on the next row.
    assert_eq!(spore_tui::components::caret_position("abcde", 5), (1, 0));
}

#[test]
fn wrapped_composer_caret_sits_after_the_last_character() {
    let text = "wrap this sentence across several rows please";
    let height = 24u16;
    for width in [26u16, 32, 40] {
        let mut editor = Editor::default();
        for character in text.chars() {
            editor.insert(character);
        }
        let state = ClientState::default();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| spore_tui::ui::draw(frame, &state, &editor, 0))
            .unwrap();
        let cursor = terminal.get_cursor_position().unwrap();
        let buffer = terminal.backend().buffer();

        let (row, column) = spore_tui::components::caret_position(text, usize::from(width - 2));
        let origin_row = (0..height)
            .find(|&y| buffer[(2, y)].symbol() == "w")
            .unwrap_or_else(|| panic!("no composer text at width {width}"));
        assert_eq!(
            (cursor.x, cursor.y),
            (2 + column as u16, origin_row + row as u16),
            "caret is not at the wrapped end of the text at width {width}"
        );

        let last = text.chars().next_back().unwrap().to_string();
        if cursor.x > 0 {
            assert_eq!(
                buffer[(cursor.x - 1, cursor.y)].symbol(),
                last,
                "caret is not right after the last character at width {width}"
            );
            assert_eq!(
                buffer[(cursor.x, cursor.y)].symbol(),
                " ",
                "caret covers a glyph at width {width}"
            );
        }
    }
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n0000";

#[test]
fn an_open_popup_and_a_pending_attachment_never_share_a_row() {
    let directory = tempfile::tempdir().unwrap();
    let images = directory.path().join("images");
    std::fs::create_dir_all(&images).unwrap();
    let mut interaction = Interaction::default();
    interaction
        .attach_image_bytes(PNG, directory.path(), Some((&images, "session-1")))
        .expect("a png header is accepted");
    let mut editor = Editor::default();
    editor.insert('/');
    let mut completion = Completion::default();
    completion.refresh(&editor, true, &[]);
    assert!(completion.is_open(), "the command popup is not open");
    let state = ClientState::default();
    let (width, height) = (80u16, 30u16);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_with_completion(
                frame,
                &state,
                &editor,
                0,
                &interaction,
                &completion,
                false,
            );
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let row_text = |y: u16| -> String { (0..width).map(|x| buffer[(x, y)].symbol()).collect() };
    let rows = || (0..height).map(row_text).collect::<Vec<_>>();
    let caption = (0..height)
        .find(|&y| row_text(y).contains("[Image 1]"))
        .unwrap_or_else(|| panic!("no attachment caption: {:?}", rows()));
    let composer = (0..height)
        .find(|&y| row_text(y).contains('▎'))
        .unwrap_or_else(|| panic!("no composer gutter: {:?}", rows()));
    let popup = popup_rect(
        buffer.area,
        Rect::new(0, composer, width, 1),
        completion.popup_height(),
    );
    // The preview band ends on the caption row, so a caption above the popup is
    // above every preview row.
    assert!(
        caption < popup.y,
        "the preview shares a row with the popup: caption {caption}, popup {popup:?}"
    );
    assert!(
        popup.bottom() <= composer,
        "the popup does not end above the composer: popup {popup:?}, composer {composer}"
    );
}
