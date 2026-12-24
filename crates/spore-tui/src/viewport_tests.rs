use super::*;
use crate::{Entry, theme::ColorMode};
use ratatui::{Terminal, backend::TestBackend};

#[test]
fn new_output_keeps_the_reading_position_on_its_first_frame() {
    let mut state = ClientState::default();
    state.pages.total = 2;
    state.entries.push(Entry {
        role: "assistant".into(),
        text: (0..80).map(|i| format!("Line {i:03}\n")).collect(),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    });
    let theme = Theme::new(ColorMode::TrueColor, false);
    let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();
    let render = |state: &mut ClientState, terminal: &mut Terminal<TestBackend>| {
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    state,
                    frame.area(),
                    theme,
                    &[],
                    false,
                    false,
                    false,
                    0,
                );
            })
            .unwrap();
        state.hold_transcript_position();
    };
    render(&mut state, &mut terminal);
    state.transcript_scroll = 20;
    render(&mut state, &mut terminal);
    assert_eq!(
        state.transcript_scroll, 20,
        "initial scrolling must not jump to the top"
    );
    let reading = terminal.backend().buffer().clone();
    state
        .entries
        .last_mut()
        .unwrap()
        .text
        .push_str("New output\nNew output\n");
    render(&mut state, &mut terminal);
    assert_eq!(
        terminal.backend().buffer(),
        &reading,
        "the first changed frame must hold still"
    );
    render(&mut state, &mut terminal);
    assert_eq!(
        terminal.backend().buffer(),
        &reading,
        "later frames must not overcompensate"
    );
    state.scroll_page_bottom();
    render(&mut state, &mut terminal);
    assert_ne!(
        terminal.backend().buffer(),
        &reading,
        "End must resume following"
    );
}

fn draw_reference_view(
    frame: &mut Frame,
    state: &ClientState,
    width: u16,
    expanded: bool,
    requested: u16,
    theme: Theme,
) {
    let mut lines = Vec::new();
    let mut backgrounds = Vec::new();
    for block in state.section_blocks_shared().iter() {
        let output = crate::sections::render_with_images_and_theme(
            &block.section,
            width as usize,
            expanded,
            None,
            None,
            false,
            theme,
        );
        let start = lines.len();
        let end = start + output.lines.len()
            - usize::from(output.lines.last().is_some_and(|line| line.width() == 0));
        backgrounds.push((
            start,
            end,
            theme.color(crate::sections::block_background(block.section.kind)),
        ));
        lines.extend(output.lines);
    }
    let (starts, rows) = crate::ui::wrapped_starts(&lines, width as usize);
    let scroll = rows.saturating_sub(14).min(u16::MAX as usize) as u16;
    let scroll = scroll.saturating_sub(requested) as usize;
    for (start, end, color) in backgrounds {
        let top = starts[start].saturating_sub(scroll).min(14);
        let bottom = starts
            .get(end)
            .copied()
            .unwrap_or(rows)
            .saturating_sub(scroll)
            .min(14);
        if bottom > top {
            frame.buffer_mut().set_style(
                Rect::new(0, top as u16, width, (bottom - top) as u16),
                Style::default().bg(color),
            );
        }
    }
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .wrap(Wrap { trim: false })
            .scroll((scroll as u16, 0)),
        frame.area(),
    );
}

#[test]
fn virtual_view_matches_full_paragraph_across_resize_scroll_and_expansion() {
    let mut state = ClientState::default();
    state.pages.total = 2; // No first-page greeting in this oracle.
    for (role, text) in [
        ("assistant", "# Heading\nUnicode 界🦀 **bold** and `code`.\n[report](report.md)\n".repeat(8)),
        ("tool", "$ printf a-long-command-that-wraps\nline one\nline two\nline three\nline four\nline five\n".into()),
        ("assistant", "| Name | Status |\n| --- | --- |\n| item | valid |\n\nEnding text\n".repeat(6)),
    ] {
        state.entries.push(Entry { role: role.into(), text, turn: None, tool_id: None, images: Vec::new() });
    }
    let theme = Theme::new(ColorMode::TrueColor, false);
    for width in [19, 80, 31, 80] {
        for expanded in [false, true] {
            state.preferences.tool_details = expanded;
            for requested in [0, 1, 11, u16::MAX] {
                let mut actual = Terminal::new(TestBackend::new(width, 14)).unwrap();
                actual
                    .draw(|frame| {
                        draw(
                            frame,
                            &state,
                            frame.area(),
                            theme,
                            &[],
                            false,
                            false,
                            false,
                            requested,
                        );
                    })
                    .unwrap();
                let mut reference = Terminal::new(TestBackend::new(width, 14)).unwrap();
                reference
                    .draw(|frame| {
                        draw_reference_view(frame, &state, width, expanded, requested, theme);
                    })
                    .unwrap();
                assert_eq!(
                    actual.backend().buffer(),
                    reference.backend().buffer(),
                    "width={width}, expanded={expanded}, back={requested}"
                );
            }
        }
    }
}

#[test]
fn the_copy_buffer_matches_the_painted_rows() {
    let mut state = ClientState::default();
    state.pages.total = 2; // No first-page greeting in this oracle.
    state.entries.push(Entry {
        role: "assistant".into(),
        text: (0..60)
            .map(|i| format!("Line {i:03} of the answer\n"))
            .collect(),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    });
    state.entries.push(Entry {
        role: "tool".into(),
        text: "$ printf wrapped-output\nline one\nline two\nline three\n".into(),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    });
    let theme = Theme::new(ColorMode::TrueColor, false);
    let mut terminal = Terminal::new(TestBackend::new(50, 12)).unwrap();
    let render = |state: &mut ClientState, terminal: &mut Terminal<TestBackend>| {
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    state,
                    frame.area(),
                    theme,
                    &[],
                    false,
                    false,
                    false,
                    0,
                );
            })
            .unwrap();
    };
    render(&mut state, &mut terminal);
    state.transcript_scroll = 9;
    render(&mut state, &mut terminal);

    let frame = terminal.backend().buffer().clone();
    let content = content_buffer(&state, 0..=usize::MAX)
        .expect("content buffer")
        .0;
    let view = state.transcript_view.get();
    assert!(view > 0, "the state must be scrolled for this check");
    for y in 0..frame.area.height {
        let visible: String = (0..frame.area.width)
            .map(|x| frame[(x, y)].symbol())
            .collect();
        let copied: String = (0..frame.area.width)
            .map(|x| content[(x, (y as usize + view) as u16)].symbol())
            .collect();
        assert_eq!(
            copied, visible,
            "copy row {y} must hold the text painted on that row"
        );
    }
}

fn held_view_fixture() -> (ClientState, Terminal<TestBackend>) {
    let mut state = ClientState::default();
    state.pages.total = 2;
    state.busy = true;
    state.active_turn = Some("t1".into());
    // Older history from a finished turn, then the live turn's placeholder.
    state.entries.push(Entry {
        role: "assistant".into(),
        text: (0..80).map(|i| format!("Line {i:03}\n")).collect(),
        turn: Some("t0".into()),
        tool_id: None,
        images: Vec::new(),
    });
    state.entries.push(Entry {
        role: "assistant".into(),
        text: String::new(),
        turn: Some("t1".into()),
        tool_id: None,
        images: Vec::new(),
    });
    (state, Terminal::new(TestBackend::new(60, 14)).unwrap())
}

fn render_held(state: &mut ClientState, terminal: &mut Terminal<TestBackend>) {
    let theme = Theme::new(ColorMode::TrueColor, false);
    terminal
        .draw(|frame| {
            draw(
                frame,
                state,
                frame.area(),
                theme,
                &[],
                false,
                false,
                false,
                0,
            );
        })
        .unwrap();
    state.hold_transcript_position();
}

fn event(sequence: u64, kind: spore_protocol::EventKind) -> spore_protocol::Event {
    spore_protocol::Event {
        sequence,
        turn_id: Some("t1".into()),
        kind,
    }
}

/// Rows of the visible transcript that hold a `Line NNN` marker.
fn visible_lines(terminal: &Terminal<TestBackend>) -> Vec<String> {
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .filter(|row| row.contains("Line "))
        .map(|row| row.trim().to_owned())
        .collect()
}

#[test]
fn thinking_and_tool_events_keep_a_held_reading_position() {
    use spore_protocol::EventKind;
    let (mut state, mut terminal) = held_view_fixture();
    render_held(&mut state, &mut terminal);
    state.transcript_scroll = 20;
    render_held(&mut state, &mut terminal);
    let reading = visible_lines(&terminal);
    assert!(!reading.is_empty());
    let events = [
        EventKind::ReasoningDelta {
            text: "thinking one\nthinking two\nthinking three\n".into(),
        },
        EventKind::ToolStarted {
            id: "c1".into(),
            name: "read".into(),
            arguments: serde_json::json!({"path":"a.rs"}),
        },
        EventKind::ToolFinished {
            id: "c1".into(),
            output: "one\ntwo\nthree\nfour\nfive\n".into(),
            is_error: false,
        },
        EventKind::TextDelta {
            text: "answer\nanswer\nanswer\n".into(),
        },
    ];
    for (offset, kind) in events.into_iter().enumerate() {
        state.apply(event(offset as u64 + 1, kind)).unwrap();
        render_held(&mut state, &mut terminal);
        render_held(&mut state, &mut terminal);
        assert_eq!(
            visible_lines(&terminal),
            reading,
            "event {offset} moved a held view"
        );
    }
}

#[test]
fn a_turn_finishing_and_its_page_loading_keep_a_held_reading_position() {
    use spore_protocol::EventKind;
    let (mut state, mut terminal) = held_view_fixture();
    render_held(&mut state, &mut terminal);
    state.transcript_scroll = 20;
    render_held(&mut state, &mut terminal);
    assert_eq!(state.scrolled_back(), 20);
    let reading = visible_lines(&terminal);
    state
        .apply(event(
            1,
            EventKind::TurnFinished {
                text: "done".into(),
                status: "completed".into(),
                prompt_id: None,
                elapsed_ms: None,
            },
        ))
        .unwrap();
    render_held(&mut state, &mut terminal);
    render_held(&mut state, &mut terminal);
    assert_eq!(
        visible_lines(&terminal),
        reading,
        "the turn end moved the view"
    );
    let held = state.scrolled_back();
    assert!(held >= 20);
    // The client then reads the saved page of the finished turn.
    let text: String = (0..80).map(|i| format!("Line {i:03}\n")).collect();
    state
        .load_page(
            &serde_json::json!({"index":1,"total":2,"text":text,"offset":0}),
            true,
            None,
        )
        .unwrap();
    render_held(&mut state, &mut terminal);
    assert!(state.page_selected());
    // A saved page is a fresh rendering, so only the offset from the last line
    // can carry over. The reader must not land on the end of the answer.
    assert_eq!(
        state.scrolled_back(),
        held,
        "loading the saved page moved the held view to the end"
    );
    assert!(!visible_lines(&terminal).is_empty());
}

#[test]
fn live_events_do_not_move_a_selected_older_page() {
    use spore_protocol::EventKind;
    let (mut state, mut terminal) = held_view_fixture();
    let text: String = (0..80).map(|i| format!("Line {i:03}\n")).collect();
    state
        .pages
        .load(
            &serde_json::json!({"index":0,"total":3,"text":text,"offset":0}),
            false,
        )
        .unwrap();
    assert!(state.page_selected());
    render_held(&mut state, &mut terminal);
    state.pages.scroll = 20;
    render_held(&mut state, &mut terminal);
    let reading = visible_lines(&terminal);
    assert!(!reading.is_empty());
    let events = [
        EventKind::ReasoningDelta {
            text: "thinking\nmore\n".into(),
        },
        EventKind::ToolStarted {
            id: "c1".into(),
            name: "read".into(),
            arguments: serde_json::json!({"path":"a.rs"}),
        },
        EventKind::ToolFinished {
            id: "c1".into(),
            output: "x\ny\nz\n".into(),
            is_error: false,
        },
        EventKind::TextDelta {
            text: "answer\nanswer\n".into(),
        },
    ];
    for (offset, kind) in events.into_iter().enumerate() {
        state.apply(event(offset as u64 + 1, kind)).unwrap();
        render_held(&mut state, &mut terminal);
        assert_eq!(state.pages.scroll, 20, "event {offset} changed the offset");
        assert_eq!(
            visible_lines(&terminal),
            reading,
            "event {offset} moved an older page"
        );
    }
}

#[test]
fn a_held_offset_saturates_instead_of_wrapping() {
    let mut state = ClientState::default();
    state.transcript_max_scroll.set(u16::MAX);
    state.transcript_scroll = u16::MAX - 1;
    state.hold_transcript_position();
    state.transcript_max_scroll.set(u16::MAX);
    state.hold_transcript_position();
    assert_eq!(state.transcript_scroll, u16::MAX - 1);
    state.transcript_scroll = u16::MAX;
    state.transcript_max_scroll.set(u16::MAX);
    state.hold_transcript_position();
    assert_eq!(state.transcript_scroll, u16::MAX);
}

#[test]
fn the_readers_own_prompt_moves_a_held_view_to_the_new_turn() {
    let (mut state, mut terminal) = held_view_fixture();
    render_held(&mut state, &mut terminal);
    state.transcript_scroll = 20;
    render_held(&mut state, &mut terminal);
    assert_eq!(state.scrolled_back(), 20);
    // The key handler clears both offsets after a user submit.
    state.submitted("my own question");
    state.pages.scroll = 0;
    state.transcript_scroll = 0;
    render_held(&mut state, &mut terminal);
    assert_eq!(state.scrolled_back(), 0);
    assert!(state.display().contains("my own question"));
}

#[test]
fn a_resize_keeps_the_same_content_when_the_view_is_held() {
    let (mut state, mut terminal) = held_view_fixture();
    render_held(&mut state, &mut terminal);
    state.transcript_scroll = 20;
    render_held(&mut state, &mut terminal);
    let before = visible_lines(&terminal);
    assert!(!before.is_empty());
    // A taller terminal shows the same rows plus more, so the old rows stay in view.
    let mut taller = Terminal::new(TestBackend::new(60, 18)).unwrap();
    render_held(&mut state, &mut taller);
    render_held(&mut state, &mut taller);
    let after = visible_lines(&taller);
    assert!(
        after.iter().any(|row| before.contains(row)),
        "resize lost the reading position: {after:?} vs {before:?}"
    );
    let overlap = before.iter().filter(|row| after.contains(row)).count();
    assert!(overlap >= before.len() / 2, "{overlap} of {}", before.len());
}

fn row_text(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}

fn long_transcript(entries: &[(&str, String)]) -> ClientState {
    let mut state = ClientState::default();
    state.pages.total = 2;
    for (role, text) in entries {
        state.entries.push(Entry {
            role: (*role).into(),
            text: text.clone(),
            turn: None,
            tool_id: None,
            images: Vec::new(),
        });
    }
    state
        .transcript_area
        .set(Some(ratatui::layout::Rect::new(0, 0, 50, 12)));
    state
}

#[test]
fn a_copy_buffer_holds_only_the_selected_rows() {
    let tool = "$ run\n".to_owned() + &"hidden output\n".repeat(100);
    let answer: String = (0..60).map(|i| format!("Line {i:03}\n\n")).collect();
    let state = long_transcript(&[("assistant", answer), ("tool", tool)]);
    let all = content_buffer(&state, 0..=usize::MAX).unwrap().0;
    let rows = all.area.height as usize;
    // The tool block is collapsed, so its hidden lines are not copied.
    assert!(rows < 160, "{rows}");
    for first in 0..rows {
        let one = content_buffer(&state, first..=first).unwrap().0;
        assert_eq!(one.area.height, 1);
        assert_eq!(row_text(&one, 0), row_text(&all, first as u16), "{first}");
        let some = content_buffer(&state, first..=first + 6).unwrap().0;
        for y in 0..some.area.height {
            assert_eq!(row_text(&some, y), row_text(&all, first as u16 + y));
        }
    }
    assert_eq!(
        content_buffer(&state, rows..=rows).unwrap().0.area.height,
        0
    );
}

#[test]
fn rows_after_the_largest_buffer_height_can_be_copied() {
    let entries: Vec<_> = (0..70)
        .map(|block| {
            let text = (0..1000)
                .map(|i| format!("Block {block:02} line {i:04}\n\n"))
                .collect();
            ("assistant", text)
        })
        .collect();
    let state = long_transcript(&entries);
    let all = content_buffer(&state, 0..=usize::MAX).unwrap().0;
    assert_eq!(all.area.height, u16::MAX);
    let tail = content_buffer(&state, 100_000..=usize::MAX).unwrap().0;
    let last = (0..tail.area.height)
        .rev()
        .map(|y| row_text(&tail, y))
        .find(|row| !row.trim().is_empty())
        .unwrap();
    assert!(last.contains("Block 69 line 0999"), "{last}");
}

#[test]
fn a_view_with_more_blocks_than_the_cache_limit_keeps_its_layouts() {
    let mut state = ClientState::default();
    state.pages.total = 2;
    state.transcript_window = 5000;
    for block in 0..5000 {
        state.entries.push(Entry {
            role: "assistant".into(),
            text: format!("Block {block:04}"),
            turn: None,
            tool_id: None,
            images: Vec::new(),
        });
    }
    let area = |width| ratatui::layout::Rect::new(0, 0, width, 12);
    let layouts = |state: &ClientState| {
        content_buffer(state, 0..=0).unwrap();
        state.blocks.cache_usage().layout_entries
    };
    state.transcript_area.set(Some(area(50)));
    assert_eq!(layouts(&state), 5000);
    let block = state.section_blocks_shared()[10].clone();
    let layout = |state: &ClientState, width| {
        let theme = Theme::current(state.preferences.colors);
        state.blocks.layout(
            &block,
            width,
            false,
            state.preferences.colors,
            theme.ascii,
            None,
            None,
            false,
            theme,
        )
    };
    let kept = layout(&state, 50);
    assert_eq!(layouts(&state), 5000);
    assert!(std::rc::Rc::ptr_eq(&kept, &layout(&state, 50)));
    // A new width lays out every block again.
    state.transcript_area.set(Some(area(40)));
    assert_eq!(layouts(&state), 5000);
    assert!(!std::rc::Rc::ptr_eq(&kept, &layout(&state, 40)));
    // Only the block that changed is laid out again.
    let others = layout(&state, 40);
    state.entries[4999].text.push_str(" and more");
    assert_eq!(layouts(&state), 5000);
    assert!(std::rc::Rc::ptr_eq(&others, &layout(&state, 40)));
    // A shorter view drops the blocks that it does not show.
    state.entries.truncate(20);
    assert_eq!(layouts(&state), 20);
}
