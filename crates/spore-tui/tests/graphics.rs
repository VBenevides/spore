use base64::{Engine, engine::general_purpose::STANDARD};
use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use spore_tui::{
    ClientState, Editor,
    commands::Interaction,
    graphics::{Graphics, compatible},
    settings::Window,
};

#[test]
fn failed_upload_remains_observable_and_can_be_cleaned_up() {
    struct Fails;
    impl std::io::Write for Fails {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("injected terminal write failure"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut graphics = Graphics::new(true);
    let error = graphics
        .show(&mut Fails, Some(Rect::new(0, 0, 16, 8)))
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("injected terminal write failure")
    );
    let mut out = Vec::new();
    graphics.clear(&mut out).unwrap();
    let cleanup = String::from_utf8(out).unwrap();
    assert!(cleanup.contains("m=0,q=2"));
    assert!(cleanup.contains("a=d,d=I"));
}

#[test]
fn detection_requires_kitty_for_tmux_placeholders() {
    for (term, program) in [
        ("xterm-kitty", ""),
        ("xterm-ghostty", ""),
        ("xterm-256color", "ghostty"),
    ] {
        assert!(compatible(term, program, false, false));
        assert!(compatible(term, program, true, true));
    }
    for (term, program) in [
        ("dumb", "ghostty"),
        ("screen-256color", "ghostty"),
        ("tmux-256color", "ghostty"),
        ("xterm-256color", ""),
        ("linux", ""),
    ] {
        assert!(!compatible(term, program, false, false));
    }
    assert!(compatible("xterm-256color", "", false, true));
    assert!(compatible("xterm-256color", "", true, true));
    for term in ["tmux-256color", "screen-256color"] {
        assert!(compatible(term, "kitty", true, false));
        assert!(!compatible(term, "ghostty", true, false));
        assert!(compatible(term, "tmux", true, true));
        assert!(!compatible(term, "tmux", true, false));
        assert!(!compatible(term, "kitty", false, true));
    }
    assert!(!compatible("xterm-ghostty", "ghostty", true, false));
    assert!(!compatible("dumb", "kitty", true, true));
}
#[test]
fn bundled_original_is_uploaded_once_and_placed_in_sixteen_by_eight_cells() {
    let mut graphics = Graphics::new(true);
    let mut out = Vec::new();
    let area = Rect::new(2, 3, 16, 8);
    graphics.show(&mut out, Some(area)).unwrap();
    let text = String::from_utf8(out.clone()).unwrap();
    assert!(text.contains("a=t,f=32,s=144,v=140"));
    assert!(text.contains("c=16,r=8,C=1,q=2"));
    let mut encoded = Vec::new();
    for part in text.split("\x1b_G").skip(1) {
        let command = part.split("\x1b\\").next().unwrap();
        if let Some((header, data)) = command.split_once(';') {
            assert!(data.len() <= 4096);
            assert_eq!(data.len() % 4, 0);
            assert!(header.contains("q=2"));
            encoded.extend_from_slice(data.as_bytes());
        }
    }
    assert_eq!(
        STANDARD.decode(encoded).unwrap(),
        include_bytes!("../data/greeting-kitty.rgba")
    );
    out.clear();
    graphics.hide(&mut out).unwrap();
    assert!(String::from_utf8_lossy(&out).contains("a=d,d=i"));
    out.clear();
    graphics
        .show(&mut out, Some(Rect::new(5, 6, 16, 8)))
        .unwrap();
    let reposition = String::from_utf8_lossy(&out);
    assert!(!reposition.contains("a=t"));
    assert!(reposition.contains("a=p"));
    out.clear();
    graphics.clear(&mut out).unwrap();
    assert!(String::from_utf8_lossy(&out).contains("a=d,d=I"));
    out.clear();
    graphics.clear(&mut out).unwrap();
    assert!(out.is_empty());
}
#[test]
fn resize_invalidation_removes_the_image_and_forces_the_next_frame_to_reupload() {
    let mut graphics = Graphics::new(true);
    let mut out = Vec::new();
    graphics
        .show(&mut out, Some(Rect::new(0, 0, 16, 8)))
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out).matches("a=t").count(), 1);
    out.clear();
    graphics.hide(&mut out).unwrap();
    assert!(String::from_utf8_lossy(&out).contains("a=d,d=i"));
    out.clear();
    graphics.invalidate(&mut out).unwrap();
    let cleanup = String::from_utf8_lossy(&out);
    assert!(cleanup.contains("a=d,d=I"));
    assert!(!cleanup.contains("a=t"));
    out.clear();
    graphics
        .show(&mut out, Some(Rect::new(4, 5, 16, 8)))
        .unwrap();
    let redraw = String::from_utf8_lossy(&out);
    assert_eq!(redraw.matches("a=t").count(), 1);
    assert_eq!(redraw.matches("a=p").count(), 1);
    out.clear();
    graphics.invalidate(&mut out).unwrap();
    assert!(String::from_utf8_lossy(&out).contains("a=d,d=I"));
    out.clear();
    graphics.invalidate(&mut out).unwrap();
    assert!(out.is_empty());
}
#[test]
fn fallback_never_sends_graphics_and_modal_panels_keep_the_native_greeting() {
    let mut disabled = Graphics::new(false);
    let mut out = Vec::new();
    disabled
        .show(&mut out, Some(Rect::new(0, 0, 16, 8)))
        .unwrap();
    disabled.hide(&mut out).unwrap();
    disabled.clear(&mut out).unwrap();
    assert!(out.is_empty());
    let mut state = ClientState::default();
    let editor = Editor::default();
    let mut ui = Interaction::default();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let mut placement = None;
    terminal
        .draw(|f| placement = spore_tui::ui::draw_with_graphics(f, &state, &editor, 0, &ui, true))
        .unwrap();
    assert_eq!(placement.unwrap().height, 8);
    assert_eq!(placement.unwrap().width, 16);
    assert!(
        !terminal
            .backend()
            .buffer()
            .content
            .iter()
            .any(|c| c.symbol() == "▀")
    );
    ui.settings = Some(Window::default());
    terminal
        .draw(|f| placement = spore_tui::ui::draw_with_graphics(f, &state, &editor, 0, &ui, true))
        .unwrap();
    let greeting = placement.expect("settings starts below the native greeting");
    assert_eq!((greeting.width, greeting.height), (16, 8));
    ui.settings = None;
    state.preferences.colors = false;
    terminal
        .draw(|f| placement = spore_tui::ui::draw_with_graphics(f, &state, &editor, 0, &ui, true))
        .unwrap();
    assert!(placement.is_none());
}
#[test]
fn empty_chat_text_is_below_the_greeter_not_under_the_native_image() {
    let state = ClientState::default();
    let editor = Editor::default();
    let ui = Interaction::default();
    for native in [true, false] {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut image = None;
        terminal
            .draw(|f| image = spore_tui::ui::draw_with_graphics(f, &state, &editor, 0, &ui, native))
            .unwrap();
        let buffer = terminal.backend().buffer();
        if let Some(rect) = image {
            for y in rect.y..rect.bottom() {
                for x in rect.x..rect.right() {
                    assert!(
                        buffer[(x, y)].symbol().trim().is_empty(),
                        "text under native image at {x},{y}"
                    );
                }
            }
        }
        let rows = (0..30)
            .map(|y| {
                (0..100)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        let prompt = rows
            .iter()
            .position(|row| row.contains("What would you like to work on?"))
            .expect("prompt remains visible after greeter");
        let bottom = image.map_or_else(
            || rows.iter().rposition(|row| row.contains('▀')).unwrap() + 1,
            |rect| usize::from(rect.bottom()),
        );
        assert!(
            prompt > bottom,
            "prompt must follow the entire image with a gap"
        );
        assert_eq!(
            rows.iter()
                .filter(|row| row.contains("What would you like"))
                .count(),
            1
        );
    }
}
#[test]
fn wrapped_help_stays_above_the_prompt_and_notes_stay_below_the_greeting() {
    let mut state = ClientState::default();
    state.accept_snapshot(
        serde_json::json!({"session":"long-session-name-".repeat(5),"messages":[]}),
    );
    state.note("Connection ready.");
    let editor = Editor::default();
    let ui = Interaction::default();
    for native in [false, true] {
        let mut terminal = Terminal::new(TestBackend::new(60, 30)).unwrap();
        terminal
            .draw(|f| {
                spore_tui::ui::draw_with_graphics(f, &state, &editor, 0, &ui, native);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows = (0..30)
            .map(|y| (0..60).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>();
        let help = rows.iter().position(|r| r.contains("/settings")).unwrap();
        let prompt = rows
            .iter()
            .position(|r| r.contains("What would you like to work on?"))
            .unwrap();
        let note = rows
            .iter()
            .position(|r| r.contains("Connection ready."))
            .unwrap();
        let title = rows.iter().position(|r| r.contains("Spore - v")).unwrap();
        assert!(
            title < note,
            "notes render in the bottom strip, never above the icon"
        );
        assert!(note > prompt, "notes stay below the greeting prompt");
        assert!(help < prompt);
    }
}
#[test]
fn a_terminal_too_short_for_native_uses_the_simplified_layout() {
    let native = spore_tui::greeting::placement_with_graphics(Rect::new(0, 0, 80, 8), true, true);
    assert_eq!(native.logo.unwrap().height, 8);
    let small = spore_tui::greeting::placement_with_graphics(Rect::new(0, 0, 80, 7), true, true);
    assert!(small.logo.is_none());
}
