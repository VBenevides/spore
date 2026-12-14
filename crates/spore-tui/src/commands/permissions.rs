//! The File Permissions menu state.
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

    /// Short name for the tab bar.
    pub fn tab(self) -> &'static str {
        match self {
            Self::DenyRead => "Blocked",
            Self::DenyWrite => "Read-only",
            Self::AllowExceptions => "Exceptions",
            Self::WritableRoots => "Writable",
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
    /// Server-owned conflict evidence, using the host's path semantics.
    pub conflicts: Vec<Value>,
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
            conflicts: value
                .get("conflicts")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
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

    /// A conflicting row and whether its rule wins the overlap.
    pub fn conflict(&self, list: List, index: usize) -> Option<(bool, &str)> {
        self.conflict_detail(list, index, false)
    }

    fn conflict_detail(
        &self,
        list: List,
        index: usize,
        blocking_only: bool,
    ) -> Option<(bool, &str)> {
        // Show a blocking overlap before informational restrictions. Within
        // each kind, show a loss before a win.
        for kind in ["blocking", "partial", "possible"] {
            if blocking_only && kind != "blocking" {
                continue;
            }
            for winner in [false, true] {
                let prefix = if winner { "winner" } else { "shadowed" };
                if let Some(conflict) = self.conflicts.iter().find(|conflict| {
                    conflict["kind"].as_str().unwrap_or("blocking") == kind
                        && conflict[format!("{prefix}_list")] == list.name()
                        && conflict[format!("{prefix}_index")].as_u64() == Some(index as u64)
                }) {
                    return Some((
                        winner,
                        conflict["message"]
                            .as_str()
                            .unwrap_or("conflicting access rules"),
                    ));
                }
            }
        }
        None
    }

    pub fn has_conflict(&self, list: List) -> bool {
        (0..self.rows[list.index()].len())
            .any(|index| self.conflict_detail(list, index, true).is_some())
    }

    /// Blocking conflict for one picker row, including the restriction heading.
    /// Partial and possible overlaps remain visible as text without error colors.
    pub fn display_conflict(&self, index: usize) -> Option<(bool, &str)> {
        let offset = usize::from(self.restriction(self.current_list()).is_some());
        self.conflict_detail(self.current_list(), index.checked_sub(offset)?, true)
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

    /// Index of the open list, for the tab bar.
    pub fn list_index(&self) -> usize {
        self.list
    }

    /// True while an input or confirmation owns the keys, so the tab bar is
    /// not the focus of the menu.
    pub fn prompt_open(&self) -> bool {
        !matches!(self.prompt, Prompt::None)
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

    /// The tab bar, drawn as the first line of the menu. Each tab is separated
    /// by a bar so the names stay readable, and the active tab is marked.
    pub fn tab_line(&self) -> String {
        let mut line = String::new();
        for list in List::ALL {
            if !line.is_empty() {
                line.push_str(" │ ");
            }
            if list.index() == self.list {
                line.push_str(&format!("[{}]", list.tab()));
            } else {
                line.push_str(&format!(" {} ", list.tab()));
            }
        }
        line
    }

    /// The tab under a click column of the tab bar, if any.
    pub fn tab_at_column(&self, column: usize) -> Option<List> {
        let line = self.tab_line();
        let mut start = 0;
        for list in List::ALL {
            let label = if list.index() == self.list {
                format!("[{}]", list.tab())
            } else {
                format!(" {} ", list.tab())
            };
            let end = start + label.chars().count();
            if column >= start && column < end {
                return Some(list);
            }
            start = end + " │ ".chars().count();
            let _ = &line;
        }
        None
    }

    /// Switch to one tab by index.
    pub fn set_tab(&mut self, list: List) {
        self.list = list.index();
        self.row = 0;
        self.clamp_row();
    }

    /// Rows as `(title, row)` pairs for rendering. An empty list shows a
    /// placeholder so `A` still has a target.
    pub fn display_rows(&self) -> Vec<(String, Option<String>)> {
        let mut rows = Vec::new();
        let list = self.current_list();
        let index = list.index();
        if let Some(reason) = self.restriction(list) {
            rows.push((format!("  not used here: {reason}"), None));
        }
        if self.rows[index].is_empty() {
            rows.push((
                format!("  (no rows) — press A to add one to {}", list.name()),
                None,
            ));
        } else {
            for (position, row) in self.rows[index].iter().enumerate() {
                let label = match self.conflict(list, position) {
                    Some((_, message)) => format!("  {row} — {message}"),
                    None => format!("  {row}"),
                };
                rows.push((label, Some(row.clone())));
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
                "Tab/Shift+Tab switch list · click a tab · Up/Down move · A add · E edit · D delete · R reset · Esc back"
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

    /// Move down one row and stop at the last row of the tab. The arrow keys
    /// never change the tab, so a list boundary is visible.
    pub fn down(&mut self) {
        let len = self.rows[self.list].len();
        if len > 0 && self.row + 1 < len {
            self.row += 1;
        }
    }

    /// Move up one row and stop at the first row of the tab.
    pub fn up(&mut self) {
        self.row = self.row.saturating_sub(1);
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
            (List::WritableRoots, "add" | "update") | (List::DenyRead | List::DenyWrite, "delete")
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
        let offset = usize::from(self.restriction(self.current_list()).is_some());
        if index < offset {
            return;
        }
        let len = self.rows[self.list].len();
        if len > 0 {
            self.row = (index - offset).min(len - 1);
        }
    }

    /// The display index of the selected row. The tab bar has a fixed line of
    /// its own, so the list starts at zero.
    pub fn selected_display_index(&self) -> usize {
        let offset = usize::from(self.restriction(self.current_list()).is_some());
        offset + self.row.min(self.rows[self.list].len().saturating_sub(1))
    }

    /// The pending marker for the save command.
    pub fn pending(&self) -> Pending {
        Pending::Permissions
    }
}
