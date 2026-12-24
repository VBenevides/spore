//! Revision-owned composer geometry. Keep only the two scrollbar widths.
use crate::{Editor, components, sanitize};
use std::{collections::VecDeque, rc::Rc};
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub(crate) struct Cache {
    text: Option<Rc<String>>,
    layouts: VecDeque<(usize, Rc<Wrapped>)>,
    caret: Option<(usize, usize, (usize, usize))>,
}
pub(crate) struct Wrapped {
    pub rows: Vec<String>,
    pub logical_starts: Vec<usize>,
    pub end: (usize, usize),
}
impl Editor {
    pub(crate) fn display_input(&self) -> Rc<String> {
        let mut cache = self.composer_cache.borrow_mut();
        Rc::clone(
            cache
                .text
                .get_or_insert_with(|| Rc::new(sanitize(&self.text()))),
        )
    }
    pub(crate) fn wrapped_input(&self, width: usize) -> Rc<Wrapped> {
        let width = width.max(1);
        let input = self.display_input();
        let mut cache = self.composer_cache.borrow_mut();
        if let Some((_, rows)) = cache.layouts.iter().find(|(key, _)| *key == width) {
            return Rc::clone(rows);
        }
        let mut rows = Vec::new();
        let mut logical_starts = Vec::new();
        for line in input.split('\n') {
            logical_starts.push(rows.len());
            rows.extend(components::wrap_lines(line, width));
        }
        let last = rows.len().saturating_sub(1);
        let cells = rows.last().map_or(0, |line| line.width());
        let end = if cells >= width {
            (last + 1, 0)
        } else {
            (last, cells)
        };
        let wrapped = Rc::new(Wrapped {
            rows,
            logical_starts,
            end,
        });
        if cache.layouts.len() == 2 {
            cache.layouts.pop_front();
        }
        cache.layouts.push_back((width, Rc::clone(&wrapped)));
        wrapped
    }
    pub(crate) fn wrapped_caret(&self, width: usize) -> (usize, usize) {
        if self.cursor == self.buffer.len() {
            return self.wrapped_input(width).end;
        }
        let mut cache = self.composer_cache.borrow_mut();
        if let Some((cursor, key, position)) = cache.caret
            && cursor == self.cursor
            && key == width
        {
            return position;
        }
        let position = components::caret_position(&sanitize(&self.before_cursor()), width);
        cache.caret = Some((self.cursor, width, position));
        position
    }
}

impl Editor {
    /// Buffer indexes where the drawn row that holds the caret starts and ends.
    /// The end never reaches the next row: a caret at the first character of a
    /// row belongs to that row, so a soft-wrapped row ends one character early.
    /// The last row of a logical line ends at the line end.
    fn visual_row_bounds(&self, width: usize) -> (usize, usize) {
        let layout = self.wrapped_input(width);
        let line_start = self.line_start_at(self.cursor);
        let line_end = self.line_end_at(self.cursor);
        let line = self.buffer[..line_start]
            .iter()
            .filter(|character| **character == '\n')
            .count();
        let first_row = layout.logical_starts.get(line).copied().unwrap_or(0);
        let after_rows = layout
            .logical_starts
            .get(line + 1)
            .copied()
            .unwrap_or(layout.rows.len());
        let rows =
            &layout.rows[first_row.min(layout.rows.len())..after_rows.min(layout.rows.len())];
        // Offset of each index in the drawn text, which drops control
        // characters and expands tabs to four-column stops.
        let mut offsets = Vec::with_capacity(line_end - line_start + 1);
        let (mut offset, mut column) = (0usize, 0usize);
        for character in &self.buffer[line_start..line_end] {
            offsets.push(offset);
            if sanitize(&character.to_string()).is_empty() {
                continue;
            }
            if *character == '\t' {
                let spaces = 4 - column % 4;
                offset += spaces;
                column += spaces;
            } else {
                offset += 1;
                column += unicode_width::UnicodeWidthChar::width(*character).unwrap_or(0);
            }
        }
        offsets.push(offset);
        let at = offsets[self.cursor - line_start];
        let (mut row_start, mut row_end, mut last) = (0usize, 0usize, true);
        let mut total = 0usize;
        for (index, row) in rows.iter().enumerate() {
            let next = total + row.chars().count();
            if at < next {
                (row_start, row_end, last) = (total, next, index + 1 == rows.len());
                break;
            }
            (row_start, row_end) = (total, next);
            total = next;
        }
        let first = |target: usize| offsets.iter().position(|value| *value >= target);
        let start = first(row_start).unwrap_or(0);
        let end = if last {
            line_end - line_start
        } else {
            first(row_end)
                .map_or(line_end - line_start, |next| next.saturating_sub(1))
                .max(start)
        };
        (line_start + start, line_start + end)
    }
    /// Move to the start of the drawn row that holds the caret.
    pub fn home_visual(&mut self, width: usize) {
        let (start, _) = self.visual_row_bounds(width);
        self.move_to(start, false);
    }
    /// Move to the end of the drawn row that holds the caret.
    pub fn end_visual(&mut self, width: usize) {
        let (_, end) = self.visual_row_bounds(width);
        self.move_to(end, false);
    }
    /// Extend the selection to the start of the drawn row.
    pub fn select_home_visual(&mut self, width: usize) {
        let (start, _) = self.visual_row_bounds(width);
        self.move_to(start, true);
    }
    /// Extend the selection to the end of the drawn row.
    pub fn select_end_visual(&mut self, width: usize) {
        let (_, end) = self.visual_row_bounds(width);
        self.move_to(end, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_movement_reuses_rows_and_mutations_invalidate_them() {
        let mut editor = Editor::default();
        editor.insert_paste("abc\ndef");
        let rows = editor.wrapped_input(4);
        let revision = editor.revision();
        editor.left();
        assert_eq!(editor.revision(), revision);
        assert!(Rc::ptr_eq(&rows, &editor.wrapped_input(4)));
        editor.insert('x');
        assert_ne!(editor.revision(), revision);
        assert!(!Rc::ptr_eq(&rows, &editor.wrapped_input(4)));
        assert_eq!(editor.wrapped_input(4).logical_starts, [0, 1]);
        editor.undo();
        editor.redo();
        editor.clear();
        editor.restore_draft("new");
        assert_eq!(editor.wrapped_input(4).rows, ["new"]);
        editor.wrapped_input(5);
        editor.wrapped_input(6);
        assert_eq!(editor.composer_cache.borrow().layouts.len(), 2);
    }
    #[test]
    fn long_unicode_tokens_keep_graphemes_and_terminate_at_narrow_widths() {
        for token in ["é", "界", "e\u{301}", "👩\u{200d}💻", "❤️"] {
            let input = token.repeat(2000);
            for width in [1, 2, 8, 116] {
                let rows = components::wrap_lines(&input, width);
                assert_eq!(rows.concat(), input);
                if width >= 2 {
                    assert!(rows.iter().all(|row| row.width() <= width));
                }
            }
        }
        assert_eq!(components::wrap_lines("abcd", 4), ["abcd"]);
        assert_eq!(components::caret_position("abcd", 4), (1, 0));
        assert_eq!(components::wrap_lines("a\n", 4), ["a", ""]);
    }
}
