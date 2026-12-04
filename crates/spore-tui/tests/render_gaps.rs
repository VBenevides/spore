use ratatui::{Terminal, backend::TestBackend};
use spore_tui::{
    ClientState, Editor, Entry,
    commands::{Interaction, Mode, Picker, PickerKind},
    settings::Window,
    theme::{Theme, Token},
};

fn draw_skill() -> Vec<String> {
    let mut state = ClientState::default();
    state.ready = true;
    state.preferences.tool_details = true;
    state.entries = vec![Entry {
        role: "skill".into(),
        text: "demo\n## A\n\ncontent\n\n## B".into(),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    }];
    // Suppress the first-page greeting so every row belongs to the skill.
    state.pages.total = 2;
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(
                frame,
                &state,
                &Editor::default(),
                0,
                &Interaction::default(),
            )
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    buffer
        .content
        .chunks(100)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

#[test]
fn one_source_blank_line_is_one_visual_blank_row() {
    let rows = draw_skill();
    let find = |needle: &str| {
        rows.iter()
            .position(|row| row.contains(needle))
            .unwrap_or_else(|| panic!("missing {needle:?} in {rows:#?}"))
    };
    let a = find("## A");
    let content = find("content");
    let b = find("## B");
    assert_eq!(
        content,
        a + 2,
        "one blank row between A and content: {rows:#?}"
    );
    assert_eq!(
        b,
        content + 2,
        "one blank row between content and B: {rows:#?}"
    );
    assert!(
        rows[a + 1]
            .chars()
            .all(|c| c == ' ' || c == '█' || c == '\u{2502}'),
        "the spacer row has only the gutter: {:?}",
        rows[a + 1]
    );
}

#[test]
fn block_background_is_painted_behind_the_full_content_width() {
    let rows = draw_skill();
    let blank = rows
        .iter()
        .position(|row| row.contains("## A"))
        .map(|row| row + 1)
        .unwrap();
    // Redraw so the non-symbol cell style can be inspected at a column beyond
    // the line's text.
    let mut state = ClientState::default();
    state.ready = true;
    state.preferences.tool_details = true;
    state.entries = vec![Entry {
        role: "skill".into(),
        text: "demo\n## A\n\ncontent\n\n## B".into(),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    }];
    state.pages.total = 2;
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(
                frame,
                &state,
                &Editor::default(),
                0,
                &Interaction::default(),
            )
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let theme = Theme::current(true);
    let cell = &buffer.content[blank * 100 + 60];
    assert_eq!(cell.bg, theme.color(Token::SkillBlock), "row {blank}");
    assert!(
        rows[blank]
            .chars()
            .all(|c| c == ' ' || c == '█' || c == '\u{2502}')
    );
}

#[test]
fn clicking_the_colored_gutter_toggles_the_whole_block() {
    let mut state = ClientState::default();
    state.ready = true;
    state.preferences.tool_details = true;
    state.entries = vec![Entry {
        role: "skill".into(),
        text: "demo\n## A\n\ncontent\n\n## B".into(),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    }];
    state.pages.total = 2;
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(
                frame,
                &state,
                &Editor::default(),
                0,
                &Interaction::default(),
            )
        })
        .unwrap();
    let rows = terminal
        .backend()
        .buffer()
        .content
        .chunks(100)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>();
    let body_row = rows.iter().position(|row| row.contains("content")).unwrap() as u16;
    let hit = state
        .blocks
        .hits()
        .into_iter()
        .find(|hit| {
            hit.rect.x == 1
                && hit.rect.height > 1
                && body_row >= hit.rect.y
                && body_row < hit.rect.y + hit.rect.height
        })
        .expect("the colored gutter has a full-block hit target");
    let id = hit.id;
    assert!(state.blocks.expanded(&id, true));
    let toggled = state.toggle_block_at(1, body_row);
    assert_eq!(toggled, Some(false));
    assert!(!state.blocks.expanded(&id, true));
}

#[test]
fn wrapped_multi_row_header_toggles_from_a_later_header_row() {
    let mut state = ClientState::default();
    state.ready = true;
    state.preferences.tool_details = false;
    let command = format!("echo {}TAILMARK", "abcdefghij".repeat(20));
    state.entries = vec![Entry {
        role: "tool".into(),
        text: format!("TOOL bash $ {command} · completed\nshort body"),
        turn: None,
        tool_id: Some("tool-long".into()),
        images: Vec::new(),
    }];
    state.pages.total = 2;
    let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(
                frame,
                &state,
                &Editor::default(),
                0,
                &Interaction::default(),
            )
        })
        .unwrap();
    let hit = state
        .blocks
        .hits()
        .into_iter()
        .find(|hit| hit.rect.width > 1)
        .expect("the wrapped command header has a full-width hit target");
    assert!(
        hit.rect.height > 1,
        "the hit covers every wrapped header row: {:?}",
        hit.rect
    );
    let row = hit.rect.y + 1;
    assert!(row < hit.rect.y + hit.rect.height);
    let id = hit.id;
    assert_eq!(
        state.blocks.hit_at(3, row).map(|hit| hit.id),
        Some(id.clone()),
        "a row beyond the first resolves to the same block"
    );
    assert_eq!(state.toggle_block_at(3, row), Some(true));
    assert!(state.blocks.expanded(&id, false));
}

/// Two adjacent tool blocks whose single body line is three 60-column words.
/// At width 100 word wrapping needs three rows (`60 / 60 / 60`), while
/// `div_ceil(182, 100)` predicts only two. That underestimation shifts every
/// later block up a row and paints the separator with the block color.
fn draw_adjacent_wrapped_tool_blocks(expanded: bool) -> (Vec<String>, ratatui::buffer::Buffer) {
    let word = |letter: char| letter.to_string().repeat(60);
    let body = |first: char, second: char, third: char| {
        format!("{} {} {}", word(first), word(second), word(third))
    };
    let mut state = ClientState::default();
    state.ready = true;
    state.preferences.tool_details = expanded;
    state.entries = vec![
        Entry {
            role: "tool".into(),
            text: format!("TOOL bash $ echo one · completed\n{}", body('a', 'b', 'c')),
            turn: None,
            tool_id: Some("tool-1".into()),
            images: Vec::new(),
        },
        Entry {
            role: "tool".into(),
            text: format!("TOOL bash $ echo two · completed\n{}", body('d', 'e', 'f')),
            turn: None,
            tool_id: Some("tool-2".into()),
            images: Vec::new(),
        },
    ];
    state.pages.total = 2;
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(
                frame,
                &state,
                &Editor::default(),
                0,
                &Interaction::default(),
            )
        })
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    let rows = buffer
        .content
        .chunks(100)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>();
    (rows, buffer)
}

#[test]
fn adjacent_same_color_blocks_keep_the_separator_unpainted() {
    for expanded in [true, false] {
        let (rows, buffer) = draw_adjacent_wrapped_tool_blocks(expanded);
        let find = |needle: &str| {
            rows.iter()
                .position(|row| row.contains(needle))
                .unwrap_or_else(|| panic!("missing {needle:?} in {rows:#?}"))
        };
        let first = find("$ echo one");
        let second = find("$ echo two");
        // One header row, two word-wrapped body rows, then the separator.
        assert_eq!(
            second,
            first + 4,
            "wrapped body occupies two rows (expanded={expanded}): {rows:#?}"
        );
        let separator = first + 3;
        assert!(
            rows[separator]
                .trim_matches(|c: char| c == ' ' || c == '\u{2502}')
                .is_empty(),
            "separator row has no text (expanded={expanded}): {:?}",
            rows[separator]
        );
        let theme = Theme::current(true);
        let tool = theme.color(Token::ToolBlock);
        let canvas = theme.color(Token::Bg);
        for column in 0..100 {
            let cell = &buffer.content[separator * 100 + column];
            if tool != canvas {
                assert_ne!(
                    cell.bg, tool,
                    "separator row {separator} column {column} keeps the tool color \
                     (expanded={expanded}): {:?}",
                    rows[separator]
                );
            } else {
                // 16-color palettes collapse ToolBlock onto the canvas color, so
                // the separator cannot be visually distinguished from the block
                // backgrounds; it only needs to keep the canvas color.
                assert_eq!(
                    cell.bg, canvas,
                    "separator row {separator} column {column} keeps the canvas color \
                     (expanded={expanded}): {:?}",
                    rows[separator]
                );
            }
        }
        for row in first + 1..=first + 2 {
            assert_eq!(
                buffer.content[row * 100 + 90].bg,
                theme.color(Token::ToolBlock),
                "body row {row} keeps its background (expanded={expanded}): {rows:#?}"
            );
        }
    }
}

#[test]
fn pending_attachments_are_visible_above_the_composer() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("shot.png");
    image::RgbaImage::from_fn(80, 40, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 120, 255])
    })
    .save(&path)
    .unwrap();
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot["workspace"] = serde_json::json!(directory.path());
    let mut interaction = Interaction::default();
    assert!(
        interaction
            .submit("/attach shot.png", &mut state)
            .unwrap()
            .is_none()
    );
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(frame, &state, &Editor::default(), 0, &interaction)
        })
        .unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(text.contains("[Image 1] shot.png"), "{text}");
    assert!(text.contains('▀'), "thumbnail cells render: {text}");
}

#[test]
fn pending_attachments_use_native_graphics_and_keep_the_portable_fallback() {
    use spore_tui::completion::Completion;

    let directory = tempfile::tempdir().unwrap();
    let session = "live-session";
    image::RgbaImage::from_fn(80, 40, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 120, 255])
    })
    .save(directory.path().join("workspace.png"))
    .unwrap();
    let images = directory
        .path()
        .join("sessions")
        .join(session)
        .join("images");
    std::fs::create_dir_all(&images).unwrap();
    image::RgbaImage::from_fn(80, 40, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 120, 255])
    })
    .save(images.join("pasted.png"))
    .unwrap();

    for label in [
        "workspace.png".to_owned(),
        format!("spore-session://{session}/pasted.png"),
    ] {
        let mut state = ClientState::default();
        state.ready = true;
        state.snapshot["workspace"] = serde_json::json!(directory.path());
        state.snapshot["state_dir"] = serde_json::json!(directory.path());
        state.snapshot["session"] = serde_json::json!(session);
        let mut interaction = Interaction::default();
        assert!(
            interaction
                .submit(&format!("/attach {label}"), &mut state)
                .unwrap()
                .is_none()
        );
        let editor = Editor::default();
        let completion = Completion::default();
        for native in [true, false] {
            let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
            let mut overlays = None;
            terminal
                .draw(|frame| {
                    overlays = Some(spore_tui::ui::draw_with_completion_native(
                        frame,
                        &state,
                        &editor,
                        0,
                        &interaction,
                        &completion,
                        native,
                    ));
                })
                .unwrap();
            if native {
                assert!(
                    overlays.as_ref().unwrap().attachments.is_empty(),
                    "first frame is a placeholder"
                );
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while !state.refresh_pending_preview() {
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::yield_now();
                }
                terminal
                    .draw(|frame| {
                        overlays = Some(spore_tui::ui::draw_with_completion_native(
                            frame,
                            &state,
                            &editor,
                            0,
                            &interaction,
                            &completion,
                            native,
                        ));
                    })
                    .unwrap();
            }
            let overlays = overlays.unwrap();
            let text = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(text.contains("[Image 1]"), "{label}: {text}");
            if native {
                assert_eq!(overlays.attachments.len(), 1, "{label}");
                let image = &overlays.attachments[0];
                assert_eq!(
                    image.key,
                    format!("{label}:{}x{}", image.width, image.height)
                );
                assert!(image.area.width > 0 && image.area.height > 0, "{label}");
                assert!(image.area.width <= 64, "{label}");
                assert!(image.area.height <= 10, "{label}");
                assert!(image.area.bottom() <= 30, "{label}");
                assert_eq!(
                    image.rgba.len(),
                    image.width as usize * image.height as usize * 4,
                    "{label}"
                );
                assert!(
                    !text.contains('▀'),
                    "{label}: native preview reserves blank cells instead of half blocks: {text}"
                );
            } else {
                assert!(overlays.attachments.is_empty(), "{label}");
                assert!(
                    text.contains('▀'),
                    "{label}: portable fallback keeps half blocks: {text}"
                );
            }
        }
    }
}

#[test]
fn sent_workspace_image_uses_a_native_placement_and_keeps_the_portable_preview() {
    use spore_tui::completion::Completion;

    let directory = tempfile::tempdir().unwrap();
    image::RgbaImage::from_fn(80, 40, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 120, 255])
    })
    .save(directory.path().join("shot.png"))
    .unwrap();
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot["workspace"] = serde_json::json!(directory.path());
    state.entries = vec![Entry {
        role: "user".into(),
        text: "look at this".into(),
        turn: None,
        tool_id: None,
        images: vec!["shot.png".into()],
    }];
    // Suppress the first-page greeting so the placement maps directly to the
    // user block.
    state.pages.total = 2;
    let editor = Editor::default();
    let completion = Completion::default();
    for native in [true, false] {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut overlays = None;
        terminal
            .draw(|frame| {
                overlays = Some(spore_tui::ui::draw_with_completion_native(
                    frame,
                    &state,
                    &editor,
                    0,
                    &Interaction::default(),
                    &completion,
                    native,
                ));
            })
            .unwrap();
        let overlays = overlays.unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(text.contains("[Image 1] shot.png"), "{text}");
        if native {
            assert_eq!(overlays.attachments.len(), 1, "{text}");
            let image = &overlays.attachments[0];
            // The 80x40 source keeps its 2:1 aspect inside 96 columns and 10
            // rows, so the block reserves 40 columns and 10 rows.
            assert!(
                image.key.ends_with(":shot.png:320x160"),
                "unexpected key {:?}",
                image.key
            );
            assert_eq!(image.area.width, 40);
            assert_eq!(image.area.height, 10);
            assert_eq!(
                image.area.x, 3,
                "the placement starts after the border and gutter"
            );
            assert!(image.area.right() <= 100, "{:?}", image.area);
            assert!(image.area.bottom() <= 30, "{:?}", image.area);
            assert_eq!((image.width, image.height), (320, 160));
            assert_eq!(image.rgba.len(), 320 * 160 * 4);
            assert!(
                !text.contains('▀'),
                "native placement reserves blank cells: {text}"
            );
        } else {
            assert!(
                overlays.attachments.is_empty(),
                "portable rendering emits no placements"
            );
            assert!(
                text.contains('▀'),
                "the half-block preview remains available: {text}"
            );
        }
    }
}

#[test]
fn modal_overlays_keep_page_chrome_and_native_greeting_below_the_panel() {
    use spore_tui::completion::Completion;

    let directory = tempfile::tempdir().unwrap();
    image::RgbaImage::from_fn(80, 40, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 120, 255])
    })
    .save(directory.path().join("shot.png"))
    .unwrap();
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot["workspace"] = serde_json::json!(directory.path());
    state.entries = vec![Entry {
        role: "user".into(),
        text: "look at this".into(),
        turn: None,
        tool_id: None,
        images: vec!["shot.png".into()],
    }];
    state.pages.total = 2;
    let editor = Editor::default();
    let completion = Completion::default();
    let mut picker = Interaction::default();
    picker.mode = Mode::Picker(Picker {
        title: "Models".into(),
        items: Vec::new(),
        selected: 0,
        kind: PickerKind::Models,
        filter: String::new(),
        searching: false,
        rail: Default::default(),
        focus: Default::default(),
        usage: None,
        expanded: false,
    });
    let mut settings = Interaction::default();
    settings.settings = Some(Window::default());
    for (label, interaction, chat) in [
        ("chat", Interaction::default(), true),
        ("picker", picker, false),
        ("settings", settings, false),
    ] {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut overlays = None;
        terminal
            .draw(|frame| {
                overlays = Some(spore_tui::ui::draw_with_completion_native(
                    frame,
                    &state,
                    &editor,
                    0,
                    &interaction,
                    &completion,
                    true,
                ));
            })
            .unwrap();
        let overlays = overlays.unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(text.contains("Page "), "{label}: {text}");
        if chat {
            assert_eq!(overlays.attachments.len(), 1, "{label}: {text}");
        } else {
            assert!(overlays.attachments.is_empty(), "{label}: {text}");
            // The transcript is scrolled away from the native first-page
            // greeting here; the separate empty-chat test covers the native
            // greeting behind a panel.
            assert!(text.contains("look at this"), "{label}: {text}");
        }
    }
}

#[test]
fn settings_over_empty_chat_keeps_the_native_greeting_and_page_header() {
    use spore_tui::completion::Completion;

    let state = ClientState::default();
    let mut settings = Interaction::default();
    settings.settings = Some(Window::default());
    let mut terminal = Terminal::new(TestBackend::new(100, 50)).unwrap();
    let mut overlays = None;
    terminal
        .draw(|frame| {
            overlays = Some(spore_tui::ui::draw_with_completion_native(
                frame,
                &state,
                &Editor::default(),
                0,
                &settings,
                &Completion::default(),
                true,
            ));
        })
        .unwrap();
    let overlays = overlays.unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(text.contains("Page "), "{text}");
    assert!(text.contains("Spore - v"), "{text}");
    assert!(
        overlays.greeting.is_some(),
        "the native greeting must remain behind the settings panel: {text}"
    );
}

#[test]
fn pending_session_attachments_preview_from_the_session_directory() {
    let directory = tempfile::tempdir().unwrap();
    let session = "live-session";
    let images = directory
        .path()
        .join("sessions")
        .join(session)
        .join("images");
    std::fs::create_dir_all(&images).unwrap();
    image::RgbaImage::from_fn(80, 40, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 120, 255])
    })
    .save(images.join("pasted.png"))
    .unwrap();
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot["workspace"] = serde_json::json!(directory.path());
    state.snapshot["state_dir"] = serde_json::json!(directory.path());
    state.snapshot["session"] = serde_json::json!(session);
    let mut interaction = Interaction::default();
    assert!(
        interaction
            .submit(
                &format!("/attach spore-session://{session}/pasted.png"),
                &mut state
            )
            .unwrap()
            .is_none()
    );
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(frame, &state, &Editor::default(), 0, &interaction)
        })
        .unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(text.contains("[Image 1] pasted.png"), "{text}");
    assert!(text.contains('▀'), "thumbnail cells render: {text}");
}
