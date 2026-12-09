//! The File and Directory Permissions menu state.
//!
//! Pure state and key logic: the caller renders the rows and sends the command
//! that this module returns. No terminal, network, or file access here, so the
//! rules are testable without a screen.
use super::Pending;
use serde_json::Value;
use spore_protocol::Command;

/// The four lists, in screen order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum List {
    DenyRead,
    DenyWrite,
    AllowExceptions,
    WritableRoots,
}

impl List {
    pub const ALL: [List; 4] = [
        List::DenyRead,
        List::DenyWrite,
        List::AllowExceptions,
        List::WritableRoots,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::DenyRead => "deny_read",
            Self::DenyWrite => "deny_write",
            Self::AllowExceptions => "allow_exceptions",
            Self::WritableRoots => "writable_roots",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::DenyRead => "Blocked paths (deny_read)",
            Self::DenyWrite => "Read-only paths (deny_write)",
            Self::AllowExceptions => "Allowed exceptions (allow_exceptions)",
            Self::WritableRoots => "Extra writable roots (writable_roots)",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|list| *list == self).unwrap_or(0)
    }
}

/// The four wire actions of `permission_edit`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EditAction {
    Add,
    Update,
    Delete,
    Reset,
}

impl EditAction {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "add" => Self::Add,
            "update" => Self::Update,
            "delete" => Self::Delete,
            "reset" => Self::Reset,
            _ => return None,
        })
    }
}

/// A one-line input for add or edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub list: List,
    pub index: Option<usize>,
    pub text: String,
    /// Why the last submit was refused. The input stays open.
    pub error: Option<String>,
}

/// What the screen waits for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Prompt {
    #[default]
    None,
    Input(Input),
    ConfirmDelete {
        list: List,
        index: usize,
        row: String,
    },
    /// A save that widens access, held until the user confirms it.
    ConfirmWiden {
        list: List,
        action: String,
        index: Option<usize>,
        value: String,
    },
}

/// The menu state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub rows: [Vec<String>; 4],
    /// Selected list and row. `row` is clamped to the list length.
    pub list: usize,
    pub row: usize,
    pub prompt: Prompt,
    /// A short notice, such as "saved" or a duplicate refusal.
    pub message: Option<String>,
    /// The file the lists are stored in, for the footer.
    pub file: String,
    /// A warning such as an empty deny list.
    pub warning: Option<String>,
    /// The active backend, so a section that the backend ignores says so.
    pub backend: String,
}

impl State {
    /// Load the state from a `permission_list` result.
    pub fn from_result(value: &Value) -> Self {
        let rows_of = |name: &str| {
            value
                .get(name)
                .and_then(Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        Self {
            rows: [
                rows_of("deny_read"),
                rows_of("deny_write"),
                rows_of("allow_exceptions"),
                rows_of("writable_roots"),
            ],
            list: 0,
            row: 0,
            prompt: Prompt::None,
            message: None,
            file: value
                .get("file")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            warning: value
                .get("notice")
                .and_then(Value::as_str)
                .map(str::to_owned),
            backend: value
                .get("backend")
                .and_then(Value::as_str)
                .unwrap_or("bubblewrap")
                .to_owned(),
        }
    }

    /// Why a section does not apply, or None when it applies.
    pub fn restriction(&self, list: List) -> Option<String> {
        (list == List::WritableRoots && self.backend != "bubblewrap").then(|| {
            format!(
                "the {} backend has no mount; the guard rules still apply, so a write there depends on the approval policy",
                self.backend
            )
        })
    }

    pub fn current_list(&self) -> List {
        List::ALL[self.list.min(List::ALL.len() - 1)]
    }

    pub fn current_rows(&self) -> &[String] {
        &self.rows[self.list]
    }

    pub fn current_row(&self) -> Option<&str> {
        self.current_rows().get(self.row).map(String::as_str)
    }

    /// Rows as `(title, row)` pairs for rendering. An empty list shows a
    /// placeholder so `A` still has a target.
    pub fn display_rows(&self) -> Vec<(String, Option<String>)> {
        let mut rows = Vec::new();
        for list in List::ALL {
            let index = list.index();
            if index != self.list {
                continue;
            }
            rows.push((list.title().to_owned(), None));
            if let Some(reason) = self.restriction(list) {
                rows.push((format!("  not used here: {reason}"), None));
            }
            if self.rows[index].is_empty() {
                rows.push((
                    format!("  (no rows) — press A to add one to {}", list.name()),
                    None,
                ));
            } else {
                for row in &self.rows[index] {
                    rows.push((format!("  {row}"), Some(row.clone())));
                }
            }
        }
        rows
    }

    /// One row shortened to a terminal width, with an ellipsis. The key hint is
    /// rendered separately, so a long path never hides it.
    pub fn truncate_row(text: &str, width: usize) -> String {
        let width = width.max(8);
        if text.chars().count() <= width {
            return text.to_owned();
        }
        let mut out: String = text.chars().take(width - 1).collect();
        out.push('…');
        out
    }

    /// The key hint line for the footer.
    pub fn hints(&self) -> &'static str {
        match self.prompt {
            Prompt::Input(_) => "Enter save · Esc cancel · Tab complete",
            Prompt::ConfirmDelete { .. } => "Enter delete · Esc keep",
            Prompt::ConfirmWiden { .. } => "Enter confirm · Esc keep",
            Prompt::None => {
                "Up/Down move · Tab section · A add · E edit · D delete · R reset · Esc back"
            }
        }
    }

    fn clamp_row(&mut self) {
        let len = self.rows[self.list].len();
        if len == 0 {
            self.row = 0;
        } else if self.row >= len {
            self.row = len - 1;
        }
    }

    /// Move down one row, then to the next section.
    pub fn down(&mut self) {
        if self.row + 1 < self.rows[self.list].len() {
            self.row += 1;
        } else if self.list + 1 < List::ALL.len() {
            self.list += 1;
            self.row = 0;
        }
    }

    /// Move up one row, then to the previous section.
    pub fn up(&mut self) {
        if self.row > 0 {
            self.row -= 1;
        } else if self.list > 0 {
            self.list -= 1;
            self.row = self.rows[self.list].len().saturating_sub(1);
        }
    }

    /// Jump to the next section and keep its header visible.
    pub fn next_section(&mut self) {
        self.list = (self.list + 1) % List::ALL.len();
        self.row = 0;
        self.clamp_row();
    }

    pub fn previous_section(&mut self) {
        self.list = (self.list + List::ALL.len() - 1) % List::ALL.len();
        self.row = 0;
        self.clamp_row();
    }

    pub fn begin_add(&mut self) {
        self.prompt = Prompt::Input(Input {
            list: self.current_list(),
            index: None,
            text: String::new(),
            error: None,
        });
    }

    pub fn begin_edit(&mut self) {
        let Some(row) = self.current_row().map(str::to_owned) else {
            self.message = Some("there is no row to edit; press A to add one".into());
            return;
        };
        self.prompt = Prompt::Input(Input {
            list: self.current_list(),
            index: Some(self.row),
            text: row,
            error: None,
        });
    }

    pub fn begin_delete(&mut self) {
        let Some(row) = self.current_row().map(str::to_owned) else {
            self.message = Some("there is no row to delete".into());
            return;
        };
        self.prompt = Prompt::ConfirmDelete {
            list: self.current_list(),
            index: self.row,
            row,
        };
    }

    /// Type one character into the open input.
    pub fn type_char(&mut self, c: char) {
        if let Prompt::Input(input) = &mut self.prompt {
            input.text.push(c);
            input.error = None;
        }
    }

    pub fn backspace(&mut self) {
        if let Prompt::Input(input) = &mut self.prompt {
            input.text.pop();
            input.error = None;
        }
    }

    /// True when this change widens access: a new writable root, or the removal
    /// of a blocked row.
    pub fn widens_access(list: List, action: &str) -> bool {
        matches!(
            (list, action),
            (List::WritableRoots, "add" | "update") | (List::DenyRead, "delete")
        )
    }

    /// Apply a completed input locally. Returns the command to save it.
    pub fn submit_input(&mut self) -> Option<Command> {
        let Prompt::Input(input) = self.prompt.clone() else {
            return None;
        };
        let text = input.text.trim().to_owned();
        if text.is_empty() {
            self.set_input_error("the row is empty; type a path or pattern", input);
            return None;
        }
        let rows = &self.rows[input.list.index()];
        let duplicate = rows
            .iter()
            .enumerate()
            .any(|(position, row)| row == &text && Some(position) != input.index);
        if duplicate {
            self.set_input_error("duplicate row: it already exists in this list", input);
            return None;
        }
        let (action, index) = match input.index {
            Some(index) => ("update", Some(index)),
            None => ("add", None),
        };
        self.prompt = Prompt::None;
        if Self::widens_access(input.list, action) {
            self.prompt = Prompt::ConfirmWiden {
                list: input.list,
                action: action.into(),
                index,
                value: text,
            };
            return None;
        }
        Some(Command::PermissionEdit {
            list: input.list.name().into(),
            action: action.into(),
            index,
            value: Some(text),
        })
    }

    fn set_input_error(&mut self, reason: &str, mut input: Input) {
        input.error = Some(reason.into());
        self.prompt = Prompt::Input(input);
    }

    /// Confirm the pending delete and return the command.
    pub fn confirm_delete(&mut self) -> Option<Command> {
        let Prompt::ConfirmDelete { list, index, row } = self.prompt.clone() else {
            return None;
        };
        self.prompt = Prompt::None;
        if Self::widens_access(list, "delete") {
            self.prompt = Prompt::ConfirmWiden {
                list,
                action: "delete".into(),
                index: Some(index),
                value: row,
            };
            return None;
        }
        self.message = Some(format!("deleting {row}"));
        Some(Command::PermissionEdit {
            list: list.name().into(),
            action: "delete".into(),
            index: Some(index),
            value: None,
        })
    }

    /// Confirm the pending widening save and return the command.
    pub fn confirm_widen(&mut self) -> Option<Command> {
        let Prompt::ConfirmWiden {
            list,
            action,
            index,
            value,
        } = self.prompt.clone()
        else {
            return None;
        };
        self.prompt = Prompt::None;
        self.message = Some(format!("saved: {value}"));
        Some(Command::PermissionEdit {
            list: list.name().into(),
            action,
            index,
            value: (!value.is_empty()).then_some(value),
        })
    }

    pub fn cancel_prompt(&mut self) {
        self.prompt = Prompt::None;
        self.message = None;
    }

    /// Complete the typed path with the one existing directory that matches its
    /// prefix. Returns true when the text changed.
    pub fn complete_path(&mut self) -> bool {
        let Prompt::Input(input) = &mut self.prompt else {
            return false;
        };
        let text = input.text.clone();
        let (directory, prefix) = match text.rfind('/') {
            Some(index) => (
                std::path::PathBuf::from(&text[..=index]),
                text[index + 1..].to_owned(),
            ),
            None => (std::path::PathBuf::from("."), text.clone()),
        };
        let Ok(entries) = std::fs::read_dir(&directory) else {
            return false;
        };
        let mut matches: Vec<String> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.starts_with(&prefix))
            .collect();
        if matches.len() != 1 {
            return false;
        }
        let name = matches.pop().expect("one match");
        input.text = format!("{}{name}/", &text[..text.len() - prefix.len()]);
        input.error = None;
        true
    }

    /// Reset every list to the built-in defaults.
    pub fn reset(&mut self) -> Command {
        Command::PermissionEdit {
            list: "deny_read".into(),
            action: "reset".into(),
            index: None,
            value: None,
        }
    }

    /// Apply a saved result without losing the selection.
    pub fn apply_result(&mut self, value: &Value) {
        let file = self.file.clone();
        let mut next = State::from_result(value);
        next.file = if next.file.is_empty() {
            file
        } else {
            next.file
        };
        next.list = self.list;
        next.row = self.row;
        next.clamp_row();
        next.message = self.message.take();
        *self = next;
    }

    /// Move the menu selection to a display index that the picker moved to.
    /// A heading index keeps the previous row, so the cursor never rests on a
    /// heading.
    pub fn select_display_index(&mut self, index: usize) {
        let mut cursor = 0;
        for list in List::ALL {
            let list_index = list.index();
            cursor += 1; // heading
            let rows = self.rows[list_index].len().max(1);
            if index >= cursor && index < cursor + rows {
                self.list = list_index;
                self.row = (index - cursor).min(self.rows[list_index].len().saturating_sub(1));
                return;
            }
            cursor += rows;
        }
    }

    /// The display index of the selected row, headings included, so the picker
    /// cursor lands on the row the menu calls selected.
    pub fn selected_display_index(&self) -> usize {
        let mut index = 1; // the section heading
        for list in List::ALL {
            if list.index() == self.list {
                return index
                    + self
                        .row
                        .min(self.rows[list.index()].len().saturating_sub(1));
            }
            index += 1 + self.rows[list.index()].len().max(1);
        }
        0
    }

    /// The pending marker for the save command.
    pub fn pending(&self) -> Pending {
        Pending::Permissions
    }
}
