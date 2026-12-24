use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use spore_tui::{
    ClientState, Editor,
    commands::Interaction,
    completion::{Completion, popup_rect},
    theme::{ColorMode, Theme, Token},
};

fn test_theme() -> Theme {
    Theme::new(ColorMode::TrueColor, false)
}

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
        // The composer is the bottom-most box: its left border column is the
        // fixed origin, and the text starts one cell inside it.
        let row = (0..height)
            .find(|&y| buffer[(0, y)].symbol() == "│" && buffer[(1, y)].symbol() == "d")
            .unwrap_or_else(|| panic!("no composer row at width {width}"));
        let gutter_x = 0;
        assert_eq!(
            buffer[(gutter_x, row)].fg,
            accent,
            "the focused composer border is not accented at width {width}"
        );
        assert_eq!(*fixed_gutter.get_or_insert(gutter_x), gutter_x);
        assert_eq!(
            buffer[(gutter_x + 1, row)].bg,
            surface,
            "composer background does not start inside the border at width {width}"
        );
        let text_x = gutter_x + 1;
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
        let origin_row = 1
            + (0..height)
                .rev()
                .find(|&y| buffer[(0, y)].symbol() == "\u{256d}")
                .unwrap_or_else(|| panic!("no composer border at width {width}"));
        assert_eq!(
            (cursor.x, cursor.y),
            (1 + column as u16, origin_row + row as u16),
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
        .rev()
        .find(|&y| row_text(y).starts_with('╭'))
        .unwrap_or_else(|| panic!("no composer border: {:?}", rows()));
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

fn border_colors(state: &ClientState) -> (ratatui::style::Color, ratatui::style::Color) {
    let editor = Editor::default();
    let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive_with_theme(
                frame,
                state,
                &editor,
                0,
                &Interaction::default(),
                test_theme(),
            )
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let top = (0..24u16)
        .find(|&y| buffer[(0, y)].symbol() == "\u{256d}")
        .expect("transcript border");
    let bottom = (0..24u16)
        .rev()
        .find(|&y| buffer[(0, y)].symbol() == "\u{256d}")
        .expect("composer border");
    (buffer[(0, top)].fg, buffer[(0, bottom)].fg)
}

#[test]
fn the_focused_pane_has_the_accent_border() {
    let mut state = ClientState::default();
    let theme = test_theme();
    let accent = theme.color(Token::Emerald);
    let (output, composer) = border_colors(&state);
    assert_eq!(composer, accent, "the composer is focused by default");
    assert_ne!(output, accent);
    state.transcript_focused = true;
    let (output, composer) = border_colors(&state);
    assert_eq!(output, accent, "the output border takes the accent");
    assert_ne!(composer, accent);
}

#[test]
fn clicking_the_output_focuses_it_and_clicking_elsewhere_returns() {
    let mut state = ClientState::default();
    state.submitted("hello");
    let editor = Editor::default();
    let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw(frame, &state, &editor, 0))
        .unwrap();
    assert!(!state.transcript_focused);
    assert_eq!(state.focus_transcript_at(5, 5), Some((4, 3)));
    assert!(state.transcript_focused);
    assert_eq!(state.transcript_caret, Some((4, 3)));
    assert_eq!(state.focus_transcript_at(5, 22), None);
    assert!(!state.transcript_focused);
}

#[test]
fn a_multi_row_selection_runs_from_the_left_edge_on_later_rows() {
    let mut state = ClientState::default();
    state.submitted("hello");
    let editor = Editor::default();
    let draw = |state: &ClientState| {
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        terminal
            .draw(|frame| {
                spore_tui::ui::draw_interactive_with_theme(
                    frame,
                    state,
                    &editor,
                    0,
                    &Interaction::default(),
                    test_theme(),
                )
            })
            .unwrap();
        terminal.backend().buffer().clone()
    };
    draw(&state);
    let plain = draw(&state);
    state.transcript_selection = Some(((10, 3), (5, 5)));
    let selected = draw(&state);
    let body = state.transcript_area.get().unwrap();
    let bg = |buffer: &ratatui::buffer::Buffer, column: u16, row: u16| {
        buffer[(body.x + column, body.y + row)].bg
    };
    // The first row starts at the anchor column.
    assert_eq!(bg(&selected, 9, 3), bg(&plain, 9, 3));
    assert_ne!(bg(&selected, 10, 3), bg(&plain, 10, 3));
    // A middle row is highlighted from its first column.
    assert_ne!(bg(&selected, 0, 4), bg(&plain, 0, 4));
    // The last row ends at the head column.
    assert_ne!(bg(&selected, 0, 5), bg(&plain, 0, 5));
    assert_ne!(bg(&selected, 5, 5), bg(&plain, 5, 5));
    assert_eq!(bg(&selected, 6, 5), bg(&plain, 6, 5));
}
