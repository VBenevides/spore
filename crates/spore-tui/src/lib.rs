use serde_json::Value;

pub mod activity;
pub mod attachment_graphics;
pub mod attachment_preview;
mod background;
pub mod client;
pub mod clipboard;
mod command_output;
pub mod commands;
pub mod completion;
pub mod components;
mod composer_layout;
pub mod connection;
pub mod draft_writer;
pub mod execs;
pub mod footer;
pub mod frame_timing;
pub mod graphics;
pub mod greeting;
pub mod header;
pub mod help;
pub mod links;
pub mod navigation;
pub mod pages;
mod pending_preview;
pub mod persistence;
pub mod profiling;
pub mod proxy_panel;
pub mod question;

pub use persistence::persistable_composer;
pub mod redraw;
pub mod sections;
pub mod settings;
pub mod spinner;
pub mod task_panel;
pub mod terminal_events;
pub mod theme;
pub mod ui;
pub mod usage_panel;
mod viewport;
pub mod vim;

pub use viewport::Wraps as TranscriptWraps;
pub use viewport::content_buffer as transcript_content_buffer;

pub use client::state::{ClientState, QueuedPrompt};

/// Choices of the tool approval prompt, in display order. The index is the
/// cursor position and maps to `(allow, remember)` through
/// [`approval_decision`].
pub const APPROVAL_CHOICES: [&str; 3] = ["Allow once", "Allow and remember", "Deny"];

/// Maps an approval cursor position to the `allow` and `remember` flags of
/// `ApproveTool`. A position outside the list denies, so a stale cursor is safe.
pub const fn approval_decision(index: usize) -> (bool, bool) {
    match index {
        0 => (true, false),
        1 => (true, true),
        _ => (false, false),
    }
}

/// Split a stored user message into host-injected skill envelopes and the
/// remaining prompt. Envelopes are display-only and never render their tags.
fn valid_skill_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 64 {
        return false;
    }
    name.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Read the envelope body up to `</skill>` and report whether it closed.
fn scan_envelope<'a>(lines: &mut std::str::Lines<'a>) -> (bool, Vec<&'a str>) {
    let mut body = Vec::new();
    for body_line in lines.by_ref() {
        if body_line.trim() == "</skill>" {
            return (true, body);
        }
        body.push(body_line);
    }
    (false, body)
}

fn skill_envelopes(text: &str) -> (Vec<(String, String)>, String) {
    let mut skills = Vec::new();
    let mut remainder = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        let name = envelope_attribute(trimmed, "name");
        if trimmed.starts_with("<skill ") && name.as_deref().is_some_and(valid_skill_name) {
            let name = name.expect("skill name");
            let (closed, body) = scan_envelope(&mut lines);
            let joined = body.join("\n");
            let body_text = joined.trim_matches('\n');
            if closed && body_text.chars().count() <= 16_000 {
                skills.push((name, body_text.to_owned()));
                continue;
            }
            remainder.push(line);
            remainder.extend(body);
            break;
        }
        remainder.push(line);
    }
    (skills, remainder.join("\n").trim().to_owned())
}

fn envelope_attribute(line: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=\"");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(
        rest[..end]
            .replace("&quot;", "\"")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&")
            .replace("&#39;", "'"),
    )
}

pub fn sanitize(text: &str) -> String {
    text.chars()
        .filter(|c| {
            (!c.is_control() || *c == '\n' || *c == '\t')
                && !matches!(
                    c,
                    '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
        .collect()
}

/// Keep raw arguments, reasons, and operations out of durable notices. They
/// can contain credentials or file bodies. Only recognized risk labels remain.
fn approval_context(request: &spore_protocol::ApprovalRequest) -> String {
    match request.risk.as_deref() {
        Some(risk @ ("low" | "medium" | "high")) => format!(" (risk: {risk})"),
        _ => String::new(),
    }
}

const MAX_SKILLS: usize = 128;
const MAX_SKILL_NAME: usize = 64;
const MAX_SKILL_DESCRIPTION: usize = 256;
/// Longest retained command acknowledgement. Reports are summarized in the
/// single-line status strip instead of entering the conversation.
const MAX_COMMAND_NOTE_CHARS: usize = 512;
/// In-flight tool ids remembered so a `resources` result can be distinguished
/// from another tool that happens to return the same JSON shape.
const MAX_TRACKED_TOOLS: usize = 128;
/// The resources tool refuses encoded output above this size, so a larger
/// ToolFinished payload cannot be a verified skill load.
const MAX_SKILL_OUTPUT_BYTES: usize = 24_000;
/// Largest verified skill body accepted into a conversation section.
const MAX_SKILL_TEXT_CHARS: usize = 16_000;

/// Parse the harness skill metadata. Paths and skill text are never read:
/// only a sanitized display name, description, and invocation flag survive.
fn parse_skills(snapshot: &Value) -> Vec<completion::SkillSpec> {
    snapshot["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|skill| {
            let raw_name = skill["name"].as_str()?;
            if raw_name.chars().any(char::is_control) {
                return None;
            }
            let name = sanitize(raw_name);
            let name = name.trim();
            if name.is_empty()
                || name.chars().count() > MAX_SKILL_NAME
                || name
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace() || c == '/')
            {
                return None;
            }
            let description: String = sanitize(skill["description"].as_str().unwrap_or_default())
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            if description.chars().count() > MAX_SKILL_DESCRIPTION {
                return None;
            }
            Some(completion::SkillSpec {
                name: name.to_owned(),
                description,
                model_invocable: skill["model_invocable"].as_bool().unwrap_or(false),
            })
        })
        .take(MAX_SKILLS)
        .collect()
}

/// Recognize a verified `resources` skill load without retaining its metadata.
/// Only `kind`, `name`, and `text` survive; hash, frontmatter, and authority are
/// deliberately dropped. Malformed, oversized, or differently-kind output is
/// not a skill load and stays a normal tool result.
fn loaded_skill(output: &str) -> Option<(String, String)> {
    if output.is_empty() || output.len() > MAX_SKILL_OUTPUT_BYTES {
        return None;
    }
    let value: Value = serde_json::from_str(output).ok()?;
    let object = value.as_object()?;
    if object.get("kind")?.as_str()? != "skill" {
        return None;
    }
    let name: String = object
        .get("name")?
        .as_str()?
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_SKILL_NAME {
        return None;
    }
    let raw_text = object.get("text")?.as_str()?;
    if raw_text.is_empty() || raw_text.chars().count() > MAX_SKILL_TEXT_CHARS {
        return None;
    }
    if let Some(invocation) = object.get("invocation")
        && !matches!(invocation.as_str(), Some("model" | "manual"))
    {
        return None;
    }
    let text = sanitize(raw_text);
    if text.is_empty() {
        return None;
    }
    Some((name.to_owned(), text))
}

const EDIT_CAPACITY: usize = 65536;
const UNDO_LIMIT: usize = 64;

#[derive(Clone)]
struct Snapshot {
    buffer: Vec<char>,
    cursor: usize,
}

/// Single-line or multi-line composer plus bounded undo history and a kill
/// buffer. All indices are character based, so every operation is UTF-8 safe.
///
/// Word boundaries are shared by movement and deletion: a word character is an
/// alphanumeric `char` (Unicode aware) or `_`. Whitespace and punctuation are
/// separators; runs of separators are skipped as one boundary.
#[derive(Default)]
pub struct Editor {
    buffer: Vec<char>,
    cursor: usize,
    revision: u64,
    buffer_revision: u64,
    composer_cache: std::cell::RefCell<crate::composer_layout::Cache>,
    /// Fixed end of a shift-extended selection. The caret is the moving end.
    anchor: Option<usize>,
    history: Vec<String>,
    selected: Option<usize>,
    draft: String,
    /// Paste payloads that belong to the stashed draft.
    draft_pastes: Vec<(String, String)>,
    kill: String,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    inserting: bool,
    /// Long pasted texts. The buffer holds a short marker for each one, and
    /// `expanded_text` puts the full text back.
    pastes: Vec<(String, String)>,
}
/// A paste longer than this many characters shows as a marker.
const PASTE_MARKER_MIN_CHARS: usize = 1000;

/// The marker text for a pasted text: its word count and its line count.
fn paste_marker(text: &str) -> String {
    format!(
        "[Pasted text - {} words - {} lines]",
        text.split_whitespace().count(),
        text.lines().count()
    )
}

/// Normalize CRLF and lone CR line breaks to LF. Bracketed paste may deliver
/// either convention, and a later control-character filter drops a bare `\r`.
pub fn normalize_newlines(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_owned();
    }
    text.replace("\r\n", "\n").replace('\r', "\n")
}

impl Editor {
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub(crate) fn buffer_revision(&self) -> u64 {
        self.buffer_revision
    }
    pub(crate) fn note_buffer_change(&mut self) {
        self.buffer_revision = self.buffer_revision.wrapping_add(1);
    }
    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        *self.composer_cache.get_mut() = crate::composer_layout::Cache::default();
    }
    pub fn text(&self) -> String {
        self.buffer.iter().collect()
    }
    /// Replace a completion token without losing payloads behind paste markers.
    pub(crate) fn replace_range(&mut self, start: usize, end: usize, text: &str) -> usize {
        let start = start.min(self.buffer.len());
        let end = end.max(start).min(self.buffer.len());
        let available = EDIT_CAPACITY.saturating_sub(self.buffer.len() - (end - start));
        let inserted: Vec<char> = text.chars().take(available).collect();
        let count = inserted.len();
        self.record(false);
        self.buffer.splice(start..end, inserted);
        self.note_buffer_change();
        self.cursor = start + count;
        self.anchor = None;
        self.selected = None;
        count
    }

    /// The text with every paste marker replaced by the full pasted text.
    pub fn expanded_text(&self) -> String {
        let text = self.text();
        if self.pastes.is_empty() {
            return text;
        }
        let mut used = vec![false; self.pastes.len()];
        let mut out = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(start) = rest.find('[') {
            out.push_str(&rest[..start]);
            rest = &rest[start..];
            let found =
                self.pastes.iter().enumerate().find(|(index, (marker, _))| {
                    !used[*index] && rest.starts_with(marker.as_str())
                });
            match found {
                Some((index, (marker, full))) => {
                    used[index] = true;
                    out.push_str(full);
                    rest = &rest[marker.len()..];
                }
                None => {
                    out.push('[');
                    rest = &rest[1..];
                }
            }
        }
        out.push_str(rest);
        out
    }
    /// Insert pasted text. Every line-break convention becomes `\n`, because a
    /// terminal or clipboard may deliver `\r` and the control filter would
    /// otherwise swallow it and join the lines. A long text shows as a marker
    /// with its word and line counts, so it never reaches the input limit.
    pub fn insert_paste(&mut self, text: &str) {
        let text = normalize_newlines(text);
        let characters = text.chars().count();
        if self.has_selection() {
            self.record(false);
            self.drop_selection();
            // The paste continues the undo step the deletion started.
            self.inserting = true;
        }
        if characters <= PASTE_MARKER_MIN_CHARS && self.buffer.len() + characters <= EDIT_CAPACITY {
            for character in text.chars() {
                self.insert(character);
            }
            return;
        }
        let marker = paste_marker(&text);
        self.changed();
        self.pastes.push((marker.clone(), text));
        for character in marker.chars() {
            self.insert(character);
        }
    }
    pub fn before_cursor(&self) -> String {
        self.buffer[..self.cursor].iter().collect()
    }
    pub fn multiline(&self) -> bool {
        self.buffer.contains(&'\n')
    }
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            buffer: self.buffer.clone(),
            cursor: self.cursor,
        }
    }
    fn restore(&mut self, snapshot: Snapshot) {
        self.changed();
        self.buffer = snapshot.buffer;
        self.note_buffer_change();
        self.cursor = snapshot.cursor.min(self.buffer.len());
        self.selected = None;
        self.anchor = None;
        self.inserting = false;
    }
    /// Record the state before a mutation. Plain inserts are coalesced into one
    /// undo step until another kind of edit interrupts them.
    fn record(&mut self, coalesce: bool) {
        self.changed();
        if coalesce && self.inserting {
            return;
        }
        self.undo.push(self.snapshot());
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.inserting = coalesce;
    }
    fn reset_edit_history(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.inserting = false;
    }
    fn line_start_at(&self, index: usize) -> usize {
        self.buffer[..index]
            .iter()
            .rposition(|character| *character == '\n')
            .map_or(0, |newline| newline + 1)
    }
    fn line_end_at(&self, index: usize) -> usize {
        self.buffer[index..]
            .iter()
            .position(|character| *character == '\n')
            .map_or(self.buffer.len(), |newline| index + newline)
    }
    pub fn insert(&mut self, c: char) {
        let replacing = self.has_selection();
        if !replacing && self.buffer.len() >= EDIT_CAPACITY {
            return;
        }
        if replacing {
            self.record(false);
            self.drop_selection();
            // Typing over a selection is one undo step.
            self.inserting = true;
        } else {
            self.record(true);
        }
        if self.buffer.len() < EDIT_CAPACITY {
            self.buffer.insert(self.cursor, c);
            self.note_buffer_change();
            self.cursor += 1;
        }
    }
    /// Insert a visible `[Image N]` marker for an accepted attachment. A space
    /// is added only on a side whose neighbouring character is not already
    /// whitespace, so repeated attaches never accumulate blank runs.
    pub fn insert_attachment_marker(&mut self, index: usize) {
        let before = self
            .cursor
            .checked_sub(1)
            .and_then(|position| self.buffer.get(position))
            .copied();
        let after = self.buffer.get(self.cursor).copied();
        if before.is_some_and(|character| !character.is_whitespace()) {
            self.insert(' ');
        }
        for character in format!("[Image {index}]").chars() {
            self.insert(character);
        }
        if after.is_none_or(|character| !character.is_whitespace()) {
            self.insert(' ');
        }
    }
    pub fn backspace(&mut self) {
        if self.has_selection() {
            self.record(false);
            self.drop_selection();
            return;
        }
        if self.cursor > 0 {
            self.record(false);
            self.cursor -= 1;
            self.buffer.remove(self.cursor);
            self.note_buffer_change();
        }
    }
    pub fn delete(&mut self) {
        if self.has_selection() {
            self.record(false);
            self.drop_selection();
            return;
        }
        if self.cursor < self.buffer.len() {
            self.record(false);
            self.buffer.remove(self.cursor);
            self.note_buffer_change();
        }
    }
    /// The ordered character range selected by shift movement, if any.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        let (start, end) = (anchor.min(self.cursor), anchor.max(self.cursor));
        (start < end).then_some((start, end))
    }
    /// Selected text with complete paste markers expanded to their payloads.
    pub fn selected_text(&self) -> Option<String> {
        let (start, end) = self.selection()?;
        Some(self.expanded_range(start, end))
    }
    /// Copy a character range without display markers or other editor chrome.
    pub(crate) fn expanded_range(&self, start: usize, end: usize) -> String {
        let selected = Self {
            buffer: self.buffer[start..end].to_vec(),
            pastes: self.pastes.clone(),
            ..Self::default()
        };
        selected.expanded_text()
    }
    pub fn has_selection(&self) -> bool {
        self.selection().is_some()
    }
    /// Select the whole buffer, like a traditional editor's select-all.
    pub fn select_all(&mut self) {
        self.anchor = (!self.buffer.is_empty()).then_some(0);
        self.cursor = self.buffer.len();
    }
    /// Place the caret at the closest character on a rendered composer row.
    ///
    /// The rendered row of a prefix never decreases as the prefix grows, so the
    /// first prefix that reaches a row is found by binary search. Only the rows
    /// within one of the target row can hold the closest caret: another row
    /// costs a full row of distance, more than the widest column correction.
    pub fn place_caret(&mut self, row: usize, column: usize, width: usize) {
        let width = width.max(1);
        let len = self.buffer.len();
        let caret = |index: usize| {
            let prefix: String = self.buffer[..index].iter().collect();
            components::caret_position(&sanitize(&prefix), width)
        };
        let first_at_or_after = |target: usize| {
            if caret(len).0 < target {
                return len + 1;
            }
            let (mut low, mut high) = (0usize, len);
            while low < high {
                let middle = low + (high - low) / 2;
                if caret(middle).0 >= target {
                    high = middle;
                } else {
                    low = middle + 1;
                }
            }
            low
        };
        let start = first_at_or_after(row.saturating_sub(1));
        let end = first_at_or_after(row.saturating_add(2));
        let (from, to) = if start < end {
            (start, end)
        } else if start > len {
            // Every prefix stays above the target row: use the last row.
            (first_at_or_after(caret(len).0), len + 1)
        } else {
            // The target row lies in a gap: check the row below and the row here.
            let below = start
                .checked_sub(1)
                .map_or(start, |index| first_at_or_after(caret(index).0));
            let above = first_at_or_after(caret(start).0.saturating_add(1));
            (below, above.max(start + 1))
        };
        let mut best = (usize::MAX, 0);
        for index in from..=to.min(len) {
            let (y, x) = caret(index);
            let distance = y
                .abs_diff(row)
                .saturating_mul(width + 1)
                .saturating_add(x.abs_diff(column));
            if distance < best.0 {
                best = (distance, index);
            }
        }
        self.move_to(best.1.min(len), false);
    }

    fn move_to(&mut self, index: usize, extend: bool) {
        let index = index.min(self.buffer.len());
        if extend {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = index;
    }
    /// Drop the selected characters. The caller records the undo step.
    fn drop_selection(&mut self) {
        if let Some((start, end)) = self.selection() {
            self.buffer.drain(start..end);
            self.note_buffer_change();
            self.cursor = start;
        }
        self.anchor = None;
    }
    pub fn left(&mut self) {
        self.move_to(self.cursor.saturating_sub(1), false);
    }
    pub fn right(&mut self) {
        self.move_to(self.cursor.saturating_add(1), false);
    }
    pub fn select_left(&mut self) {
        self.move_to(self.cursor.saturating_sub(1), true);
    }
    pub fn select_right(&mut self) {
        self.move_to(self.cursor.saturating_add(1), true);
    }
    pub fn home(&mut self) {
        let index = self.line_start_at(self.cursor);
        self.move_to(index, false);
    }
    pub fn end(&mut self) {
        let index = self.line_end_at(self.cursor);
        self.move_to(index, false);
    }
    pub fn select_home(&mut self) {
        let index = self.line_start_at(self.cursor);
        self.move_to(index, true);
    }
    pub fn select_end(&mut self) {
        let index = self.line_end_at(self.cursor);
        self.move_to(index, true);
    }
    pub fn buffer_start(&mut self) {
        self.move_to(0, false);
    }
    pub fn buffer_end(&mut self) {
        self.move_to(self.buffer.len(), false);
    }
    pub fn select_buffer_start(&mut self) {
        self.move_to(0, true);
    }
    pub fn select_buffer_end(&mut self) {
        self.move_to(self.buffer.len(), true);
    }
    fn is_word(character: char) -> bool {
        character.is_alphanumeric() || character == '_'
    }
    fn word_left_index(&self, mut index: usize) -> usize {
        while index > 0 && !Self::is_word(self.buffer[index - 1]) {
            index -= 1;
        }
        while index > 0 && Self::is_word(self.buffer[index - 1]) {
            index -= 1;
        }
        index
    }
    fn word_right_index(&self, mut index: usize) -> usize {
        if index < self.buffer.len() && Self::is_word(self.buffer[index]) {
            while index < self.buffer.len() && Self::is_word(self.buffer[index]) {
                index += 1;
            }
        } else {
            while index < self.buffer.len() && !Self::is_word(self.buffer[index]) {
                index += 1;
            }
            while index < self.buffer.len() && Self::is_word(self.buffer[index]) {
                index += 1;
            }
        }
        index
    }
    pub fn word_left(&mut self) {
        let index = self.word_left_index(self.cursor);
        self.move_to(index, false);
    }
    pub fn word_right(&mut self) {
        let index = self.word_right_index(self.cursor);
        self.move_to(index, false);
    }
    pub fn select_word_left(&mut self) {
        let index = self.word_left_index(self.cursor);
        self.move_to(index, true);
    }
    pub fn select_word_right(&mut self) {
        let index = self.word_right_index(self.cursor);
        self.move_to(index, true);
    }
    fn take(&mut self, start: usize, end: usize) {
        if start < end {
            self.record(false);
            self.kill = self.buffer[start..end].iter().collect();
            self.buffer.drain(start..end);
            self.note_buffer_change();
            self.cursor = start;
            self.anchor = None;
        }
    }
    /// Cut the selection into the kill buffer when one is active.
    fn take_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection() else {
            return false;
        };
        self.take(start, end);
        true
    }
    /// Delete the word before the cursor into the kill buffer.
    pub fn kill_word_left(&mut self) {
        if self.take_selection() {
            return;
        }
        let end = self.cursor;
        let start = self.word_left_index(end);
        self.take(start, end);
    }
    /// Delete the word after the cursor into the kill buffer.
    pub fn kill_word_right(&mut self) {
        if self.take_selection() {
            return;
        }
        let start = self.cursor;
        let end = self.word_right_index(start);
        self.take(start, end);
    }
    /// Delete from the cursor to the start of the current line into the kill
    /// buffer. At a line start, delete the preceding line break instead, so
    /// repeated presses remove earlier lines one at a time.
    pub fn kill_to_line_start(&mut self) {
        if self.take_selection() {
            return;
        }
        let start = self.line_start_at(self.cursor);
        let end = self.cursor;
        if start == end && start > 0 {
            self.take(start - 1, end);
        } else {
            self.take(start, end);
        }
    }
    /// Delete from the cursor to the end of the current line into the kill
    /// buffer.
    pub fn kill_to_line_end(&mut self) {
        if self.take_selection() {
            return;
        }
        let start = self.cursor;
        let end = self.line_end_at(self.cursor);
        self.take(start, end);
    }
    /// Insert the kill buffer at the cursor, replacing a selection.
    pub fn yank(&mut self) {
        let text: Vec<char> = self.kill.chars().collect();
        let selected = self.selection().map_or(0, |(start, end)| end - start);
        if text.is_empty() || self.buffer.len() - selected + text.len() > EDIT_CAPACITY {
            return;
        }
        self.record(false);
        self.drop_selection();
        self.buffer
            .splice(self.cursor..self.cursor, text.iter().copied());
        self.cursor += text.len();
    }
    pub fn kill_text(&self) -> &str {
        &self.kill
    }
    pub fn undo(&mut self) -> bool {
        let Some(snapshot) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        if self.redo.len() > UNDO_LIMIT {
            self.redo.remove(0);
        }
        self.restore(snapshot);
        true
    }
    pub fn redo(&mut self) -> bool {
        let Some(snapshot) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.restore(snapshot);
        true
    }
    /// Move up one hard line while preserving the column. On the first line,
    /// browse input history instead. A multiline draft is stashed on the first
    /// recall and restored when moving past the newest entry.
    pub fn up(&mut self) {
        if let Some(index) = self.line_up_index() {
            self.move_to(index, false);
        } else {
            self.previous();
        }
    }
    /// Move down one hard line while preserving the column. On the last line,
    /// browse input history instead.
    pub fn down(&mut self) {
        if let Some(index) = self.line_down_index() {
            self.move_to(index, false);
        } else {
            self.next_history();
        }
    }
    /// Extend the selection one hard line up. History browsing is a shell
    /// feature, so a single-line draft extends to its start instead.
    pub fn select_up(&mut self) {
        let index = if self.multiline() {
            self.line_up_index()
        } else {
            Some(0)
        };
        if let Some(index) = index {
            self.move_to(index, true);
        }
    }
    /// Extend the selection one hard line down. A single-line draft extends to
    /// its end instead of browsing history.
    pub fn select_down(&mut self) {
        let index = if self.multiline() {
            self.line_down_index()
        } else {
            Some(self.buffer.len())
        };
        if let Some(index) = index {
            self.move_to(index, true);
        }
    }
    fn line_up_index(&self) -> Option<usize> {
        let start = self.line_start_at(self.cursor);
        if start == 0 {
            return None;
        }
        let column = self.cursor - start;
        let previous_end = start - 1;
        let previous_start = self.line_start_at(previous_end);
        Some((previous_start + column).min(previous_end))
    }
    fn line_down_index(&self) -> Option<usize> {
        let end = self.line_end_at(self.cursor);
        if end == self.buffer.len() {
            return None;
        }
        let start = self.line_start_at(self.cursor);
        let column = self.cursor - start;
        let next_start = end + 1;
        let next_end = self.line_end_at(next_start);
        Some((next_start + column).min(next_end))
    }
    pub fn clear(&mut self) {
        self.changed();
        self.buffer.clear();
        self.note_buffer_change();
        self.pastes.clear();
        self.cursor = 0;
        self.anchor = None;
        self.selected = None;
        self.reset_edit_history();
    }
    fn set(&mut self, text: String) {
        self.set_with_pastes(text, Vec::new());
    }
    fn set_with_pastes(&mut self, text: String, pastes: Vec<(String, String)>) {
        self.changed();
        self.pastes = pastes;
        self.buffer = text.chars().collect();
        self.note_buffer_change();
        self.cursor = self.buffer.len();
        self.anchor = None;
        self.reset_edit_history();
    }
    /// Replace input history with bounded, sanitized entries. The newest entry
    /// remains last and consecutive duplicates collapse. A browsed entry is
    /// replaced by the stashed draft, so a session change never leaves the text
    /// of another chat in the composer.
    pub fn load_history(&mut self, entries: Vec<String>) {
        let browsed = self.selected.take();
        if browsed.is_some() {
            let draft = std::mem::take(&mut self.draft);
            let pastes = std::mem::take(&mut self.draft_pastes);
            self.set_with_pastes(draft, pastes);
        }
        self.history = crate::persistence::normalize_history(entries);
    }
    /// Restore a persisted workspace draft without recording an undo step.
    pub fn restore_draft(&mut self, text: &str) {
        let text = crate::persistence::bounded_text(text, crate::persistence::MAX_DRAFT_BYTES);
        if !text.is_empty() {
            self.set(text);
        }
    }
    pub fn remember(&mut self) {
        let text = self.expanded_text();
        crate::persistence::remember_history(&mut self.history, &text);
    }
    pub fn previous(&mut self) {
        if self.history.is_empty() {
            return;
        }
        if self.selected.is_none() {
            self.draft = self.text();
            self.draft_pastes = self.pastes.clone();
        }
        let index = self
            .selected
            .unwrap_or(self.history.len())
            .saturating_sub(1);
        self.selected = Some(index);
        self.set(self.history[index].clone());
    }
    pub fn next_history(&mut self) {
        if let Some(index) = self.selected {
            if index + 1 < self.history.len() {
                self.selected = Some(index + 1);
                self.set(self.history[index + 1].clone());
            } else {
                self.selected = None;
                let draft = self.draft.clone();
                let pastes = self.draft_pastes.clone();
                self.set_with_pastes(draft, pastes);
            }
        }
    }
}

/// Consecutive Ctrl+C presses on an idle, empty composer. Time is injected in
/// milliseconds from any monotonic source so tests are deterministic.
pub const QUIT_PRESS_COUNT: u8 = 3;
pub const QUIT_WINDOW_MS: u64 = 1500;
/// Two-step Esc cancellation window.
const CANCEL_WINDOW_MS: u64 = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitAction {
    Pending { presses: u8, remaining: u8 },
    Quit,
}

impl QuitAction {
    /// Sanitized, terminal-safe note shown after the first two presses.
    pub fn note(self) -> Option<String> {
        match self {
            QuitAction::Pending { presses, remaining } => Some(format!(
                "Ctrl+C {presses}/{QUIT_PRESS_COUNT} · press {remaining} more to quit"
            )),
            QuitAction::Quit => None,
        }
    }
}

/// Counts consecutive Ctrl+C presses. Any other key, a busy turn, a non-empty
/// composer, or a gap longer than [`QUIT_WINDOW_MS`] must call [`reset`].
///
/// [`reset`]: QuitGuard::reset
#[derive(Clone, Debug, Default)]
pub struct QuitGuard {
    presses: u8,
    last_ms: Option<u64>,
}

impl QuitGuard {
    pub fn press(&mut self, now_ms: u64) -> QuitAction {
        if self
            .last_ms
            .is_some_and(|last| now_ms.saturating_sub(last) > QUIT_WINDOW_MS)
        {
            self.presses = 0;
        }
        self.presses = self.presses.saturating_add(1);
        self.last_ms = Some(now_ms);
        if self.presses >= QUIT_PRESS_COUNT {
            self.reset();
            QuitAction::Quit
        } else {
            QuitAction::Pending {
                presses: self.presses,
                remaining: QUIT_PRESS_COUNT - self.presses,
            }
        }
    }
    pub fn reset(&mut self) {
        self.presses = 0;
        self.last_ms = None;
    }
    pub fn presses(&self) -> u8 {
        self.presses
    }
}

/// Arms a two-step Esc cancellation. The first press arms; a second press
/// within the window and for the same turn reports cancellation.
#[derive(Default)]
pub struct CancelGuard {
    armed: Option<(u64, Option<String>)>,
}
impl CancelGuard {
    pub fn press(&mut self, now_ms: u64, turn: Option<&str>) -> bool {
        let current = turn.map(str::to_owned);
        if let Some((at, armed_turn)) = self.armed.take()
            && now_ms.saturating_sub(at) <= CANCEL_WINDOW_MS
            && armed_turn.as_deref() == current.as_deref()
        {
            return true;
        }
        self.armed = Some((now_ms, current));
        false
    }
    pub fn reset(&mut self) {
        self.armed = None;
    }
}

pub struct Entry {
    pub role: String,
    pub text: String,
    pub turn: Option<String>,
    pub tool_id: Option<String>,
    /// Workspace-relative or `spore-session://` image labels attached to this
    /// message.
    pub images: Vec<String>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentRow {
    pub id: String,
    pub task: String,
    pub status: String,
    pub started: u64,
    pub output: String,
    pub error: Option<String>,
}

/// Journal/session identifiers are bounded ASCII alphanumerics plus `-` and `_`.
const MAX_SESSION_ID: usize = 80;

/// How long a system notice stays in the bottom strip.
pub const NOTICE_TTL: std::time::Duration = std::time::Duration::from_secs(10);

/// Transcript entries rendered by default. Scrolling to the top doubles it.
pub const TRANSCRIPT_WINDOW: usize = 128;

/// Entry marker that links a shown steering message to its server id.
fn steering_marker(id: &str) -> String {
    format!("steer:{id}")
}

pub(crate) fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_SESSION_ID
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// Spinner time in milliseconds: the turn clock when running, else wall time.
fn elapsed_or_wall(_now: std::time::Instant, elapsed: std::time::Duration) -> u128 {
    if elapsed.is_zero() {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis())
    } else {
        elapsed.as_millis()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sanitize_removes_bidi_format_characters_but_keeps_layout() {
        let text = "a\u{202e}b\u{2066}c\u{2028}d\u{2029}e\n\tf";
        assert_eq!(sanitize(text), "abcde\n\tf");
    }

    #[test]
    fn recalling_a_queued_message_pops_the_last_and_keeps_earlier_items() {
        let mut state = ClientState::default();
        state.queued.push_back("first".into());
        state
            .queued
            .push_back(QueuedPrompt::new("second", vec!["a.png".into()]));

        let recalled = state.recall_queued().expect("second queued message");
        assert_eq!(recalled.text, "second");
        assert_eq!(recalled.attachments, ["a.png"]);
        assert_eq!(state.queued.len(), 1);
        assert_eq!(
            state.queued.front().map(|queued| queued.text.as_str()),
            Some("first")
        );
        assert_eq!(
            state.recall_queued().map(|queued| queued.text),
            Some("first".into())
        );
        assert!(state.recall_queued().is_none());
    }

    #[test]
    fn initialize_reply_must_match_the_protocol_version() {
        let mut state = ClientState::default();
        let mismatch = json!({
            "result": {
                "version": spore_protocol::VERSION + 1,
                "capabilities": ["prompt"],
                "state": {}
            }
        });
        let error = state.handle(mismatch).unwrap_err();
        assert!(error.contains("protocol version"), "{error}");
        assert!(!state.ready);

        let accepted = json!({
            "result": {
                "version": spore_protocol::VERSION,
                "capabilities": ["prompt", "steer"],
                "state": {}
            }
        });
        state.handle(accepted).unwrap();
        assert!(state.ready);
        assert!(state.supports("steer"));
        assert!(!state.supports("tasks"));
    }

    fn composer(text: &str, cursor: usize) -> Editor {
        let mut editor = Editor::default();
        for character in text.chars() {
            editor.insert(character);
        }
        editor.cursor = cursor.min(editor.buffer.len());
        editor.reset_edit_history();
        editor
    }

    #[test]
    fn insert_cursor_and_text_are_utf8_safe() {
        let mut editor = Editor::default();
        for character in "aé世".chars() {
            editor.insert(character);
        }
        assert_eq!(editor.text(), "aé世");
        assert_eq!(editor.before_cursor(), "aé世");
        assert_eq!(editor.buffer.len(), 3);
        editor.buffer_start();
        assert_eq!(editor.before_cursor(), "");
        editor.right();
        assert_eq!(editor.before_cursor(), "a");
        editor.left();
        assert_eq!(editor.before_cursor(), "");
        editor.buffer_end();
        assert_eq!(editor.before_cursor(), "aé世");
        assert!(!editor.multiline());
        editor.insert('\n');
        assert!(editor.multiline());
    }

    #[test]
    fn attachment_markers_add_only_the_needed_boundary_spaces() {
        let mut empty = Editor::default();
        empty.insert_attachment_marker(1);
        assert_eq!(empty.text(), "[Image 1] ");
        assert_eq!(empty.before_cursor(), "[Image 1] ");

        let mut at_end = composer("describe", 8);
        at_end.insert_attachment_marker(2);
        assert_eq!(at_end.text(), "describe [Image 2] ");

        let mut between_words = composer("before after", 7);
        between_words.insert_attachment_marker(3);
        assert_eq!(between_words.text(), "before [Image 3] after");

        let mut existing_space = composer("before  after", 7);
        existing_space.insert_attachment_marker(4);
        assert_eq!(existing_space.text(), "before [Image 4] after");

        let mut at_start = composer("text", 0);
        at_start.insert_attachment_marker(5);
        assert_eq!(at_start.text(), "[Image 5] text");
    }

    #[test]
    fn backspace_and_delete_remove_whole_characters() {
        let mut editor = composer("aé世", 2);
        editor.backspace();
        assert_eq!(editor.text(), "a世");
        assert_eq!(editor.before_cursor(), "a");
        editor.delete();
        assert_eq!(editor.text(), "a");
        editor.backspace();
        assert_eq!(editor.text(), "");
        editor.backspace();
        editor.delete();
        assert_eq!(editor.text(), "");
    }

    #[test]
    fn home_and_end_are_line_local_and_buffers_are_absolute() {
        let mut editor = composer("one\ntwo\n", 5);
        editor.home();
        assert_eq!(editor.before_cursor(), "one\n");
        editor.end();
        assert_eq!(editor.before_cursor(), "one\ntwo");
        editor.buffer_start();
        assert_eq!(editor.before_cursor(), "");
        editor.buffer_end();
        assert_eq!(editor.before_cursor(), "one\ntwo\n");
        editor.home();
        assert_eq!(editor.before_cursor(), "one\ntwo\n");
        editor.end();
        assert_eq!(editor.before_cursor(), "one\ntwo\n");
    }

    #[test]
    fn empty_buffer_operations_are_noops() {
        let mut editor = Editor::default();
        editor.home();
        editor.end();
        editor.buffer_start();
        editor.buffer_end();
        editor.left();
        editor.right();
        editor.word_left();
        editor.word_right();
        editor.kill_word_left();
        editor.kill_word_right();
        editor.kill_to_line_start();
        editor.kill_to_line_end();
        editor.yank();
        editor.backspace();
        editor.delete();
        editor.up();
        editor.down();
        assert!(!editor.undo());
        assert!(!editor.redo());
        assert_eq!(editor.text(), "");
        assert_eq!(editor.before_cursor(), "");
        assert_eq!(editor.kill_text(), "");
        editor.clear();
        assert_eq!(editor.text(), "");
    }

    #[test]
    fn word_movement_uses_alphanumeric_underscore_boundaries() {
        let text = "foo.bar baz_qux  ";
        let mut editor = composer(text, text.chars().count());
        editor.word_left();
        assert_eq!(editor.before_cursor(), "foo.bar ");
        editor.word_left();
        assert_eq!(editor.before_cursor(), "foo.");
        editor.word_left();
        assert_eq!(editor.before_cursor(), "");
        editor.word_right();
        assert_eq!(editor.before_cursor(), "foo");
        editor.word_right();
        assert_eq!(editor.before_cursor(), "foo.bar");
        editor.word_right();
        assert_eq!(editor.before_cursor(), "foo.bar baz_qux");
    }

    #[test]
    fn word_movement_handles_unicode_and_punctuation_only_text() {
        let mut editor = composer("héllo 世界", 8);
        editor.word_left();
        assert_eq!(editor.before_cursor(), "héllo ");
        editor.word_left();
        assert_eq!(editor.before_cursor(), "");
        editor.word_right();
        assert_eq!(editor.before_cursor(), "héllo");
        editor.word_right();
        assert_eq!(editor.before_cursor(), "héllo 世界");

        let mut editor = composer("...", 3);
        editor.word_left();
        assert_eq!(editor.before_cursor(), "");
        editor.word_right();
        assert_eq!(editor.before_cursor(), "...");
    }

    #[test]
    fn kill_word_left_stores_text_and_undo_restores_the_cursor() {
        let mut editor = composer("foo.bar baz", 11);
        editor.kill_word_left();
        assert_eq!(editor.text(), "foo.bar ");
        assert_eq!(editor.kill_text(), "baz");
        assert_eq!(editor.before_cursor(), "foo.bar ");
        assert!(editor.undo());
        assert_eq!(editor.text(), "foo.bar baz");
        assert_eq!(editor.before_cursor(), "foo.bar baz");
        assert!(editor.redo());
        assert_eq!(editor.text(), "foo.bar ");
    }

    #[test]
    fn kill_word_right_stores_text_and_yank_inserts_at_cursor() {
        let mut editor = composer("alpha beta", 0);
        editor.kill_word_right();
        assert_eq!(editor.text(), " beta");
        assert_eq!(editor.kill_text(), "alpha");
        editor.yank();
        assert_eq!(editor.text(), "alpha beta");
        assert_eq!(editor.before_cursor(), "alpha");
    }

    #[test]
    fn kill_to_line_start_and_end_handle_multiline_boundaries() {
        let mut editor = composer("one\ntwo\nthree", 7);
        editor.kill_to_line_start();
        assert_eq!(editor.text(), "one\n\nthree");
        assert_eq!(editor.kill_text(), "two");
        assert_eq!(editor.before_cursor(), "one\n");
        assert!(editor.undo());
        assert_eq!(editor.text(), "one\ntwo\nthree");
        assert_eq!(editor.before_cursor(), "one\ntwo");

        let mut editor = composer("one\ntwo", 4);
        editor.kill_to_line_end();
        assert_eq!(editor.text(), "one\n");
        assert_eq!(editor.kill_text(), "two");
        assert_eq!(editor.before_cursor(), "one\n");
        editor.kill_to_line_end();
        assert_eq!(editor.kill_text(), "two");
        assert_eq!(editor.text(), "one\n");
    }

    #[test]
    fn repeated_kill_to_line_start_removes_earlier_lines() {
        let mut editor = composer("one\ntwo\nthree", 13);
        editor.kill_to_line_start();
        assert_eq!(editor.text(), "one\ntwo\n");
        editor.kill_to_line_start();
        assert_eq!(editor.text(), "one\ntwo");
        editor.kill_to_line_start();
        assert_eq!(editor.text(), "one\n");
        editor.kill_to_line_start();
        assert_eq!(editor.text(), "one");
        editor.kill_to_line_start();
        assert_eq!(editor.text(), "");
        editor.kill_to_line_start();
        assert_eq!(editor.text(), "");
        assert!(editor.undo());
        assert_eq!(editor.text(), "one");
    }

    #[test]
    fn typed_selection_extends_with_shift_and_collapses_with_plain_movement() {
        let mut editor = Editor::default();
        for character in "hello world".chars() {
            editor.insert(character);
        }
        editor.buffer_start();
        assert_eq!(editor.selection(), None);
        editor.select_right();
        editor.select_right();
        assert_eq!(editor.selection(), Some((0, 2)));
        assert_eq!(
            editor
                .selection()
                .map(|(a, b)| editor.text()[a..b].to_string()),
            Some("he".into())
        );
        editor.select_right();
        editor.right();
        assert_eq!(editor.selection(), None, "plain movement collapses");
        editor.buffer_start();
        editor.select_word_right();
        assert_eq!(
            editor
                .selection()
                .map(|(a, b)| editor.text()[a..b].to_string()),
            Some("hello".into())
        );
        editor.select_all();
        assert_eq!(editor.selection(), Some((0, editor.text().chars().count())));
    }

    #[test]
    fn shift_lines_and_home_end_select_within_the_buffer() {
        let mut editor = Editor::default();
        editor.insert_paste("one\ntwo\nthree");
        editor.buffer_start();
        editor.select_down();
        assert_eq!(editor.selection(), Some((0, 4)), "one plus its newline");
        editor.select_down();
        assert_eq!(editor.selection(), Some((0, 8)));
        editor.select_end();
        assert_eq!(editor.selection(), Some((0, 13)));
        editor.select_home();
        assert_eq!(editor.selection(), Some((0, 8)), "start of the third line");
        editor.select_buffer_end();
        assert_eq!(editor.selection(), Some((0, 13)));
    }

    #[test]
    fn typing_replaces_the_selection_in_one_undo_step() {
        let mut editor = Editor::default();
        for character in "hello".chars() {
            editor.insert(character);
        }
        editor.buffer_start();
        editor.select_right();
        editor.select_right();
        editor.insert('H');
        assert_eq!(editor.text(), "Hllo");
        assert_eq!(editor.selection(), None);
        assert!(editor.undo());
        assert_eq!(
            editor.text(),
            "hello",
            "one step restores the replaced text"
        );
    }

    #[test]
    fn delete_and_cut_remove_the_selection() {
        let mut editor = Editor::default();
        for character in "hello".chars() {
            editor.insert(character);
        }
        editor.buffer_start();
        editor.select_right();
        editor.select_right();
        editor.backspace();
        assert_eq!(editor.text(), "llo");
        assert_eq!(editor.selection(), None);
        editor.select_all();
        editor.kill_word_left();
        assert_eq!(editor.text(), "");
        assert_eq!(editor.kill_text(), "llo");
        editor.yank();
        assert_eq!(editor.text(), "llo");
    }

    #[test]
    fn paste_keeps_line_breaks_for_every_convention() {
        for text in ["one\ntwo", "one\r\ntwo", "one\rtwo"] {
            let mut editor = Editor::default();
            editor.insert_paste(text);
            assert_eq!(editor.text(), "one\ntwo", "{text:?}");
        }
        let long = format!("{}\r\nlast", "word ".repeat(400));
        let mut editor = Editor::default();
        editor.insert_paste(&long);
        assert!(editor.text().ends_with("2 lines]"), "{}", editor.text());
        assert!(editor.expanded_text().ends_with("word \nlast"));
    }

    #[test]
    fn a_long_paste_shows_a_marker_and_expands_on_submit() {
        let long = "word ".repeat(30_000) + "end\nsecond line";
        let mut editor = Editor::default();
        for character in "before ".chars() {
            editor.insert(character);
        }
        editor.insert_paste(&long);
        for character in " after".chars() {
            editor.insert(character);
        }
        assert_eq!(
            editor.text(),
            "before [Pasted text - 30003 words - 2 lines] after"
        );
        assert_eq!(editor.expanded_text(), format!("before {long} after"));
        editor.remember();
        editor.clear();
        assert_eq!(editor.expanded_text(), "");
    }

    #[test]
    fn two_long_pastes_expand_in_order_and_short_pastes_stay_plain() {
        let first = "a ".repeat(600);
        let second = "b\n".repeat(700);
        let mut editor = Editor::default();
        editor.insert_paste(&first);
        editor.insert('|');
        editor.insert_paste(&second);
        editor.insert_paste("short [text]");
        assert_eq!(
            editor.text(),
            "[Pasted text - 600 words - 1 lines]|[Pasted text - 700 words - 700 lines]short [text]"
        );
        assert_eq!(
            editor.expanded_text(),
            format!("{first}|{second}short [text]")
        );
    }

    #[test]
    fn a_paste_beyond_the_buffer_limit_never_truncates() {
        let huge = "x ".repeat(EDIT_CAPACITY);
        let mut editor = Editor::default();
        editor.insert_paste(&huge);
        assert!(editor.text().starts_with("[Pasted text - "));
        assert_eq!(editor.expanded_text(), huge);
    }

    #[test]
    fn kill_word_at_buffer_start_is_a_noop() {
        let mut editor = composer("word", 0);
        editor.kill_word_left();
        assert_eq!(editor.text(), "word");
        assert_eq!(editor.kill_text(), "");
        editor.kill_to_line_start();
        assert_eq!(editor.text(), "word");
        assert_eq!(editor.kill_text(), "");
    }

    #[test]
    fn yank_is_utf8_safe_and_yank_without_kill_is_a_noop() {
        let mut editor = composer("héllo 世界", 5);
        editor.kill_word_left();
        assert_eq!(editor.text(), " 世界");
        assert_eq!(editor.kill_text(), "héllo");
        assert_eq!(editor.before_cursor(), "");
        editor.yank();
        assert_eq!(editor.text(), "héllo 世界");
        assert_eq!(editor.before_cursor(), "héllo");

        let mut editor = Editor::default();
        editor.yank();
        assert_eq!(editor.text(), "");
        assert!(!editor.undo());
    }

    #[test]
    fn undo_coalesces_plain_inserts_and_redo_replays_them() {
        let mut editor = Editor::default();
        editor.insert('a');
        editor.insert('b');
        assert_eq!(editor.text(), "ab");
        assert!(editor.undo());
        assert_eq!(editor.text(), "");
        assert!(!editor.undo());
        assert!(editor.redo());
        assert_eq!(editor.text(), "ab");
        assert_eq!(editor.before_cursor(), "ab");
        assert!(!editor.redo());
    }

    #[test]
    fn undo_and_redo_restore_together_with_the_cursor() {
        let mut editor = Editor::default();
        editor.insert('a');
        editor.insert('b');
        editor.insert('c');
        editor.left();
        editor.backspace();
        assert_eq!(editor.text(), "ac");
        assert_eq!(editor.before_cursor(), "a");
        assert!(editor.undo());
        assert_eq!(editor.text(), "abc");
        assert_eq!(editor.before_cursor(), "ab");
        assert!(editor.redo());
        assert_eq!(editor.text(), "ac");
        assert_eq!(editor.before_cursor(), "a");
    }

    #[test]
    fn a_new_edit_after_undo_clears_redo() {
        let mut editor = Editor::default();
        editor.insert('a');
        assert!(editor.undo());
        assert!(editor.redo());
        editor.insert('b');
        assert!(!editor.redo());
        assert_eq!(editor.text(), "ab");
    }

    #[test]
    fn undo_history_is_bounded() {
        let mut editor = Editor::default();
        for _ in 0..100 {
            editor.insert('a');
            editor.backspace();
        }
        assert_eq!(editor.undo.len(), UNDO_LIMIT);
        let mut undo_count = 0;
        while editor.undo() {
            undo_count += 1;
            assert!(undo_count <= UNDO_LIMIT);
        }
        assert_eq!(undo_count, UNDO_LIMIT);
        assert_eq!(editor.text(), "");
    }

    #[test]
    fn clear_resets_edit_history_but_keeps_input_history() {
        let mut editor = Editor::default();
        for character in "saved".chars() {
            editor.insert(character);
        }
        editor.remember();
        editor.insert('x');
        editor.clear();
        assert_eq!(editor.text(), "");
        assert_eq!(editor.before_cursor(), "");
        assert!(!editor.undo());
        assert!(!editor.redo());
        editor.previous();
        assert_eq!(editor.text(), "saved");
    }

    #[test]
    fn multiline_up_and_down_preserve_the_column() {
        let mut editor = composer("abc\ndefgh\nij", 2);
        editor.down();
        assert_eq!(editor.before_cursor(), "abc\nde");
        editor.down();
        assert_eq!(editor.before_cursor(), "abc\ndefgh\nij");
        editor.down();
        assert_eq!(editor.before_cursor(), "abc\ndefgh\nij");
        editor.up();
        assert_eq!(editor.before_cursor(), "abc\nde");
        editor.up();
        assert_eq!(editor.before_cursor(), "ab");
        editor.up();
        assert_eq!(editor.before_cursor(), "ab");
    }

    #[test]
    fn multiline_vertical_movement_clamps_to_shorter_lines() {
        let mut editor = composer("abcdef\nx", 5);
        editor.down();
        assert_eq!(editor.before_cursor(), "abcdef\nx");
        editor.up();
        assert_eq!(editor.before_cursor(), "a");
    }

    #[test]
    fn multiline_up_and_down_browse_history_at_line_boundaries() {
        let mut editor = Editor::default();
        editor.load_history(vec!["first\nentry".to_owned(), "second".to_owned()]);
        for character in "draft\nline".chars() {
            editor.insert(character);
        }
        editor.buffer_start();
        editor.up();
        assert_eq!(editor.text(), "second");
        assert_eq!(
            editor.before_cursor(),
            "second",
            "a recall puts the caret at the end"
        );
        editor.up();
        assert_eq!(editor.text(), "first\nentry");
        assert_eq!(editor.before_cursor(), "first\nentry");
        editor.down();
        assert_eq!(editor.text(), "second");
        editor.down();
        assert_eq!(editor.text(), "draft\nline");
        assert_eq!(editor.before_cursor(), "draft\nline");
    }

    #[test]
    fn multiline_arrows_move_within_the_buffer_before_browsing_history() {
        let mut editor = Editor::default();
        editor.load_history(vec!["older".to_owned()]);
        for character in "ab\ncd\nef".chars() {
            editor.insert(character);
        }
        editor.buffer_start();
        editor.down();
        assert_eq!(editor.before_cursor(), "ab\n");
        editor.down();
        assert_eq!(editor.before_cursor(), "ab\ncd\n");
        assert_eq!(
            editor.text(),
            "ab\ncd\nef",
            "history waits for the last line"
        );
        editor.up();
        assert_eq!(editor.before_cursor(), "ab\n");
        editor.up();
        assert_eq!(editor.before_cursor(), "");
        assert_eq!(editor.text(), "ab\ncd\nef");
        editor.up();
        assert_eq!(
            editor.text(),
            "older",
            "Up on the first line browses history"
        );
    }

    #[test]
    fn up_and_down_browse_history_when_there_is_no_newline() {
        let mut editor = Editor::default();
        for text in ["one", "two"] {
            editor.clear();
            for character in text.chars() {
                editor.insert(character);
            }
            editor.remember();
        }
        editor.clear();
        for character in "draft".chars() {
            editor.insert(character);
        }
        editor.up();
        assert_eq!(editor.text(), "two");
        editor.up();
        assert_eq!(editor.text(), "one");
        editor.up();
        assert_eq!(editor.text(), "one");
        editor.down();
        assert_eq!(editor.text(), "two");
        editor.down();
        assert_eq!(editor.text(), "draft");
        editor.down();
        assert_eq!(editor.text(), "draft");
    }

    #[test]
    fn remember_deduplicates_and_keeps_the_draft() {
        let mut editor = Editor::default();
        editor.insert('a');
        editor.remember();
        editor.remember();
        editor.clear();
        editor.insert('b');
        editor.remember();
        editor.clear();
        editor.insert('d');
        editor.previous();
        assert_eq!(editor.text(), "b");
        editor.previous();
        assert_eq!(editor.text(), "a");
        editor.next_history();
        assert_eq!(editor.text(), "b");
        editor.next_history();
        assert_eq!(editor.text(), "d");
    }

    #[test]
    fn load_history_is_bounded_deduplicated_and_newest_last() {
        let mut editor = Editor::default();
        let mut entries = vec!["same".to_owned(), "same".to_owned()];
        entries.extend((0..150).map(|index| format!("entry-{index}")));
        entries.push("z".repeat(crate::persistence::MAX_HISTORY_ENTRY_BYTES + 64));
        editor.load_history(entries);

        assert_eq!(editor.history.len(), crate::persistence::MAX_HISTORY);
        assert!(
            editor.history.iter().map(String::len).sum::<usize>()
                <= crate::persistence::MAX_HISTORY_BYTES
        );
        assert!(editor.history.windows(2).all(|pair| pair[0] != pair[1]));
        assert_eq!(
            editor.history.last().unwrap().len(),
            crate::persistence::MAX_HISTORY_ENTRY_BYTES
        );
        let newest = editor.history.last().unwrap().clone();
        editor.previous();
        assert_eq!(editor.text(), newest);
    }

    #[test]
    fn restore_draft_sanitizes_without_touching_history() {
        let mut editor = Editor::default();
        editor.load_history(vec!["remembered".to_owned()]);
        editor.restore_draft("line one\nline\ttwo\u{7}\u{1b}[0m");
        assert_eq!(editor.text(), "line one\nline\ttwo[0m");
        assert_eq!(editor.before_cursor(), editor.text());
        assert!(!editor.undo());
        editor.clear();
        editor.previous();
        assert_eq!(editor.text(), "remembered");
    }

    #[test]
    fn remember_respects_entry_and_total_byte_bounds() {
        let mut editor = Editor::default();
        for index in 0..20 {
            editor.clear();
            for character in format!("{index:02}{}", "x".repeat(16 * 1024)).chars() {
                editor.insert(character);
            }
            editor.remember();
        }
        assert!(
            editor.history.iter().map(String::len).sum::<usize>()
                <= crate::persistence::MAX_HISTORY_BYTES
        );
        assert!(
            editor
                .history
                .iter()
                .all(|entry| entry.len() <= crate::persistence::MAX_HISTORY_ENTRY_BYTES)
        );

        editor.clear();
        for character in "y"
            .repeat(crate::persistence::MAX_HISTORY_ENTRY_BYTES + 10)
            .chars()
        {
            editor.insert(character);
        }
        editor.remember();
        assert_eq!(
            editor.history.last().unwrap().len(),
            crate::persistence::MAX_HISTORY_ENTRY_BYTES
        );
    }

    #[test]
    fn short_and_long_command_results_are_transcript_blocks() {
        let mut state = ClientState::default();
        state.entries.push(Entry {
            role: "assistant".into(),
            text: "answer".into(),
            turn: None,
            tool_id: None,
            images: Vec::new(),
        });
        state.note("system notice");
        state.command_note("short result");
        let sections = state.sections();
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].text, "answer");
        assert_eq!(sections[1].kind, sections::Kind::Command);
        assert_eq!(sections[1].text, "short result");
        let display = state.display();
        assert!(display.contains("answer"));
        assert!(!display.contains("system notice"));
        assert!(display.contains("short result"));

        state.command_note("long result\nsecond line");
        let sections = state.sections();
        assert_eq!(sections.len(), 3);
        assert_eq!(sections[2].kind, sections::Kind::Command);
        assert_eq!(sections[2].text, "long result\nsecond line");
        assert!(state.display().contains("long result"));
    }

    #[test]
    fn command_block_enters_the_live_transcript() {
        let mut state = ClientState::default();
        state.command_block("Goal active · 0 turns");
        assert_eq!(state.command_note.as_deref(), Some("Goal active · 0 turns"));
        assert_eq!(state.entries.len(), 1);
        assert!(state.entries.iter().all(|entry| entry.role == "command"));
    }

    #[test]
    fn long_command_output_keeps_its_text_and_hard_notices_supersede_short_notes() {
        let mut state = ClientState::default();
        let long = "x".repeat(MAX_COMMAND_NOTE_CHARS + 100);
        state.command_note(&long);
        assert!(state.command_note.is_none());
        assert_eq!(state.entries.last().unwrap().text, long);
        assert!(!long.chars().any(char::is_control));

        state.command_note("Saving favorite...");
        state.note("disk full");
        assert!(state.command_note.is_none());
        assert_eq!(state.notes.back().map(String::as_str), Some("disk full"));
    }

    #[test]
    fn quit_guard_needs_three_consecutive_presses() {
        let mut guard = QuitGuard::default();
        assert_eq!(
            guard.press(0),
            QuitAction::Pending {
                presses: 1,
                remaining: 2
            }
        );
        assert_eq!(
            guard.press(100),
            QuitAction::Pending {
                presses: 2,
                remaining: 1
            }
        );
        assert_eq!(guard.press(200), QuitAction::Quit);
        assert_eq!(guard.presses(), 0);
        assert_eq!(
            guard.press(300),
            QuitAction::Pending {
                presses: 1,
                remaining: 2
            }
        );
    }

    #[test]
    fn quit_guard_notes_match_the_documented_text() {
        let mut guard = QuitGuard::default();
        assert_eq!(
            guard.press(0).note().as_deref(),
            Some("Ctrl+C 1/3 · press 2 more to quit")
        );
        assert_eq!(
            guard.press(1).note().as_deref(),
            Some("Ctrl+C 2/3 · press 1 more to quit")
        );
        assert_eq!(guard.press(2).note(), None);
        for note in [
            QuitAction::Pending {
                presses: 1,
                remaining: 2,
            }
            .note()
            .unwrap(),
            QuitAction::Pending {
                presses: 2,
                remaining: 1,
            }
            .note()
            .unwrap(),
        ] {
            assert!(!note.chars().any(char::is_control));
        }
    }

    #[test]
    fn quit_guard_timeout_resets_the_sequence() {
        let mut guard = QuitGuard::default();
        assert_eq!(
            guard.press(0),
            QuitAction::Pending {
                presses: 1,
                remaining: 2
            }
        );
        assert_eq!(
            guard.press(QUIT_WINDOW_MS + 1),
            QuitAction::Pending {
                presses: 1,
                remaining: 2
            }
        );
        assert_eq!(
            guard.press(QUIT_WINDOW_MS + 2),
            QuitAction::Pending {
                presses: 2,
                remaining: 1
            }
        );
        assert_eq!(guard.press(QUIT_WINDOW_MS + 3), QuitAction::Quit);
    }

    #[test]
    fn quit_guard_accepts_a_press_at_the_window_boundary() {
        let mut guard = QuitGuard::default();
        guard.press(0);
        assert_eq!(
            guard.press(QUIT_WINDOW_MS),
            QuitAction::Pending {
                presses: 2,
                remaining: 1
            }
        );
    }

    #[test]
    fn quit_guard_non_ctrl_c_key_and_busy_cancel_reset_the_sequence() {
        let mut guard = QuitGuard::default();
        guard.press(0);
        guard.press(10);
        guard.reset();
        assert_eq!(
            guard.press(20),
            QuitAction::Pending {
                presses: 1,
                remaining: 2
            }
        );
        guard.press(30);
        guard.reset();
        assert_eq!(guard.presses(), 0);
        assert_eq!(
            guard.press(40),
            QuitAction::Pending {
                presses: 1,
                remaining: 2
            }
        );
    }
}

#[cfg(test)]
mod scroll_tests {
    use super::ClientState;

    #[test]
    fn a_reading_position_holds_when_new_output_arrives() {
        let mut state = ClientState::default();
        state.transcript_max_scroll.set(20);
        state.transcript_scroll = 15;
        state.hold_transcript_position();
        assert_eq!(state.transcript_scroll, 15);

        // Eight new rows arrive while the reader is fifteen rows back.
        state.transcript_max_scroll.set(28);
        state.hold_transcript_position();
        assert_eq!(
            state.transcript_scroll, 23,
            "the same lines stay on screen while output arrives"
        );

        // Back on the last line, following resumes.
        state.transcript_scroll = 0;
        state.transcript_max_scroll.set(40);
        state.hold_transcript_position();
        assert_eq!(state.transcript_scroll, 0);
    }

    #[test]
    fn output_before_the_first_render_does_not_move_the_view() {
        let mut state = ClientState::default();
        state.transcript_max_scroll.set(40);
        state.hold_transcript_position();
        assert_eq!(state.transcript_scroll, 0);
    }

    #[test]
    fn page_scroll_helpers_clamp_and_reset() {
        let mut state = ClientState::default();
        state.scroll_page_top();
        state.transcript_max_scroll.set(50);
        state.scroll_down(10);
        assert_eq!(state.transcript_scroll, 40);
        state.scroll_up(3);
        assert_eq!(state.transcript_scroll, 43);
        state.scroll_up(100);
        assert_eq!(state.transcript_scroll, 50);
        state.scroll_down(100);
        assert_eq!(state.transcript_scroll, 0);
        state.wheel_up();
        assert_eq!(state.transcript_scroll, 3);
        state.wheel_down();
        assert_eq!(state.transcript_scroll, 0);
        state.scroll_page_bottom();
        assert_eq!(state.transcript_scroll, 0);
    }

    #[test]
    fn scrolling_keeps_the_highlight_on_the_same_text() {
        use ratatui::layout::Rect;
        let mut state = ClientState::default();
        state.transcript_max_scroll.set(50);
        state.transcript_area.set(Some(Rect::new(0, 2, 40, 10)));
        state.transcript_view.set(20);
        // The reader picked the third visible row.
        let start = state.transcript_cell(4, 4).expect("cell inside the body");
        let end = state.transcript_cell(9, 4).expect("cell inside the body");
        assert_eq!(start, (4, 22));
        state.transcript_selection = Some((start, end));
        assert_eq!(state.transcript_screen(start), Some((4, 4)));

        // Scrolling back three rows moves the same text three rows down.
        state.transcript_view.set(17);
        assert_eq!(state.transcript_screen(start), Some((4, 7)));
        assert_eq!(state.transcript_screen(end), Some((9, 7)));

        // Scrolling past it hides the text instead of painting other rows.
        state.transcript_view.set(30);
        assert_eq!(state.transcript_screen(start), None);
        assert_eq!(state.transcript_selection, Some((start, end)));
    }

    #[test]
    fn a_drag_past_the_body_extends_to_the_edge() {
        use ratatui::layout::Rect;
        let state = ClientState::default();
        state.transcript_area.set(Some(Rect::new(0, 2, 40, 10)));
        state.transcript_view.set(5);
        // Above the body clamps to its first visible row.
        assert_eq!(state.transcript_cell_clamped(4, 0), Some((4, 5)));
        // Below the body clamps to its last visible row.
        assert_eq!(state.transcript_cell_clamped(4, 99), Some((4, 14)));
        // A cell inside keeps its real position.
        assert_eq!(state.transcript_cell_clamped(4, 6), Some((4, 9)));
    }

    #[test]
    fn page_selected_uses_its_own_scroll_bound() {
        let mut state = ClientState::default();
        state.pages.text = Some("page".into());
        state.pages.follow_latest = false;
        state.page_max_scroll.set(20);
        state.transcript_max_scroll.set(99);
        state.scroll_up(100);
        assert_eq!(state.pages.scroll, 20);
        state.scroll_down(5);
        assert_eq!(state.pages.scroll, 15);
        assert_eq!(state.transcript_scroll, 0);
    }
}

#[cfg(test)]
mod cancel_tests {
    use super::{CancelGuard, ClientState};

    #[test]
    fn cancel_requires_a_second_esc_for_the_same_turn() {
        let mut guard = CancelGuard::default();
        assert!(!guard.press(100, Some("turn")));
        assert!(guard.press(200, Some("turn")));
        assert!(!guard.press(300, Some("turn")), "a consumed guard re-arms");
        assert!(!guard.press(10_000, Some("turn")), "expired press re-arms");
        guard.reset();
        assert!(!guard.press(20_000, Some("turn")));
        assert!(!guard.press(20_100, Some("other")));
        assert!(guard.press(20_200, Some("other")));
    }

    #[test]
    fn working_status_shows_the_second_esc_prompt() {
        let mut state = ClientState {
            busy: true,
            status: "Model running".into(),
            cancel_prompt: true,
            ..Default::default()
        };
        state.activity.start(std::time::Instant::now());
        let status = state.working_status(std::time::Instant::now());
        assert!(status.contains("Esc again to interrupt"), "{status}");
    }
}

#[cfg(test)]
mod place_caret_tests {
    use super::*;

    fn reference(editor: &Editor, row: usize, column: usize, width: usize) -> usize {
        let mut prefix = String::new();
        let mut best = (usize::MAX, 0);
        for index in 0..=editor.buffer.len() {
            let (y, x) = components::caret_position(&sanitize(&prefix), width.max(1));
            let distance = y
                .abs_diff(row)
                .saturating_mul(width.max(1) + 1)
                .saturating_add(x.abs_diff(column));
            if distance < best.0 {
                best = (distance, index);
            }
            if let Some(character) = editor.buffer.get(index) {
                prefix.push(*character);
            }
        }
        best.1
    }

    fn editor(text: &str) -> Editor {
        let mut editor = Editor::default();
        for character in text.chars() {
            editor.insert(character);
        }
        editor
    }

    fn sample(length: usize, seed: u64) -> String {
        const ALPHABET: [char; 12] = [
            'a', 'b', 'c', ' ', ' ', 'x', 'y', 'z', '\n', '\t', 'é', '中',
        ];
        let mut state = seed;
        let mut text = String::new();
        for _ in 0..length {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            text.push(ALPHABET[(state >> 33) as usize % ALPHABET.len()]);
        }
        text
    }

    #[test]
    fn place_caret_matches_the_reference_scan() {
        for (length, seed) in [(0, 1), (1, 2), (3, 3), (40, 4), (257, 5), (600, 7)] {
            let text = sample(length, seed);
            let source = editor(&text);
            for width in [1usize, 2, 7, 20, 80] {
                let (rows, widest) = {
                    let (y, x) = components::caret_position(&sanitize(&text), width);
                    (y, width.max(1) + x)
                };
                for row in [0usize, 1, rows / 2, rows, rows + 2] {
                    for column in [0usize, widest / 2, widest, widest + 3] {
                        let mut placed = editor(&text);
                        placed.place_caret(row, column, width);
                        assert_eq!(
                            placed.cursor,
                            reference(&source, row, column, width),
                            "length={length} width={width} row={row} column={column}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "manual timing for the composer click placement"]
    fn place_caret_timing() {
        for length in [2_000usize, 8_000, 20_000] {
            let text = sample(length, 11);
            let start = std::time::Instant::now();
            for row in 0..4 {
                let mut placed = editor(&text);
                placed.place_caret(row * 3, 40, 80);
            }
            println!("length={length} elapsed={:?}", start.elapsed());
        }
    }
}
