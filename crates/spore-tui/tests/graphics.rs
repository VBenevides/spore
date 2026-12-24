use base64::{Engine, engine::general_purpose::STANDARD};
use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use spore_tui::{
    ClientState, Editor,
    commands::Interaction,
    completion::{Completion, popup_rect},
    graphics::{Graphics, compatible},
    settings::Window,
    theme::{ColorMode, Theme},
};

fn theme(colors: bool) -> Theme {
    Theme::new(
        if colors {
            ColorMode::TrueColor
        } else {
            ColorMode::None
        },
        false,
    )
}

fn draw_native(
    frame: &mut ratatui::Frame,
    state: &ClientState,
    editor: &Editor,
    ui: &Interaction,
    native: bool,
) -> Option<Rect> {
    spore_tui::ui::draw_with_graphics_theme(
        frame,
        state,
        editor,
        0,
        ui,
        native,
        theme(state.preferences.colors),
    )
}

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
    let mut graphics = Graphics::with_placeholders(true, false);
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
    let mut graphics = Graphics::with_placeholders(true, false);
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
    let mut graphics = Graphics::with_placeholders(true, false);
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
    let mut disabled = Graphics::with_placeholders(false, false);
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
    let mut terminal = Terminal::new(TestBackend::new(100, 50)).unwrap();
    let mut placement = None;
    terminal
        .draw(|f| placement = draw_native(f, &state, &editor, &ui, true))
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
        .draw(|f| placement = draw_native(f, &state, &editor, &ui, true))
        .unwrap();
    let greeting = placement.expect("settings starts below the native greeting");
    assert_eq!((greeting.width, greeting.height), (16, 8));
    ui.settings = None;
    state.preferences.colors = false;
    terminal
        .draw(|f| placement = draw_native(f, &state, &editor, &ui, true))
        .unwrap();
    assert!(placement.is_none());
}
#[test]
fn settings_and_resume_redraws_keep_the_existing_native_placement() {
    let mut state = ClientState::default();
    let editor = Editor::default();
    let mut ui = Interaction::default();
    let mut terminal = Terminal::new(TestBackend::new(100, 50)).unwrap();
    let mut graphics = Graphics::with_placeholders(true, false);
    let mut out = Vec::new();
    let mut initial = None;
    for panel in 0..3 {
        if panel == 1 {
            ui.settings = Some(Window::default());
        } else if panel == 2 {
            ui.settings = None;
            ui.submit("/resume", &mut state).unwrap().unwrap();
            ui.track("list".into(), spore_tui::commands::Pending::Sessions);
            ui.receive(
                &serde_json::json!({"id":"list","result":{"sessions":[
                    {"id":"previous","preview":"Latest prompt","messages":4,"pages":1}
                ]}}),
                &mut state,
            );
        }
        for _ in 0..3 {
            let mut placement = None;
            terminal
                .draw(|f| {
                    placement = draw_native(f, &state, &editor, &ui, true);
                    graphics
                        .prepare_frame(&mut out, f.buffer_mut(), placement)
                        .unwrap();
                })
                .unwrap();
            graphics.show(&mut out, placement).unwrap();
            if initial.is_none() {
                initial = placement;
                assert!(initial.is_some());
            } else {
                assert_eq!(placement, initial, "panels leave the greeting in place");
                assert!(out.is_empty(), "redraw must not hide or re-place the logo");
            }
            out.clear();
        }
    }
    state.preferences.colors = false;
    terminal
        .draw(|f| {
            let placement = draw_native(f, &state, &editor, &ui, true);
            assert!(placement.is_none());
            graphics
                .prepare_frame(&mut out, f.buffer_mut(), placement)
                .unwrap();
            assert!(
                !graphics.visible(),
                "hide before the text diff covers the logo"
            );
        })
        .unwrap();
    assert!(String::from_utf8_lossy(&out).contains("a=d,d=i"));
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
            .draw(|f| image = draw_native(f, &state, &editor, &ui, native))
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
                draw_native(f, &state, &editor, &ui, native);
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
fn command_completion_hides_only_overlapping_native_greetings_and_restores_them() {
    for transcript in [false, true] {
        for height in [20, 50] {
            let mut state = ClientState::default();
            if transcript {
                state.accept_snapshot(serde_json::json!({
                    "session": "completion-regression",
                    "messages": [{"role": "user", "text": "Hello"}]
                }));
                assert!(
                    !state.entries.is_empty(),
                    "exercise the transcript renderer"
                );
                assert!(spore_tui::greeting::first_page(&state));
            }
            let mut editor = Editor::default();
            editor.insert('/');
            let interaction = Interaction::default();
            let mut completion = Completion::default();
            let mut terminal = Terminal::new(TestBackend::new(100, height)).unwrap();
            // Keep the first-page transcript at its top even on a short terminal.
            let mut draw = |completion: &Completion| {
                let mut overlays = None;
                terminal
                    .draw(|frame| {
                        overlays = Some(spore_tui::ui::draw_with_completion_native_theme(
                            frame,
                            &state,
                            &editor,
                            u16::MAX,
                            &interaction,
                            completion,
                            true,
                            theme(state.preferences.colors),
                        ));
                    })
                    .unwrap();
                if completion.is_open() {
                    let text = terminal
                        .backend()
                        .buffer()
                        .content
                        .iter()
                        .map(|cell| cell.symbol())
                        .collect::<String>();
                    assert!(text.contains("Commands"), "command popup must be rendered");
                }
                overlays.unwrap()
            };
            let initial = draw(&completion)
                .greeting
                .expect("native greeting is visible before completion opens");
            completion.refresh(&editor, true, &[]);
            assert!(completion.is_open());
            let open = draw(&completion).greeting;
            // A single-line editor has a three-row composer. The recorded input
            // area is inside its border; popup_rect needs the outer composer.
            let input = state.composer_area.get().expect("composer was drawn");
            let composer = Rect::new(0, input.y - 1, 100, 3);
            let popup = popup_rect(
                Rect::new(0, 0, 100, height),
                composer,
                completion.popup_height(),
            );
            assert_eq!(
                initial.intersects(popup),
                height == 20,
                "fixture must overlap only on the short terminal: transcript={transcript}, logo={initial:?}, popup={popup:?}"
            );
            if height == 20 {
                assert!(
                    open.is_none(),
                    "completion must suppress the overlapping native logo: transcript={transcript}, logo={open:?}, popup={popup:?}"
                );
            } else {
                assert_eq!(open, Some(initial), "a disjoint popup must keep the logo");
            }
            completion.dismiss(&editor);
            assert!(!completion.is_open());
            assert_eq!(
                draw(&completion).greeting,
                Some(initial),
                "closing completion restores the native logo: transcript={transcript}, height={height}"
            );
        }
    }
}

#[test]
fn a_terminal_too_short_for_native_uses_the_simplified_layout() {
    let native = spore_tui::greeting::placement_with_graphics(Rect::new(0, 0, 80, 8), true, true);
    assert_eq!(native.logo.unwrap().height, 8);
    let small = spore_tui::greeting::placement_with_graphics(Rect::new(0, 0, 80, 7), true, true);
    assert!(small.logo.is_none());
}
