//! Inline question input is separate from drafts, commands, and permission grants.
use crate::{
    sanitize,
    theme::{ColorMode, Theme, Token},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    text::Line,
    widgets::{Block, Paragraph, Wrap},
};
use spore_protocol::{Command, Question, QuestionAnswer};

pub struct Form {
    pub question: Question,
    selected: usize,
    choices: Vec<usize>,
    custom: String,
    editing: bool,
    pending: bool,
    scroll: u16,
}
impl Form {
    pub fn new(question: Question) -> Result<Self, spore_protocol::ProtocolError> {
        question.validate()?;
        Ok(Self {
            question,
            selected: 0,
            choices: vec![],
            custom: String::new(),
            editing: false,
            pending: false,
            scroll: 0,
        })
    }
    pub fn is_pending(&self) -> bool {
        self.pending
    }
    pub fn is_editing(&self) -> bool {
        self.editing
    }
    /// Virtual row after the last option. It is a selection target but never a
    /// normal option index in an answer.
    fn custom_index(&self) -> usize {
        self.question.options.len()
    }
    fn custom_selected(&self) -> bool {
        self.question.allow_custom && self.selected == self.custom_index()
    }
    fn last_selection(&self) -> usize {
        self.question
            .options
            .len()
            .saturating_add(usize::from(self.question.allow_custom))
            .saturating_sub(1)
    }
    fn answer(&mut self, cancel: bool) -> Option<Command> {
        let options = self.question.options.len();
        let selections = if cancel || self.editing {
            vec![]
        } else if self.question.multiple {
            self.choices
                .iter()
                .copied()
                .filter(|index| *index < options)
                .collect()
        } else if self.selected < options {
            vec![self.selected]
        } else {
            vec![]
        };
        let custom = (!cancel && self.editing && !self.custom.trim().is_empty())
            .then(|| self.custom.clone());
        if !cancel && selections.is_empty() && custom.is_none() {
            return None;
        }
        self.pending = true;
        Some(Command::AnswerQuestion(QuestionAnswer {
            question_id: self.question.id.clone(),
            session: self.question.session_id.clone(),
            selections,
            custom,
            cancel,
        }))
    }
    pub fn paste(&mut self, text: &str) {
        if !self.editing || self.pending {
            return;
        }
        for character in text.chars().filter(|character| !character.is_control()) {
            if self.custom.len() + character.len_utf8() > 2000 {
                break;
            }
            self.custom.push(character);
        }
    }
    fn is_word(character: char) -> bool {
        character.is_alphanumeric() || character == '_'
    }
    /// Delete the word before the end of the custom answer, including trailing
    /// non-word characters, matching the composer's word boundaries.
    fn kill_word_left(&mut self) {
        let characters: Vec<char> = self.custom.chars().collect();
        let mut index = characters.len();
        while index > 0 && !Self::is_word(characters[index - 1]) {
            index -= 1;
        }
        while index > 0 && Self::is_word(characters[index - 1]) {
            index -= 1;
        }
        self.custom = characters[..index].iter().collect();
    }
    pub fn key(&mut self, key: KeyEvent) -> Option<Command> {
        if self.pending {
            return None;
        }
        if let Some(command) = self.command_key(&key) {
            return command;
        }
        if self.editing {
            self.edit_key(key.code, key.modifiers);
            return None;
        }
        self.navigate_key(key.code, key.modifiers);
        None
    }
    /// Handle the keys that leave the form or finish it. The outer `Option`
    /// reports that the key was consumed.
    fn command_key(&mut self, key: &KeyEvent) -> Option<Option<Command>> {
        if key.code == KeyCode::Esc {
            if self.editing {
                self.editing = false;
                return Some(None);
            }
            return Some(self.answer(true));
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Some(self.answer(true));
        }
        if key.code != KeyCode::Enter {
            return None;
        }
        if !self.editing && self.custom_selected() {
            self.editing = true;
            return Some(None);
        }
        Some(self.answer(false))
    }
    /// Handle one key while the custom answer is being typed.
    fn edit_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        match code {
            KeyCode::Up => {
                self.editing = false;
                self.selected = self.selected.saturating_sub(1);
            }
            KeyCode::Down => {
                self.editing = false;
                self.selected = self.selected.saturating_add(1).min(self.last_selection());
            }
            KeyCode::Backspace
                if modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.kill_word_left();
            }
            KeyCode::Char('w') | KeyCode::Char('W')
                if modifiers.contains(KeyModifiers::CONTROL)
                    && !modifiers.contains(KeyModifiers::ALT) =>
            {
                self.kill_word_left();
            }
            KeyCode::Backspace => {
                self.custom.pop();
            }
            KeyCode::Tab => self.editing = false,
            KeyCode::Char(character)
                if !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && !character.is_control()
                    && self.custom.len() + character.len_utf8() <= 2000 =>
            {
                self.custom.push(character)
            }
            _ => {}
        }
    }
    /// Handle one key while the form shows its choices.
    fn navigate_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        match code {
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(2),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(2),
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => {
                self.selected = self.selected.saturating_add(1).min(self.last_selection())
            }
            KeyCode::Char(character)
                if self.custom_selected()
                    && !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && !character.is_control()
                    && self.custom.len() + character.len_utf8() <= 2000 =>
            {
                self.editing = true;
                self.custom.push(character);
            }
            KeyCode::Char(' ') if self.question.multiple => self.toggle_choice(),
            KeyCode::Tab if self.question.allow_custom => self.editing = true,
            _ => {}
        }
    }
    /// Add or remove the selected choice of a multiple-choice question.
    fn toggle_choice(&mut self) {
        if self.choices.contains(&self.selected) {
            self.choices.retain(|index| *index != self.selected);
        } else {
            self.choices.push(self.selected);
        }
    }
    /// Map a terminal cell to an option or the custom row using the same layout
    /// as [`draw`]. Returns whether the selection or editing state changed.
    pub fn click(&mut self, column: u16, row: u16, area: Rect) -> bool {
        if !inside_question_body(area, column, row) {
            return false;
        }
        let body_height = area.height - 1;
        let question_height = body_height.min(2);
        if body_height <= question_height {
            return false;
        }
        let options_y = area.y.saturating_add(1).saturating_add(question_height);
        let options_height = body_height - question_height;
        if row < options_y || row >= options_y.saturating_add(options_height) {
            return false;
        }
        let width = area.width.saturating_sub(2) as usize;
        let scroll = self.options_scroll(options_height as usize, width);
        let line = scroll.saturating_add(usize::from(row - options_y));
        if self.select_option(line) {
            return true;
        }
        self.select_custom(line, width)
    }

    fn select_option(&mut self, line: usize) -> bool {
        if line >= self.question.options.len() {
            return false;
        }
        let mut changed = self.selected != line || self.editing;
        self.selected = line;
        self.editing = false;
        if self.question.multiple {
            if self.choices.contains(&line) {
                self.choices.retain(|index| *index != line);
            } else {
                self.choices.push(line);
            }
            changed = true;
        }
        changed
    }

    fn select_custom(&mut self, line: usize, width: usize) -> bool {
        if !self.question.allow_custom {
            return false;
        }
        if line >= self.options_rows(width) {
            return false;
        }
        let custom = self.question.options.len();
        let changed = self.selected != custom || !self.editing;
        self.selected = custom;
        self.editing = true;
        changed
    }

    /// Columns the `Custom:` prefix takes before the answer text. The marker and
    /// the checkbox are always one column wide, so this does not depend on the
    /// selection or on the theme glyph.
    const CUSTOM_PREFIX_WIDTH: usize = 14;

    /// The active entry as an option index or the custom row.
    fn active_entry(&self) -> usize {
        if self.editing {
            self.custom_index()
        } else {
            self.selected
        }
    }

    /// The custom answer wrapped to the columns left of the `Custom:` prefix so
    /// a long answer stays readable instead of running off the right edge. The
    /// cursor column is reserved while editing. Callers add the prefix and the
    /// continuation indent.
    fn custom_rows(&self, width: usize) -> Vec<String> {
        let indent = Self::CUSTOM_PREFIX_WIDTH.min(width.saturating_sub(1));
        let body = width
            .saturating_sub(indent)
            .saturating_sub(usize::from(self.editing))
            .max(1);
        crate::components::wrap_lines(&sanitize(&self.custom), body)
    }

    /// Rows the options list occupies, counting every option as one row and the
    /// custom answer as the rows it wraps to.
    fn options_rows(&self, width: usize) -> usize {
        let custom = if self.question.allow_custom {
            self.custom_rows(width).len()
        } else {
            0
        };
        self.question.options.len().saturating_add(custom)
    }

    /// Visual row of the last row of the active entry.
    fn active_end_row(&self, width: usize) -> usize {
        if self.question.allow_custom && self.active_entry() == self.custom_index() {
            self.options_rows(width).saturating_sub(1)
        } else {
            self.active_entry()
        }
    }

    /// First displayed row of the options list at `height` visible rows.
    fn options_scroll(&self, height: usize, width: usize) -> usize {
        self.active_end_row(width)
            .saturating_sub(height.saturating_sub(1))
    }
}

pub fn draw(frame: &mut Frame, form: &Form, theme: Theme, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    frame.render_widget(Block::default().style(theme.surface()), area);
    let rail = if theme.ascii || theme.mode == ColorMode::None {
        "|"
    } else {
        "█"
    };
    frame.render_widget(
        Paragraph::new(
            (0..area.height)
                .map(|_| rail)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .style(theme.style(Token::Cyan)),
        Rect { width: 1, ..area },
    );
    if area.width <= 2 {
        return;
    }
    let content = Rect {
        x: area.x.saturating_add(2),
        width: area.width.saturating_sub(2),
        ..area
    };
    frame.render_widget(
        Paragraph::new("QUESTION · not a permission grant").style(theme.style(Token::Muted)),
        Rect {
            height: 1,
            ..content
        },
    );
    if content.height <= 1 {
        return;
    }
    let body = Rect {
        y: content.y.saturating_add(1),
        height: content.height - 1,
        ..content
    };
    let question_height = body.height.min(2);
    frame.render_widget(
        Paragraph::new(sanitize(&form.question.text))
            .wrap(Wrap { trim: false })
            .scroll((form.scroll, 0))
            .style(theme.surface()),
        Rect {
            height: question_height,
            ..body
        },
    );
    if body.height <= question_height {
        return;
    }
    let options_area = Rect {
        y: body.y.saturating_add(question_height),
        height: body.height - question_height,
        ..body
    };
    let mut lines = option_lines(form, theme);
    if form.question.allow_custom {
        lines.extend(custom_lines(form, theme, options_area.width as usize));
    }
    let scroll = form.options_scroll(options_area.height as usize, options_area.width as usize);
    frame.render_widget(
        Paragraph::new(lines)
            .scroll((scroll.min(u16::MAX as usize) as u16, 0))
            .style(theme.surface()),
        options_area,
    );
}

fn option_lines(form: &Form, theme: Theme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (index, option) in form.question.options.iter().enumerate() {
        let selected = index == form.selected && !form.editing;
        let checked = form.choices.contains(&index) || selected && !form.question.multiple;
        lines.push(Line::styled(
            format!(
                "{} [{}] {}",
                if selected { theme.marker() } else { " " },
                if checked { "x" } else { " " },
                sanitize(option)
            ),
            if selected {
                theme.selected()
            } else {
                theme.style(Token::Text)
            },
        ));
    }
    lines
}

fn decorate_custom_rows(form: &Form, rows: &mut [String], marker: &str) {
    let last = rows.len().saturating_sub(1);
    let marker_box = if form.editing { 'x' } else { ' ' };
    for (index, row) in rows.iter_mut().enumerate() {
        if index == 0 {
            *row = format!("{marker} [{marker_box}] Custom: {row}");
        } else {
            *row = format!("{}{row}", " ".repeat(Form::CUSTOM_PREFIX_WIDTH));
        }
        if form.editing && index == last {
            row.push('_');
        }
    }
}

/// The free-text answer row, wrapped to `width` while it holds text.
fn custom_lines(form: &Form, theme: Theme, width: usize) -> Vec<Line<'static>> {
    let selected = form.editing || form.selected == form.question.options.len();
    let style = if selected {
        theme.selected()
    } else {
        theme.style(Token::Text)
    };
    let marker = if selected { theme.marker() } else { " " };
    if !form.editing && form.custom.is_empty() {
        let text = if selected {
            format!("{marker} [ ] Type your own answer (Enter)")
        } else {
            "  [ ] Type your own answer".to_string()
        };
        return vec![Line::styled(text, style)];
    }
    let mut rows = form.custom_rows(width);
    decorate_custom_rows(form, &mut rows, marker);
    rows.into_iter()
        .map(|row| Line::styled(row, style))
        .collect()
}

/// Reject cells outside the clickable question body.
fn inside_question_body(area: Rect, column: u16, row: u16) -> bool {
    if area.width <= 2 || area.height <= 1 {
        return false;
    }
    if column < area.x.saturating_add(2) || column >= area.right() {
        return false;
    }
    row > area.y && row < area.bottom()
}
