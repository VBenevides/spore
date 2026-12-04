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
