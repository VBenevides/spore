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
                        let mut lines = Vec::new();
                        let mut backgrounds = Vec::new();
                        for block in state.section_blocks_shared().iter() {
                            let output = crate::sections::render_with_images(
                                &block.section,
                                width as usize,
                                expanded,
                                state.preferences.colors,
                                None,
                                None,
                                false,
                            );
                            let start = lines.len();
                            let end = start + output.lines.len()
                                - usize::from(
                                    output.lines.last().is_some_and(|line| line.width() == 0),
                                );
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
    let content = content_buffer(&state).expect("content buffer");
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
