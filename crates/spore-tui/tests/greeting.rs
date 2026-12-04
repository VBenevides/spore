use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use serde_json::json;
use spore_tui::{ClientState, Editor};

fn draw(
    state: &ClientState,
    width: u16,
    height: u16,
    native: bool,
) -> (String, Vec<String>, Option<Rect>) {
    draw_scrolled(state, width, height, native, 0)
}

fn draw_scrolled(
    state: &ClientState,
    width: u16,
    height: u16,
    native: bool,
    scroll_back: u16,
) -> (String, Vec<String>, Option<Rect>) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let mut image = None;
    terminal
        .draw(|frame| {
            image = spore_tui::ui::draw_with_graphics(
                frame,
                state,
                &Editor::default(),
                scroll_back,
                &Default::default(),
                native,
            );
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let rows = (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>();
    (rows.join("\n"), rows, image)
}

fn images_enabled() -> bool {
    let theme = spore_tui::theme::Theme::current(true);
    !theme.ascii
        && theme.mode != spore_tui::theme::ColorMode::None
        && std::env::var_os("SPORE_NO_IMAGES").is_none()
}

#[test]
fn empty_greeting_places_version_session_and_commands_next_to_icon() {
    // Sizes include the two-cell pane border.
    for (width, height) in [(122, 34), (58, 27), (22, 14)] {
        let mut state = ClientState::default();
        state.ready = true;
        state.snapshot = json!({"session":"acorn-blue-coral-dawn-elm"});
        let (text, _, image) = draw(&state, width, height, true);
        assert!(text.contains(concat!("Spore - v", env!("CARGO_PKG_VERSION"))));
        assert!(text.contains("Session:"));
        if width >= 58 {
            assert!(text.contains("Session: acorn-blue-coral-dawn-elm"));
            assert!(text.contains("/ commands"));
            assert!(
                text.contains("What would you like to work on?"),
                "missing prompt at width {width}"
            );
        }
        if width == 22 {
            assert!(!text.contains('▀') && !text.contains('▄'));
        }
        if images_enabled() && width >= 34 {
            assert_eq!(image.map(|rect| (rect.width, rect.height)), Some((16, 8)));
            assert!(!text.contains('▀') && !text.contains('▄'));
        } else {
            assert!(image.is_none());
        }
    }
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({"session":"acorn-blue-coral-dawn-elm"});
    let (text, _, image) = draw(&state, 120, 30, false);
    assert!(image.is_none());
    if images_enabled() {
        assert!(text.contains('▀') || text.contains('▄'));
    }
}

#[test]
fn submitted_first_page_at_top_uses_native_greeting_beside_the_image() {
    for width in [42, 82, 122] {
        let mut state = ClientState::default();
        state.ready = true;
        state.snapshot = json!({"session":"acorn-blue-coral-dawn-elm"});
        state.submitted("hello");
        let (text, rows, image) = draw(&state, width, 30, true);
        let greeting = rows.iter().position(|row| row.contains("Spore - v"));
        let prompt = rows.iter().position(|row| row.contains("hello"));
        assert!(text.contains(concat!("Spore - v", env!("CARGO_PKG_VERSION"))));
        if width >= 62 {
            assert!(text.contains("Session: acorn-blue-coral-dawn-elm"));
        } else {
            assert!(text.contains("Session:"));
        }
        assert!(text.contains("/ commands"));
        assert!(text.contains("hello"));
        assert!(
            greeting < prompt,
            "greeting must stay above the first message at width {width}"
        );
        if images_enabled() && width >= 42 {
            assert_eq!(
                image.map(|rect| (rect.width, rect.height)),
                Some((16, 8)),
                "page one at the top should request the native image"
            );
            assert!(
                !text.contains('▀') && !text.contains('▄'),
                "native greeting must not duplicate the half-block mark"
            );
            assert_eq!(
                greeting,
                Some(3),
                "greeting sits beside the image, not after nine blank rows"
            );
            assert!(
                rows[2]
                    .trim_matches(|c: char| c == '\u{2502}' || c == ' ')
                    .is_empty(),
                "the first row under the border stays blank"
            );
            assert!(
                rows[3].starts_with(&format!("\u{2502}{}", " ".repeat(19))),
                "greeting starts in the 19-column text area: {:?}",
                rows[3]
            );
            assert!(
                prompt.is_some_and(|row| row >= 10),
                "conversation stays below the eight-row image at width {width}"
            );
        } else {
            assert!(image.is_none());
        }
    }
}

#[test]
fn returning_to_page_one_keeps_the_greeting_beside_the_native_image() {
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({"session":"restored-session"});
    state
        .pages
        .load(
            &json!({
                "index":0,
                "text":"remembered prompt\nremembered answer",
                "offset":0,
                "total":2
            }),
            false,
        )
        .unwrap();
    let (_, rows, image) = draw(&state, 90, 30, true);
    let greeting = rows
        .iter()
        .position(|row| row.contains("Spore - v"))
        .unwrap();
    let content = rows
        .iter()
        .position(|row| row.contains("remembered prompt"))
        .unwrap();
    if images_enabled() {
        let rect = image.expect("resumed page one at the top uses the native image");
        assert_eq!((rect.width, rect.height), (16, 8));
        assert_eq!(rect.y, 2, "native image starts at the greeting area top");
        assert_eq!(greeting, 3, "greeting begins one row below the area top");
        assert!(
            rows[3].starts_with(&format!("\u{2502}{}", " ".repeat(19))),
            "greeting text keeps the 19-column image indent: {:?}",
            rows[3]
        );
        assert!(
            content >= 10,
            "conversation text starts below the native image"
        );
    } else {
        assert!(image.is_none());
    }
    assert!(greeting < content);
}

#[test]
fn initial_greeting_puts_the_logo_first_and_notes_below_it() {
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({"session":"acorn-blue-coral-dawn-elm"});
    state.note("Ctrl+C 1/3 · press 2 more to quit");
    state.note("UNSANDBOXED: commands run with host-user permissions.");
    for native in [false, true] {
        let (_, rows, image) = draw(&state, 120, 30, native);
        let greeting = rows
            .iter()
            .position(|row| row.contains("Spore - v"))
            .unwrap();
        let note = rows
            .iter()
            .position(|row| row.contains("UNSANDBOXED"))
            .expect("the latest note stays visible in the bottom strip");
        let quit = rows.iter().position(|row| row.contains("Ctrl+C 1/3"));
        assert!(
            note > greeting,
            "notes render below the greeting, never above the logo (native={native})"
        );
        assert!(
            quit.is_none_or(|row| row > greeting),
            "queued notes must not render above the logo (native={native})"
        );
        assert!(
            rows[..greeting]
                .iter()
                .all(|row| !row.contains("UNSANDBOXED") && !row.contains("Ctrl+C")),
            "nothing renders before the icon (native={native})"
        );
        if native && images_enabled() {
            let rect = image.expect("native image");
            assert_eq!(
                rect.y, 2,
                "the native image starts at the greeting area top"
            );
        } else if !native && images_enabled() {
            assert!(
                rows[2].contains('▀') || rows[2].contains('▄'),
                "the half-block logo owns the first greeting row"
            );
            assert_eq!(greeting, 3, "text is vertically centered beside the logo");
        } else {
            assert!(image.is_none());
            assert_eq!(greeting, 2, "the text greeting starts at the area top");
        }
    }
}

#[test]
fn scrolled_page_one_falls_back_to_the_half_block_greeting() {
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({"session":"acorn-blue-coral-dawn-elm"});
    let long = (0..40)
        .map(|index| format!("remembered line {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    state
        .pages
        .load(
            &json!({
                "index":0,
                "text":long,
                "offset":0,
                "total":1
            }),
            false,
        )
        .unwrap();
    let (_, _, image) = draw_scrolled(&state, 80, 30, true, 1);
    assert!(image.is_none(), "scrolled page one cannot place the image");
    if images_enabled() {
        let fallback = spore_tui::greeting::transcript_lines(&state, 80)
            .into_iter()
            .flat_map(|line| line.spans.into_iter().map(|span| span.content.into_owned()))
            .collect::<String>();
        assert!(fallback.contains('▀') || fallback.contains('▄'));
    }
}

#[test]
fn later_pages_do_not_repeat_the_greeting() {
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({"session":"acorn-blue-coral-dawn-elm"});
    state.submitted("hello");
    for index in [1, 2, 4] {
        state.pages.index = Some(index);
        state.pages.total = 5;
        let (text, _, image) = draw(&state, 100, 30, true);
        assert!(!text.contains("Spore - v"), "page {index} has a greeting");
        assert!(!text.contains("Session: acorn-blue-coral-dawn-elm"));
        assert!(text.contains("hello"));
        assert!(image.is_none());
    }
    state.pages.index = Some(0);
    state.pages.total = 5;
    state.pages.offset = 24_000;
    let (text, _, _) = draw(&state, 100, 30, true);
    assert!(
        !text.contains("Spore - v"),
        "later chunks of page one must not repeat the prefix"
    );
}

#[test]
fn resumed_first_page_shows_the_greeting() {
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({"session":"restored-session"});
    state
        .pages
        .load(
            &json!({
                "index":0,
                "text":"remembered prompt\nremembered answer",
                "offset":0,
                "total":2
            }),
            false,
        )
        .unwrap();
    let (text, rows, image) = draw(&state, 90, 30, false);
    let greeting = rows.iter().position(|row| row.contains("Spore - v"));
    let content = rows
        .iter()
        .position(|row| row.contains("remembered prompt"));
    assert!(text.contains(concat!("Spore - v", env!("CARGO_PKG_VERSION"))));
    assert!(text.contains("Session: restored-session"));
    assert!(text.contains("/ commands"));
    assert!(text.contains("remembered answer"));
    assert!(greeting < content, "greeting must precede resumed page one");
    assert!(image.is_none());
    let (text, rows, image) = draw(&state, 90, 30, true);
    if images_enabled() {
        assert_eq!(
            image.map(|rect| (rect.width, rect.height)),
            Some((16, 8)),
            "resumed page one at the top uses the native image"
        );
        assert!(!text.contains('▀') && !text.contains('▄'));
        let greeting = rows
            .iter()
            .position(|row| row.contains("Spore - v"))
            .unwrap();
        assert_eq!(greeting, 3, "greeting sits beside the native image");
        assert!(
            rows[3].starts_with(&format!("\u{2502}{}", " ".repeat(19))),
            "greeting keeps the image indent: {:?}",
            rows[3]
        );
        let content = rows
            .iter()
            .position(|row| row.contains("remembered prompt"))
            .unwrap();
        assert!(content >= 10, "conversation stays below the native image");
    } else {
        assert!(image.is_none());
    }
}

#[test]
fn disabled_colors_keep_a_readable_text_greeting() {
    let mut state = ClientState::default();
    state.preferences.colors = false;
    state.snapshot = json!({"session":"acorn-blue-coral-dawn-elm"});
    state.submitted("hello");
    let (text, _, image) = draw(&state, 80, 30, true);
    assert!(text.contains(concat!("Spore - v", env!("CARGO_PKG_VERSION"))));
    assert!(text.contains("Session: acorn-blue-coral-dawn-elm"));
    assert!(text.contains("/ commands"));
    assert!(text.contains("hello"));
    assert!(!text.contains('▀') && !text.contains('▄'));
    assert!(image.is_none());
}

#[test]
fn first_page_selection_includes_unconfirmed_and_resumed_pages_only() {
    let mut state = ClientState::default();
    assert!(spore_tui::greeting::first_page(&state));
    state.pages.index = Some(0);
    state.pages.total = 2;
    assert!(spore_tui::greeting::first_page(&state));
    state.pages.offset = 24_000;
    assert!(!spore_tui::greeting::first_page(&state));
    state.pages.offset = 0;
    state.pages.index = Some(1);
    assert!(!spore_tui::greeting::first_page(&state));
    state.pages.index = None;
    state.pages.total = 3;
    assert!(!spore_tui::greeting::first_page(&state));
}
