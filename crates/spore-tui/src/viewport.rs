//! Virtual transcript rendering. Block geometry is cached independently of
//! rendered output, so a warm frame visits metadata but paints visible blocks only.
use crate::{ClientState, sections::BlockHit, theme::Theme};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Text},
    widgets::{Paragraph, Widget, Wrap},
};
use std::collections::BTreeMap;

#[cfg(test)]
#[path = "viewport_tests.rs"]
mod tests;

fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

#[allow(clippy::too_many_arguments)]
fn greeting_lines(
    state: &ClientState,
    area: Rect,
    width: usize,
    native: bool,
    alternate_view: bool,
    at_top: bool,
    panels: &[Rect],
    overlays: &mut crate::ui::Overlays,
    theme: Theme,
) -> Vec<Line<'static>> {
    let on_first_page = state.page_selected() || !state.entries.is_empty();
    if !(on_first_page && crate::greeting::first_page(state)) {
        return Vec::new();
    }
    let visible = native
        && !alternate_view
        && crate::greeting::transcript_native_with_theme(area, state, true, at_top, theme)
            .is_some_and(|rect| !panels.iter().any(|panel| overlaps(rect, *panel)));
    if let Some(rect) =
        crate::greeting::transcript_native_with_theme(area, state, visible, at_top, theme)
    {
        overlays.greeting = Some(rect);
        return crate::greeting::transcript_native_lines(
            state,
            width as u16,
            crate::greeting::NATIVE_TEXT_INDENT,
        );
    }
    crate::greeting::transcript_lines(state, width as u16)
}

fn scroll_request(page: bool, requested: u16, bottom: u16, state: &ClientState) -> u16 {
    if page || state.transcript_scroll == 0 || state.transcript_anchor.is_none() {
        return requested;
    }
    requested.saturating_add(bottom.saturating_sub(state.transcript_max_scroll.get()))
}

#[allow(clippy::too_many_arguments)]
fn paint_block_background(
    buffer: &mut ratatui::buffer::Buffer,
    rect: Rect,
    width: usize,
    top: usize,
    scroll: usize,
    background_rows: usize,
    view_end: usize,
    theme: Theme,
    kind: crate::sections::Kind,
) -> usize {
    let end = top.saturating_add(background_rows).min(view_end);
    let height = end.saturating_sub(top.max(scroll));
    if height > 0 {
        buffer.set_style(
            Rect::new(rect.x, rect.y, width as u16, height as u16),
            Style::default().bg(theme.color(crate::sections::block_background(kind))),
        );
    }
    height
}

fn push_collapsible_hits(
    hits: &mut Vec<BlockHit>,
    id: &str,
    expanded: bool,
    rect: Rect,
    top: usize,
    scroll: usize,
    background_height: usize,
) {
    if top >= scroll {
        hits.push(BlockHit {
            id: id.to_string(),
            rect: Rect::new(rect.x, rect.y, rect.width, 1),
            expanded,
        });
    }
    if background_height > 0 {
        hits.push(BlockHit {
            id: id.to_string(),
            rect: Rect::new(rect.x, rect.y, 1, background_height as u16),
            expanded,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_link_hits(
    state: &ClientState,
    links: &[crate::links::RenderedLink],
    starts: &[usize],
    top: usize,
    scroll: usize,
    view_end: usize,
    transcript: Rect,
    panels: &[Rect],
) {
    for link in links {
        let Some(local) = starts.get(link.line) else {
            continue;
        };
        let absolute = top.saturating_add(*local);
        if absolute < scroll || absolute >= view_end || link.column >= transcript.width {
            continue;
        }
        let rect = Rect::new(
            transcript.x.saturating_add(link.column),
            transcript.y.saturating_add((absolute - scroll) as u16),
            link.width.min(transcript.width - link.column),
            1,
        );
        if !panels.iter().any(|panel| overlaps(rect, *panel)) {
            state.link_hits.borrow_mut().push(crate::links::LinkHit {
                rect,
                target: link.target.clone(),
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_native_attachments(
    attachments: &[crate::sections::NativeAttachment],
    starts: &[usize],
    top: usize,
    scroll: usize,
    view_end: usize,
    transcript: Rect,
    overlays: &mut crate::ui::Overlays,
) {
    for attachment in attachments {
        let Some(local) = starts.get(attachment.line) else {
            continue;
        };
        let absolute = top.saturating_add(*local);
        if absolute < scroll || absolute.saturating_add(attachment.rows as usize) > view_end {
            continue;
        }
        let x = transcript.x.saturating_add(2);
        if x.saturating_add(attachment.columns) > transcript.right() {
            continue;
        }
        let rect = Rect::new(
            x,
            transcript.y.saturating_add((absolute - scroll) as u16),
            attachment.columns,
            attachment.rows,
        );
        if overlays
            .greeting
            .is_some_and(|greeting| overlaps(rect, greeting))
        {
            continue;
        }
        overlays
            .attachments
            .push(crate::attachment_graphics::NativeImage {
                key: attachment.key.clone(),
                area: rect,
                width: attachment.width,
                height: attachment.height,
                rgba: attachment.rgba.clone(),
            });
    }
}

fn requested_scroll(state: &ClientState, page: bool, scroll_back: u16) -> u16 {
    let stored = if page {
        state.pages.scroll
    } else {
        state.transcript_scroll
    };
    scroll_back.max(stored)
}

fn draw_greeting(
    buffer: &mut ratatui::buffer::Buffer,
    greeting: &[Line<'static>],
    transcript: Rect,
    prefix_rows: usize,
    scroll: usize,
) {
    if scroll >= prefix_rows || transcript.height == 0 {
        return;
    }
    let height = prefix_rows
        .saturating_sub(scroll)
        .min(transcript.height as usize) as u16;
    Paragraph::new(Text::from(greeting.to_vec()))
        .wrap(Wrap { trim: false })
        .scroll((scroll as u16, 0))
        .render(
            Rect::new(transcript.x, transcript.y, transcript.width, height),
            buffer,
        );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw(
    frame: &mut Frame<'_>,
    state: &ClientState,
    area: Rect,
    theme: Theme,
    panels: &[Rect],
    native: bool,
    alternate_view: bool,
    native_attachments: bool,
    scroll_back: u16,
) -> crate::ui::Overlays {
    let mut overlays = crate::ui::Overlays::default();
    let blocks = state.section_blocks_shared();
    let workspace = state.snapshot["workspace"]
        .as_str()
        .map(std::path::Path::new);
    let images = state.session_images_dir();
    let width = area.width.clamp(1, crate::theme::MAX_CONTENT_WIDTH) as usize;
    state.blocks.begin_layout_pass();
    let layouts: Vec<_> = blocks
        .iter()
        .map(|block| {
            state.blocks.layout(
                block,
                width,
                state
                    .blocks
                    .expanded(&block.id, state.preferences.tool_details),
                state.preferences.colors,
                theme.ascii,
                workspace,
                images.as_deref(),
                native_attachments,
                theme,
            )
        })
        .collect();
    state.blocks.end_layout_pass();
    let raw_rows: usize = layouts.iter().map(|layout| layout.rows).sum();
    let page = state.page_selected();
    let requested = scroll_back.max(requested_scroll(state, page, scroll_back));
    let raw_bottom = raw_rows
        .saturating_sub(area.height as usize)
        .min(u16::MAX as usize) as u16;
    let at_top = raw_bottom.saturating_sub(requested) == 0;
    let mut greeting = greeting_lines(
        state,
        area,
        width,
        native,
        alternate_view,
        at_top,
        panels,
        &mut overlays,
        theme,
    );
    if blocks.is_empty() {
        greeting.push(Line::styled(
            "What would you like to work on?",
            theme.style(crate::theme::Token::Muted),
        ));
    }
    let prefix_rows = crate::ui::wrapped_starts(&greeting, width).1;
    let total = prefix_rows.saturating_add(raw_rows);
    let bottom = total
        .saturating_sub(area.height as usize)
        .min(u16::MAX as usize) as u16;
    // The event loop updates the stored bottom-relative offset using the last
    // frame's geometry. Compensate for rows first discovered in this frame too,
    // so streamed output does not move a reader for one frame before settling.
    let requested = scroll_request(page, requested, bottom, state);
    if page {
        state.page_max_scroll.set(bottom);
    } else {
        state.transcript_max_scroll.set(bottom);
    }
    let scroll = if overlays.greeting.is_some() {
        0
    } else {
        bottom.saturating_sub(requested) as usize
    };
    let transcript = crate::theme::content(area);
    state.transcript_area.set(Some(transcript));
    state.transcript_view.set(scroll);
    state.transcript_native.set(native);
    state.transcript_native_attachments.set(native_attachments);
    state.transcript_alternate.set(alternate_view);
    let hits = paint_content(
        frame.buffer_mut(),
        state,
        transcript,
        width,
        blocks.as_slice(),
        &layouts,
        &greeting,
        prefix_rows,
        scroll,
        theme,
        panels,
        native_attachments,
        &mut overlays,
        true,
    );
    state.blocks.set_hits(hits);
    overlays
}

/// Paint the transcript body into `buffer`. `scroll` selects the first visible
/// content row. Copying calls this with the full content height and no scroll,
/// so it reads exactly the rows the frame shows instead of guessing wrapping.
#[allow(clippy::too_many_arguments)]
fn paint_content(
    buffer: &mut ratatui::buffer::Buffer,
    state: &ClientState,
    transcript: Rect,
    width: usize,
    blocks: &[crate::sections::Block],
    layouts: &[std::rc::Rc<crate::sections::BlockLayout>],
    greeting: &[Line<'static>],
    prefix_rows: usize,
    scroll: usize,
    theme: Theme,
    panels: &[Rect],
    native_attachments: bool,
    overlays: &mut crate::ui::Overlays,
    record: bool,
) -> Vec<BlockHit> {
    let workspace = state.snapshot["workspace"]
        .as_str()
        .map(std::path::Path::new);
    let images = state.session_images_dir();
    let view_end = scroll.saturating_add(transcript.height as usize);
    draw_greeting(buffer, greeting, transcript, prefix_rows, scroll);
    let mut top = prefix_rows;
    let mut hits = Vec::new();
    for (block, layout) in blocks.iter().zip(layouts) {
        let end = top.saturating_add(layout.rows);
        if end <= scroll || top >= view_end {
            top = end;
            continue;
        }
        let expanded = state
            .blocks
            .expanded(&block.id, state.preferences.tool_details);
        let output = state.blocks.render_with_theme(
            block,
            width,
            expanded,
            state.preferences.colors,
            theme.ascii,
            workspace,
            images.as_deref(),
            native_attachments,
            theme,
        );
        let row = top.saturating_sub(scroll);
        let skipped = scroll.saturating_sub(top);
        let height = end.min(view_end).saturating_sub(top.max(scroll));
        let rect = Rect::new(
            transcript.x,
            transcript.y.saturating_add(row as u16),
            transcript.width,
            height as u16,
        );
        let background_height = paint_block_background(
            buffer,
            rect,
            width,
            top,
            scroll,
            layout.background_rows,
            view_end,
            theme,
            block.section.kind,
        );
        if record && block.section.collapsible() {
            push_collapsible_hits(
                &mut hits,
                &block.id,
                expanded,
                rect,
                top,
                scroll,
                background_height,
            );
        }
        if record {
            collect_link_hits(
                state,
                &output.links,
                &layout.starts,
                top,
                scroll,
                view_end,
                transcript,
                panels,
            );
            if native_attachments {
                collect_native_attachments(
                    &output.attachments,
                    &layout.starts,
                    top,
                    scroll,
                    view_end,
                    transcript,
                    overlays,
                );
            }
        }
        // Block lines are prewrapped, but retain Paragraph's word-wrap behavior
        // for table/header lines. Only this visible block is visited here.
        let lines: Vec<_> = output
            .lines
            .iter()
            .map(|line| Line {
                style: line.style,
                alignment: line.alignment,
                spans: line
                    .spans
                    .iter()
                    .map(|span| ratatui::text::Span::styled(span.content.as_ref(), span.style))
                    .collect(),
            })
            .collect();
        Paragraph::new(Text::from(lines))
            .wrap(Wrap { trim: false })
            .scroll((skipped.min(u16::MAX as usize) as u16, 0))
            .render(rect, buffer);
        top = end;
    }
    hits
}

/// Rows of a copy buffer that wrapping split apart.
#[derive(Debug, Default)]
pub struct Wraps {
    /// Rows that continue on the next row, with the columns their text uses.
    pub lines: BTreeMap<u16, u16>,
    /// Wrapped table rows by first buffer row: for each row, the first column
    /// and text width of every cell.
    pub tables: BTreeMap<u16, Vec<Vec<(u16, u16)>>>,
}

/// The rendered transcript rows in `selected`, including rows outside the
/// visible window. A selection extended by scrolling can reach rows above the
/// viewport, so copying reads them from here instead of the on-screen buffer.
/// Row 0 of the buffer is the first selected content row. One buffer holds at
/// most 65535 rows.
///
/// [`Wraps`] tells the caller which of these rows belong together.
pub fn content_buffer(
    state: &ClientState,
    selected: std::ops::RangeInclusive<usize>,
) -> Option<(ratatui::buffer::Buffer, Wraps)> {
    let area = state.transcript_area.get()?;
    if area.width == 0 || area.height == 0 {
        return None;
    }
    let theme = crate::theme::Theme::current(state.preferences.colors);
    let blocks = state.section_blocks_shared();
    let width = area.width.clamp(1, crate::theme::MAX_CONTENT_WIDTH) as usize;
    let workspace = state.snapshot["workspace"]
        .as_str()
        .map(std::path::Path::new);
    let images = state.session_images_dir();
    let native_attachments = state.transcript_native_attachments.get();
    state.blocks.begin_layout_pass();
    let layouts: Vec<_> = blocks
        .iter()
        .map(|block| {
            state.blocks.layout(
                block,
                width,
                state
                    .blocks
                    .expanded(&block.id, state.preferences.tool_details),
                state.preferences.colors,
                theme.ascii,
                workspace,
                images.as_deref(),
                native_attachments,
                theme,
            )
        })
        .collect();
    state.blocks.end_layout_pass();
    let raw_rows: usize = layouts.iter().map(|layout| layout.rows).sum();
    let mut overlays = crate::ui::Overlays::default();
    let mut greeting = greeting_lines(
        state,
        area,
        width,
        state.transcript_native.get(),
        state.transcript_alternate.get(),
        true,
        &[],
        &mut overlays,
        theme,
    );
    if blocks.is_empty() {
        greeting.push(Line::styled(
            "What would you like to work on?",
            theme.style(crate::theme::Token::Muted),
        ));
    }
    let prefix_rows = crate::ui::wrapped_starts(&greeting, width).1;
    let rows = prefix_rows.saturating_add(raw_rows);
    // Columns start at zero so the copied text uses the same offsets as the
    // content cells stored by the mouse handler.
    let first = *selected.start();
    let end = selected.end().saturating_add(1).min(rows);
    let height = end.saturating_sub(first).min(u16::MAX as usize) as u16;
    let buffer_area = Rect::new(0, 0, area.width, height);
    let mut buffer = ratatui::buffer::Buffer::empty(buffer_area);
    paint_content(
        &mut buffer,
        state,
        buffer_area,
        width,
        blocks.as_slice(),
        &layouts,
        &greeting,
        prefix_rows,
        first,
        theme,
        &[],
        native_attachments,
        &mut overlays,
        false,
    );
    let mut wraps = Wraps::default();
    let mut top = prefix_rows;
    for (block, layout) in blocks.iter().zip(&layouts) {
        let block_end = top.saturating_add(layout.rows);
        if block_end > first && top < end {
            let output = state.blocks.render_with_theme(
                block,
                width,
                state
                    .blocks
                    .expanded(&block.id, state.preferences.tool_details),
                state.preferences.colors,
                theme.ascii,
                workspace,
                images.as_deref(),
                native_attachments,
                theme,
            );
            for &line in &output.joins {
                // The row above the continuation holds the wrapped text.
                let row = top + layout.starts[line] - 1;
                if row >= first && row < end {
                    let columns = output.lines[line - 1].width().min(usize::from(area.width));
                    wraps.lines.insert((row - first) as u16, columns as u16);
                }
            }
            for table in &output.table_rows {
                let row = top + layout.starts[table.line];
                let skipped = first.saturating_sub(row);
                let cells: Vec<_> = table
                    .cells
                    .iter()
                    .skip(skipped)
                    .take(end.saturating_sub(row + skipped))
                    .cloned()
                    .collect();
                // A table too wide for the view wraps again when painted.
                // Its cell positions no longer apply then.
                let next = table.line + table.cells.len();
                let height = layout.starts.get(next).copied().unwrap_or(layout.rows)
                    - layout.starts[table.line];
                if !cells.is_empty() && height == table.cells.len() {
                    wraps.tables.insert((row + skipped - first) as u16, cells);
                }
            }
        }
        top = block_end;
    }
    Some((buffer, wraps))
}
