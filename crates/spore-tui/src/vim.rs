//! Bounded Vim-style composer editing, without Ex commands or external execution.
use crate::Editor;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Normal,
    Insert,
    Visual,
}
impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "NORMAL",
            Self::Insert => "INSERT",
            Self::Visual => "VISUAL",
        }
    }
}

#[derive(Default)]
pub struct Vim {
    pub mode: Mode,
    count: usize,
    operator: Option<char>,
    operator_count: usize,
    g: bool,
    find: Option<char>,
    register: String,
    linewise: bool,
    sequence: Vec<KeyEvent>,
    last: Vec<KeyEvent>,
    dirty: bool,
    insert_undo: Option<usize>,
}

fn class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

impl Vim {
    /// Editing keys never contribute to the host interruption sequence.
    pub fn key_with_cancel(
        &mut self,
        key: KeyEvent,
        editor: &mut Editor,
        cancel: &mut crate::CancelGuard,
    ) -> bool {
        let handled = self.key(key, editor);
        if handled || self.mode != Mode::Normal {
            cancel.reset();
        }
        handled
    }

    /// Return false only for host shortcuts or Esc in Normal mode.
    pub fn key(&mut self, key: KeyEvent, editor: &mut Editor) -> bool {
        if key.code == KeyCode::Char('.') && self.mode == Mode::Normal && self.operator.is_none() {
            let replay = self.last.clone();
            let count = self.count.max(1);
            self.count = 0;
            for _ in 0..count {
                for key in &replay {
                    self.key(*key, editor);
                }
            }
            return true;
        }
        let before = editor.buffer.clone();
        if self.sequence.len() < crate::EDIT_CAPACITY {
            self.sequence.push(key);
        }
        let handled = self.process(key, editor);
        let undo = self.mode == Mode::Normal
            && (key.code == KeyCode::Char('u')
                || (key.code == KeyCode::Char('r')
                    && key.modifiers.contains(KeyModifiers::CONTROL)));
        self.dirty |= before != editor.buffer && !undo;
        if self.mode == Mode::Normal
            && self.operator.is_none()
            && self.find.is_none()
            && !self.g
            && self.count == 0
        {
            if self.dirty {
                self.last = self.sequence.clone();
            }
            self.sequence.clear();
            self.dirty = false;
        }
        handled
    }

    fn insert(&mut self, editor: &mut Editor) {
        if self.insert_undo.is_none() {
            self.insert_undo = Some(editor.undo.len());
            editor.record(false);
        }
        self.mode = Mode::Insert;
        editor.anchor = None;
    }

    fn escape(&mut self, editor: &mut Editor) -> bool {
        let consumed = self.mode != Mode::Normal
            || self.operator.is_some()
            || self.find.is_some()
            || self.g
            || self.count > 0;
        if self.mode == Mode::Insert {
            if let Some(start) = self.insert_undo.take() {
                editor.undo.truncate(start + 1);
            }
            if editor.cursor > editor.line_start_at(editor.cursor) {
                editor.cursor -= 1;
            }
        }
        editor.inserting = false;
        editor.anchor = None;
        self.mode = Mode::Normal;
        self.operator = None;
        self.find = None;
        self.g = false;
        self.count = 0;
        consumed
    }

    fn process(&mut self, key: KeyEvent, editor: &mut Editor) -> bool {
        if key.code == KeyCode::Esc {
            return self.escape(editor);
        }
        if key.modifiers.contains(KeyModifiers::ALT) {
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if self.mode == Mode::Normal && key.code == KeyCode::Char('r') {
                editor.redo();
                return true;
            }
            return false;
        }
        if self.mode == Mode::Insert {
            match key.code {
                KeyCode::Char(c) => editor.insert(c),
                KeyCode::Backspace => editor.backspace(),
                KeyCode::Delete => editor.delete(),
                // Sending remains a host operation, not a Vim command.
                KeyCode::Enter | KeyCode::Tab => return false,
                KeyCode::Left => editor.left(),
                KeyCode::Right => editor.right(),
                KeyCode::Up => self.vertical(editor, -1),
                KeyCode::Down => self.vertical(editor, 1),
                KeyCode::Home => editor.home(),
                KeyCode::End => editor.end(),
                _ => return false,
            }
            return true;
        }
        let c = match key.code {
            KeyCode::Char(c) => c,
            KeyCode::Left => 'h',
            KeyCode::Right => 'l',
            KeyCode::Up => 'k',
            KeyCode::Down => 'j',
            _ => return false,
        };
        if let Some(find) = self.find.take() {
            let count = self.take_count();
            let start = editor.cursor;
            let end = self.find_target(editor, find, c, count);
            self.finish_motion(editor, start, end, matches!(find, 'f' | 't'));
            return true;
        }
        if c.is_ascii_digit() && (c != '0' || self.count > 0) {
            self.count = (self.count * 10 + c.to_digit(10).unwrap() as usize).min(9999);
            return true;
        }
        if self.g {
            self.g = false;
            if c == 'g' {
                let start = editor.cursor;
                let line = self.take_count().saturating_sub(1);
                let end = self.line_index(editor, line);
                if let Some(operator) = self.operator.take() {
                    self.line_operation(editor, operator, start, end);
                } else {
                    self.finish_motion(editor, start, end, false);
                }
            } else {
                self.operator = None;
                self.count = 0;
            }
            return true;
        }
        if c == 'g' {
            self.g = true;
            return true;
        }
        if matches!(c, 'f' | 't' | 'F' | 'T') {
            self.find = Some(c);
            return true;
        }
        if self.mode == Mode::Visual && matches!(c, 'd' | 'x' | 'c' | 'y') {
            let anchor = editor.anchor.unwrap_or(editor.cursor);
            let start = anchor.min(editor.cursor);
            let end = (anchor.max(editor.cursor) + 1).min(editor.buffer.len());
            self.operate(editor, c, start, end, false);
            return true;
        }
        if matches!(c, 'd' | 'c' | 'y') {
            if self.operator == Some(c) {
                let count = self.take_count();
                let start = editor.line_start_at(editor.cursor);
                let mut end = start;
                for _ in 0..count {
                    end = (editor.line_end_at(end) + 1).min(editor.buffer.len());
                }
                self.operate(editor, c, start, end, true);
            } else {
                self.operator = Some(c);
                self.operator_count = self.count.max(1);
                self.count = 0;
            }
            return true;
        }
        let explicit_count = self.count > 0;
        let count = self.take_count();
        let start = editor.cursor;
        let mut target = start;
        match c {
            'h' => target = start.saturating_sub(count).max(editor.line_start_at(start)),
            'l' => {
                target = start
                    .saturating_add(count)
                    .min(editor.line_end_at(start).saturating_sub(1).max(start))
            }
            'j' | 'k' => {
                for _ in 0..count {
                    self.vertical(editor, if c == 'j' { 1 } else { -1 });
                }
                target = editor.cursor;
            }
            'w' | 'b' | 'e' => {
                for _ in 0..count {
                    let motion = if c == 'w'
                        && self.operator == Some('c')
                        && editor
                            .buffer
                            .get(target)
                            .is_some_and(|c| !c.is_whitespace())
                    {
                        'e'
                    } else {
                        c
                    };
                    target = Self::word(editor, target, motion);
                }
            }
            '0' => target = editor.line_start_at(start),
            '$' => {
                target = editor
                    .line_end_at(start)
                    .saturating_sub(1)
                    .max(editor.line_start_at(start))
            }
            'G' => {
                target = if explicit_count {
                    self.line_index(editor, count - 1)
                } else {
                    editor.line_start_at(editor.buffer.len())
                }
            }
            'v' => {
                if self.mode == Mode::Visual {
                    self.mode = Mode::Normal;
                    editor.anchor = None;
                } else {
                    self.mode = Mode::Visual;
                    editor.anchor = Some(start);
                }
                return true;
            }
            'i' | 'a' | 'I' | 'A' | 'o' | 'O' => {
                match c {
                    'a' => editor.cursor = (start + 1).min(editor.line_end_at(start)),
                    'I' => {
                        editor.cursor = editor.line_start_at(start);
                        while editor
                            .buffer
                            .get(editor.cursor)
                            .is_some_and(|c| *c != '\n' && c.is_whitespace())
                        {
                            editor.cursor += 1;
                        }
                    }
                    'A' => editor.cursor = editor.line_end_at(start),
                    'o' | 'O' => {
                        self.insert(editor);
                        editor.cursor = if c == 'o' {
                            editor.line_end_at(start)
                        } else {
                            editor.line_start_at(start)
                        };
                        editor.insert('\n');
                        if c == 'O' {
                            editor.cursor = editor.cursor.saturating_sub(1);
                        }
                    }
                    _ => {}
                }
                self.insert(editor);
                return true;
            }
            'x' => {
                self.operate(
                    editor,
                    'd',
                    start,
                    (start + count).min(editor.line_end_at(start)),
                    false,
                );
                return true;
            }
            'p' => {
                if self.register.is_empty() {
                    return true;
                }
                editor.record(false);
                editor.cursor = if self.linewise {
                    (editor.line_end_at(start) + 1).min(editor.buffer.len())
                } else {
                    (start + 1).min(editor.buffer.len())
                };
                let mut payload = self.register.clone();
                if self.linewise {
                    if !payload.ends_with('\n') {
                        payload.push('\n');
                    }
                    if editor.cursor == editor.buffer.len()
                        && editor.buffer.last().is_some_and(|c| *c != '\n')
                    {
                        payload.pop();
                        payload.insert(0, '\n');
                    }
                }
                for _ in 0..count {
                    for c in payload.chars() {
                        if editor.buffer.len() < crate::EDIT_CAPACITY {
                            editor.buffer.insert(editor.cursor, c);
                            editor.cursor += 1;
                        }
                    }
                }
                editor.cursor = editor.cursor.saturating_sub(1);
                return true;
            }
            'u' => {
                for _ in 0..count {
                    editor.undo();
                }
                return true;
            }
            _ => {
                self.operator = None;
                return true;
            }
        }
        if matches!(c, 'j' | 'k' | 'G')
            && let Some(operator) = self.operator.take()
        {
            self.line_operation(editor, operator, start, target);
            return true;
        }
        let change_word = c == 'w'
            && self.operator == Some('c')
            && editor.buffer.get(start).is_some_and(|c| !c.is_whitespace());
        self.finish_motion(editor, start, target, matches!(c, 'e' | '$') || change_word);
        true
    }

    fn line_operation(&mut self, editor: &mut Editor, operator: char, start: usize, target: usize) {
        let from = editor.line_start_at(start.min(target));
        let to = (editor.line_end_at(start.max(target)) + 1).min(editor.buffer.len());
        self.operate(editor, operator, from, to, true);
    }

    fn take_count(&mut self) -> usize {
        let count = self.count.max(1) * self.operator_count.max(1);
        self.count = 0;
        self.operator_count = 0;
        count.min(9999)
    }

    fn line_index(&self, editor: &Editor, line: usize) -> usize {
        let mut index = 0;
        for _ in 0..line {
            index = (editor.line_end_at(index) + 1).min(editor.buffer.len());
        }
        index
    }

    fn vertical(&self, editor: &mut Editor, delta: i32) {
        let start = editor.line_start_at(editor.cursor);
        let column = editor.cursor - start;
        let next = if delta < 0 {
            if start == 0 {
                return;
            }
            editor.line_start_at(start - 1)
        } else {
            let end = editor.line_end_at(editor.cursor);
            if end == editor.buffer.len() {
                return;
            }
            end + 1
        };
        editor.cursor = (next + column).min(editor.line_end_at(next));
    }

    fn word(editor: &Editor, mut at: usize, motion: char) -> usize {
        let b = &editor.buffer;
        if b.is_empty() {
            return 0;
        }
        at = at.min(b.len() - 1);
        if motion == 'b' {
            at = at.saturating_sub(1);
            while at > 0 && class(b[at]) == 0 {
                at -= 1;
            }
            let kind = class(b[at]);
            while at > 0 && class(b[at - 1]) == kind {
                at -= 1;
            }
        } else if motion == 'w' {
            let kind = class(b[at]);
            while at < b.len() && class(b[at]) == kind {
                at += 1;
            }
            while at < b.len() && class(b[at]) == 0 {
                at += 1;
            }
        } else {
            at = (at + 1).min(b.len() - 1);
            while at < b.len() - 1 && class(b[at]) == 0 {
                at += 1;
            }
            let kind = class(b[at]);
            while at < b.len() - 1 && class(b[at + 1]) == kind {
                at += 1;
            }
        }
        at
    }

    fn find_target(&self, editor: &Editor, motion: char, needle: char, count: usize) -> usize {
        let mut at = editor.cursor;
        for _ in 0..count {
            let next = if matches!(motion, 'f' | 't') {
                ((at + 1)..editor.line_end_at(at)).find(|index| editor.buffer[*index] == needle)
            } else {
                (editor.line_start_at(at)..at)
                    .rev()
                    .find(|index| editor.buffer[*index] == needle)
            };
            let Some(next) = next else {
                return editor.cursor;
            };
            at = next;
        }
        match motion {
            't' => at.saturating_sub(1),
            'T' => (at + 1).min(editor.buffer.len()),
            _ => at,
        }
    }

    fn finish_motion(&mut self, editor: &mut Editor, start: usize, target: usize, inclusive: bool) {
        if let Some(operator) = self.operator.take() {
            let from = start.min(target);
            let to = (start.max(target) + usize::from(inclusive)).min(editor.buffer.len());
            self.operate(editor, operator, from, to, false);
        } else {
            editor.cursor = target.min(editor.buffer.len());
            editor.inserting = false;
        }
    }

    fn operate(
        &mut self,
        editor: &mut Editor,
        operator: char,
        start: usize,
        end: usize,
        linewise: bool,
    ) {
        self.operator = None;
        self.register = editor.buffer[start..end].iter().collect();
        self.linewise = linewise;
        editor.anchor = None;
        self.mode = Mode::Normal;
        if operator != 'y' {
            if operator == 'c' {
                self.insert(editor);
            } else {
                editor.record(false);
            }
            let end = if linewise
                && operator == 'c'
                && end > start
                && editor.buffer.get(end - 1) == Some(&'\n')
            {
                end - 1
            } else {
                end
            };
            editor.buffer.drain(start..end);
        }
        editor.cursor = start.min(editor.buffer.len());
    }
}
