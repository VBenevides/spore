//! The client state value and its behavior.
//!
//! Fields are read across the crate, so the ones without `pub` stay
//! `pub(crate)`: the shell, the keymap, and the renderer all live outside this
//! module. Render helpers are in `render.rs`.

use crate::{
    AgentRow, Entry, MAX_COMMAND_NOTE_CHARS, MAX_TRACKED_TOOLS, NOTICE_TTL, TRANSCRIPT_WINDOW,
    activity, approval_context, completion, elapsed_or_wall, execs, links, loaded_skill, pages,
    parse_skills, persistence, sanitize, sections, settings, skill_envelopes, steering_marker,
    valid_session_id,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use spore_protocol::{AccountSummary, Event, EventKind, Transcript};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
};

/// Detached-page registry inside the main session's state directory.
const DETACHED_FILE: &str = "detached-pages.json";
const MAX_DETACHED_FILE_BYTES: usize = 256 * 1024;
const DETACHED_FILE_VERSION: u64 = 1;

#[derive(Serialize)]
struct DetachedFile<'a> {
    version: u64,
    pages: Vec<&'a pages::DetachedPage>,
}

#[derive(Deserialize)]
struct DetachedFileIn {
    version: u64,
    #[serde(default)]
    pages: Vec<Value>,
}

/// Close the running preview of an edit or write call with its outcome.
fn finish_diff_entry(entry: &mut Entry, is_edit: bool, is_error: bool, output: &str) {
    entry.text = entry.text.replacen(
        " · running",
        if is_error {
            " · failed"
        } else {
            " · completed"
        },
        1,
    );
    if is_error {
        spore_protocol::preview::append_error_output(&mut entry.text, output);
        entry.role = "error".into();
    } else if is_edit && let Some(ranges) = spore_protocol::preview::match_ranges(output) {
        entry.text = spore_protocol::preview::number_preview(&entry.text, &ranges);
    }
}

/// Convert the durable messages of a snapshot into transcript entries.
fn snapshot_entries(snapshot: &Value) -> Vec<Entry> {
    let mut entries = Vec::new();
    for message in snapshot["messages"].as_array().into_iter().flatten() {
        let role = if message["is_error"] == true {
            "error"
        } else {
            message["role"].as_str().unwrap_or("message")
        };
        let text = message["text"].as_str().unwrap_or_default();
        let images: Vec<String> = message["images"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|image| image.as_str())
            .filter(|image| {
                !image.is_empty()
                    && image.len() <= 1024
                    && !image.chars().any(char::is_control)
                    && !image.starts_with('/')
                    && !image.split('/').any(|part| part == "..")
            })
            .take(crate::commands::MAX_ATTACHMENTS)
            .map(str::to_owned)
            .collect();
        if role == "user" {
            push_user_entries(&mut entries, message, text, images);
            continue;
        }
        entries.push(Entry {
            role: role.into(),
            text: text.into(),
            turn: None,
            tool_id: None,
            images,
        });
    }
    entries
}

/// A user message carries explicit skill records or wrapped skill text. Both
/// become skill entries before the remaining prompt text.
fn push_user_entries(entries: &mut Vec<Entry>, message: &Value, text: &str, images: Vec<String>) {
    let explicit = message["skills"].as_array();
    if let Some(explicit) = explicit.filter(|skills| !skills.is_empty()) {
        for skill in explicit {
            let (Some(name), Some(body)) = (skill["name"].as_str(), skill["text"].as_str()) else {
                continue;
            };
            entries.push(Entry {
                role: "skill".into(),
                text: format!("{name}\n{body}"),
                turn: None,
                tool_id: None,
                images: Vec::new(),
            });
        }
        if !text.is_empty() {
            entries.push(Entry {
                role: "user".into(),
                text: text.into(),
                turn: None,
                tool_id: None,
                images,
            });
        }
        return;
    }
    let (skills, remainder) = skill_envelopes(text);
    for (name, body) in skills {
        entries.push(Entry {
            role: "skill".into(),
            text: format!("{name}\n{body}"),
            turn: None,
            tool_id: None,
            images: Vec::new(),
        });
    }
    if !remainder.is_empty() {
        entries.push(Entry {
            role: "user".into(),
            text: remainder,
            turn: None,
            tool_id: None,
            images,
        });
    }
}

/// Restore only entries that still describe a readable side page. A malformed
/// entry is skipped instead of discarding the rest of the registry.
fn restored_detached_page(value: Value) -> Option<pages::DetachedPage> {
    let entry = serde_json::from_value::<pages::DetachedPage>(value).ok()?;
    let index = entry.index?;
    (valid_session_id(&entry.session)
        && entry.ordinal > 0
        && entry.total > index
        && entry.origin_total > entry.origin)
        .then_some(entry)
}

/// One follow-up waiting for the active turn to finish. The resolved attachment
/// paths travel with the text, so an image attached while the turn was busy
/// still reaches the model with the message it was typed for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueuedPrompt {
    pub text: String,
    /// Attachment paths in `[Image N]` order.
    pub attachments: Vec<String>,
}

impl QueuedPrompt {
    pub fn new(text: impl Into<String>, attachments: Vec<String>) -> Self {
        Self {
            text: text.into(),
            attachments,
        }
    }
}

impl From<&str> for QueuedPrompt {
    fn from(text: &str) -> Self {
        Self::new(text, Vec::new())
    }
}

impl From<String> for QueuedPrompt {
    fn from(text: String) -> Self {
        Self::new(text, Vec::new())
    }
}

#[derive(Default)]
pub struct ClientState {
    pub transcript: Transcript,
    pub busy: bool,
    /// Server turn id currently receiving steering input.
    pub active_turn: Option<String>,
    /// Turn of a detached side answer that is streaming while a primary turn
    /// runs. Its text belongs to the detached page, not to this view.
    pub side_turn: Option<String>,
    /// Turn of a continuation typed while reading a detached page.
    pub detached_turn: Option<String>,
    /// First Esc armed cancellation; the next Esc interrupts.
    pub cancel_prompt: bool,
    pub cancellation_requested: bool,
    /// A `/compact` request has no reply yet. It can outlive a turn.
    pub manual_compaction: bool,
    pub ready: bool,
    /// Capabilities the server advertised during `initialize`.
    pub capabilities: BTreeSet<String>,
    pub status: String,
    pub activity: activity::Activity,
    pub pages: pages::Pager,
    pub preferences: settings::Preferences,
    pub snapshot: Value,
    pub(crate) footer_git: RefCell<crate::footer::GitRefresh>,
    pub(crate) pending_preview: RefCell<crate::pending_preview::PendingPreview>,
    pub entries: Vec<Entry>,
    pub(crate) command_output: crate::command_output::CommandOutput,
    pub(crate) command_source: Option<String>,
    /// Non-secret goal template metadata used by argument completion.
    pub goal_templates: Vec<serde_json::Value>,
    /// Reader-owned shell output. It never enters the transcript, the session
    /// journal, or a model turn, and each block stays on the page it ran on.
    pub execs: Vec<execs::ExecBlock>,
    /// Submitted shell commands waiting for their start event and server id.
    pub(crate) pending_exec_origins: VecDeque<(String, execs::ExecOrigin)>,
    /// Mouse selection in terminal cells. Rendered as a highlight and copied
    /// when the drag ends.
    pub selection: Option<((u16, u16), (u16, u16))>,
    /// Mouse selection in transcript content cells: column counted from the
    /// left of the transcript body, row from its first rendered row. Screen
    /// cells cover other text as soon as the output scrolls, so the transcript
    /// selection lives in the content and is converted on every frame.
    pub transcript_selection: Option<((u16, usize), (u16, usize))>,
    pub transcript_caret: Option<(u16, usize)>,
    pub transcript_focused: bool,
    pub composer_area: std::cell::Cell<Option<ratatui::layout::Rect>>,
    pub composer_gutter: std::cell::Cell<u16>,
    pub composer_scroll: std::cell::Cell<usize>,
    pub composer_manual_scroll: std::cell::Cell<Option<usize>>,
    pub composer_max_scroll: std::cell::Cell<usize>,
    pub vim_mode: std::cell::Cell<crate::vim::Mode>,
    pub vim_command: Option<String>,
    /// Wrapped help scroll offset while the local help panel is open.
    pub help_scroll: Option<u16>,
    /// Text shown by the full-screen overlay instead of the help table.
    pub overlay_text: Option<String>,
    pub help_search: Option<String>,
    pub help_match: Option<String>,
    pub help_match_row: Option<usize>,
    /// A successful goal resume opens a fresh live page on the next primary turn.
    pub goal_resume_page: bool,
    pub help_max_scroll: std::cell::Cell<u16>,
    pub notes: VecDeque<String>,
    /// Latest short slash-command acknowledgement, used to track responses.
    /// Visible results live in the persisted command blocks, not the status strip.
    pub command_note: Option<String>,
    /// Latest `/api-proxy status` report shown in its overlay panel. The status
    /// is server-global, so a session identity change clears it.
    pub proxy_status: Option<serde_json::Value>,
    /// First visible row of the proxy status overlay.
    pub proxy_scroll: u16,
    /// A background panel refresh, not a user command. It keeps the scroll
    /// position and does not reopen a closed panel.
    pub proxy_polling: bool,
    pub queued: VecDeque<QueuedPrompt>,
    pub question: Option<crate::question::Form>,
    /// Waits for the event loop to hand it to the desktop worker.
    pub desktop_requests: Vec<crate::clipboard::DesktopRequest>,
    /// Screen rectangle painted by the question form in the last frame.
    pub question_area: std::cell::Cell<Option<ratatui::layout::Rect>>,
    pub approval: Option<spore_protocol::ApprovalRequest>,
    /// Highlighted choice of the approval prompt, an index into
    /// `APPROVAL_CHOICES`. It resets to the first choice for every request.
    pub approval_cursor: usize,
    /// Screen rectangle painted by the approval prompt in the last frame.
    pub approval_area: std::cell::Cell<Option<ratatui::layout::Rect>>,
    pub tasks: Option<spore_protocol::tasks::Board>,
    pub show_tasks: bool,
    pub task_scroll: u16,
    /// Latest durable goal returned by `/goal` commands.
    pub goal: Option<Value>,
    /// Sanitized account metadata from the latest AccountsState event.
    pub accounts: Vec<AccountSummary>,
    /// Live quota windows of the active account, from the last usage fetch.
    /// The status line shows 5h and 7d from here before the snapshot summary.
    pub quota: Option<crate::usage_panel::ActiveQuota>,
    /// Every account from the usage replies, with its last known windows.
    pub usage_accounts: Vec<spore_protocol::UsageAccount>,
    pub agents: Vec<AgentRow>,
    /// Running background jobs in the current session, from `JobsState`.
    pub running_jobs: usize,
    /// Running services in the current session, from `JobsState`.
    pub running_services: usize,
    pub skills: Vec<completion::SkillSpec>,
    pub show_agents: bool,
    pub agent_scroll: u16,
    pub transcript_scroll: u16,
    /// Highest offset accepted by the last live-transcript render. The renderer
    /// clamps oversized requests here so the next keypress moves from the real
    /// top rather than a sentinel. Cell keeps rendering read-only.
    pub transcript_max_scroll: std::cell::Cell<u16>,
    /// Same bound for a selected durable page.
    pub page_max_scroll: std::cell::Cell<u16>,
    /// Content bottom the last hold ran with. New rows are measured against it
    /// so a reader keeps the same lines on screen while output arrives. `None`
    /// until the first frame reports a bound.
    pub transcript_anchor: Option<u16>,
    /// Per-block collapse overrides and the latest visible header hit rects.
    pub blocks: sections::Blocks,
    /// Rectangle the last frame painted the scroll hint in, when it painted one.
    /// A click there returns the reader to the last line.
    pub scroll_hint: std::cell::Cell<Option<ratatui::layout::Rect>>,
    /// Transcript body painted by the last frame.
    pub transcript_area: std::cell::Cell<Option<ratatui::layout::Rect>>,
    /// Content rows scrolled off the top of the transcript body last frame.
    pub transcript_view: std::cell::Cell<usize>,
    /// Native-graphics flags the last transcript frame was painted with, so a
    /// copy renders the same rows the reader saw.
    pub transcript_native: std::cell::Cell<bool>,
    pub transcript_native_attachments: std::cell::Cell<bool>,
    pub transcript_alternate: std::cell::Cell<bool>,
    /// Copy-only Markdown targets refreshed on every frame.
    pub(crate) link_hits: RefCell<Vec<links::LinkHit>>,
    /// Cached block list keyed by a cheap transcript signature. Scrolling does
    /// not reconstruct sections/fingerprints on every frame.
    pub(crate) block_cache: RefCell<Option<(u64, Rc<Vec<sections::Block>>)>>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// Route (`provider/model`) the cache-hit rate is measured for.
    pub cache_route: String,
    /// Session totals at the last route change. The hit rate counts only usage
    /// after this point, so a new model starts again from `-%`.
    pub cache_base: (u64, u64, u64),
    /// True after a route change, so the footer shows `-%` until new usage.
    pub cache_reset: bool,
    /// Measured context size of the latest regular provider request.
    pub context_tokens: u64,
    pub interaction_output_start: u64,
    /// Measured context size when the current interaction started.
    pub interaction_context_start: u64,
    /// Session whose one-time automatic-resume notice was already shown.
    pub(crate) auto_resume_notice: Option<String>,
    /// Session whose one-time read-only host-inspection notice was shown.
    pub(crate) read_only_host_notice: Option<String>,
    /// In-flight tool ids and names, bounded to [`MAX_TRACKED_TOOLS`]. Cleared
    /// when the conversation or session changes.
    pub(crate) tool_names: BTreeMap<String, String>,
    /// Number of transcript entries the renderer keeps. It starts at
    /// [`TRANSCRIPT_WINDOW`] and doubles when scrolling reaches the top, so
    /// older turns stay reachable in a long interaction.
    pub(crate) transcript_window: usize,
    /// When the newest notice stops showing. Notices are transient by design.
    pub(crate) notice_deadline: Option<std::time::Instant>,
    /// Manual summary activity has its own clock and survives turn events.
    pub(crate) manual_compaction_started: Option<std::time::Instant>,
    /// Current manual summary phase reported by the host.
    pub(crate) manual_compaction_stage: Option<String>,
    /// Turn-owned summary activity, kept separate from manual compaction.
    pub(crate) turn_compaction_started: Option<std::time::Instant>,
    /// Current turn-owned summary phase reported by the host.
    pub(crate) turn_compaction_stage: Option<String>,
    pub(crate) sequence: u64,
    /// Prompts submitted by this client. A page response captured before a
    /// later submission describes output the new turn already replaced.
    pub submissions: u64,
    /// Set by the replacement server's greeting: the client must initialize
    /// again so a fresh snapshot rebuilds the transcript.
    pub reinitialize: bool,
}

impl ClientState {
    /// Directory for images owned by the current session. It is derived only
    /// from the snapshot; an incomplete or invalid identity yields `None` so
    /// callers can fall back to workspace storage.
    pub fn session_images_dir(&self) -> Option<PathBuf> {
        let state_dir = self.snapshot["state_dir"].as_str()?;
        let session = self.snapshot["session"].as_str()?;
        if state_dir.is_empty() || state_dir.contains('\0') || !valid_session_id(session) {
            return None;
        }
        Some(
            Path::new(state_dir)
                .join("sessions")
                .join(session)
                .join("images"),
        )
    }
    /// Registry file for the main session named by `snapshot`.
    fn detached_pages_path(&self, snapshot: &Value) -> Option<PathBuf> {
        let state_dir = snapshot["state_dir"].as_str()?;
        let session = snapshot["session"].as_str()?;
        if state_dir.is_empty() || state_dir.contains('\0') || !valid_session_id(session) {
            return None;
        }
        Some(
            Path::new(state_dir)
                .join("sessions")
                .join(session)
                .join(DETACHED_FILE),
        )
    }
    /// Restore the detached-page registry saved for the snapshot's session.
    /// Missing, oversized, unsafe, or corrupt files yield an empty registry.
    pub fn load_detached_pages(&mut self, snapshot: &Value) {
        self.pages.detached_pages.clear();
        let Some(path) = self.detached_pages_path(snapshot) else {
            return;
        };
        let Ok(Some(bytes)) = persistence::read_private_bytes(&path, MAX_DETACHED_FILE_BYTES)
        else {
            return;
        };
        let Ok(file) = serde_json::from_slice::<DetachedFileIn>(&bytes) else {
            return;
        };
        if file.version != DETACHED_FILE_VERSION {
            return;
        }
        let mut restored = file
            .pages
            .into_iter()
            .filter_map(restored_detached_page)
            .collect::<Vec<_>>();
        while restored.len() > pages::MAX_DETACHED_PAGES {
            restored.remove(0);
        }
        self.pages.detached_pages = restored;
    }
    /// Persist the registry beside the main session's journals. Only entries
    /// whose side page arrived are saved, and a write failure is ignored so a
    /// read-only or full state directory never breaks the TUI.
    pub fn save_detached_pages(&self) {
        let Some(path) = self.detached_pages_path(&self.snapshot) else {
            return;
        };
        let mut entries = self
            .pages
            .detached_pages
            .iter()
            .filter(|entry| entry.index.is_some())
            .collect::<Vec<_>>();
        if entries.len() > pages::MAX_DETACHED_PAGES {
            entries.drain(..entries.len() - pages::MAX_DETACHED_PAGES);
        }
        let file = DetachedFile {
            version: DETACHED_FILE_VERSION,
            pages: entries,
        };
        let Ok(bytes) = serde_json::to_vec(&file) else {
            return;
        };
        if bytes.len() > MAX_DETACHED_FILE_BYTES {
            return;
        }
        let _ = persistence::write_private_atomic(&path, &bytes);
    }
    /// A durable page is selected instead of the live transcript.
    pub fn page_selected(&self) -> bool {
        self.pages.text.is_some() && (!self.pages.follow_latest || !self.busy)
    }
    /// Remove and return the most recently queued follow-up so the composer can
    /// edit it again. Older queued messages keep their order. The attachments
    /// travel with it, so a recalled image is still attached.
    pub fn recall_queued(&mut self) -> Option<QueuedPrompt> {
        self.queued.pop_back()
    }
    /// Drop the mouse highlight. Terminal cells are screen positions, not
    /// content: once rows scroll or text changes, the same cells cover other
    /// text, so the highlight is dropped instead of staying put.
    pub fn clear_selection(&mut self) {
        self.selection = None;
        self.transcript_selection = None;
    }
    pub fn move_transcript_caret(&mut self, dx: i16, dy: isize) {
        let Some(area) = self.transcript_area.get().filter(|area| !area.is_empty()) else {
            return;
        };
        let top = self.transcript_view.get();
        let last = top + usize::from(area.height) - 1;
        let (x, y) = self.transcript_caret.unwrap_or((0, top));
        let x = x.saturating_add_signed(dx).min(area.width - 1);
        let y = y.clamp(top, last).saturating_add_signed(dy);
        let y = if y < top && self.scrolled_back() < self.max_scroll() {
            self.scroll_up(1);
            y
        } else if y > last && self.scrolled_back() > 0 {
            self.scroll_down(1);
            y
        } else {
            y.clamp(top, last)
        };
        let point = (x, y);
        self.transcript_caret = Some(point);
        if let Some((_, end)) = &mut self.transcript_selection {
            *end = point;
        }
    }

    /// A click on the output focuses it and puts the caret under the pointer.
    /// A click anywhere else returns focus to the composer.
    pub fn focus_transcript_at(&mut self, column: u16, row: u16) -> Option<(u16, usize)> {
        let cell = self.transcript_cell(column, row);
        self.transcript_focused = cell.is_some();
        if let Some(point) = cell {
            self.transcript_caret = Some(point);
        }
        cell
    }

    /// Convert a screen cell inside the transcript body to a content cell.
    pub fn transcript_cell(&self, column: u16, row: u16) -> Option<(u16, usize)> {
        let area = self.transcript_area.get()?;
        if column < area.x || column >= area.right() || row < area.y || row >= area.bottom() {
            return None;
        }
        Some((
            column - area.x,
            self.transcript_view.get() + (row - area.y) as usize,
        ))
    }
    /// Convert a transcript content cell to the screen cell that shows it.
    /// `None` when the cell is scrolled out of the body.
    pub fn transcript_screen(&self, cell: (u16, usize)) -> Option<(u16, u16)> {
        let area = self.transcript_area.get()?;
        let row = cell.1.checked_sub(self.transcript_view.get())?;
        if row >= area.height as usize {
            return None;
        }
        Some((
            area.x.saturating_add(cell.0),
            area.y.saturating_add(row as u16),
        ))
    }
    /// Content cell under a screen point, clamped to the transcript body so a
    /// drag past the edge keeps extending to the first or last visible row.
    pub fn transcript_cell_clamped(&self, column: u16, row: u16) -> Option<(u16, usize)> {
        let area = self.transcript_area.get()?;
        if area.width == 0 || area.height == 0 {
            return None;
        }
        if self.transcript_cell(column, row).is_some() {
            return self.transcript_cell(column, row);
        }
        let column = column.clamp(area.x, area.right().saturating_sub(1)) - area.x;
        let row = row.clamp(area.y, area.bottom().saturating_sub(1)) - area.y;
        Some((column, self.transcript_view.get() + row as usize))
    }
    fn active_scroll_mut(&mut self) -> &mut u16 {
        if self.page_selected() {
            &mut self.pages.scroll
        } else {
            &mut self.transcript_scroll
        }
    }
    /// Last rendered scroll bound for the active view. Zero means the content
    /// fits (or has not rendered yet).
    pub fn max_scroll(&self) -> u16 {
        if self.page_selected() {
            self.page_max_scroll.get()
        } else {
            self.transcript_max_scroll.get()
        }
    }
    /// Rows the active view is scrolled back from the last line. Zero means the
    /// reader is on the newest content, so there is nowhere to jump.
    pub fn scrolled_back(&self) -> u16 {
        if self.page_selected() {
            self.pages.scroll
        } else {
            self.transcript_scroll
        }
    }
    /// True when a click at `(column, row)` lands on the scroll hint drawn by the
    /// last frame. The hint is the shortest way back to the last line.
    pub fn scroll_hint_at(&self, column: u16, row: u16) -> bool {
        self.scroll_hint.get().is_some_and(|area| {
            column >= area.x && column < area.right() && row >= area.y && row < area.bottom()
        })
    }
    /// Scroll the current page to its first line. The renderer clamps the
    /// over-large value to the real content height.
    pub fn scroll_page_top(&mut self) {
        // The renderer keeps only the newest entries, so the first rendered
        // line is not the first line of a long interaction. Grow the window
        // back to the question that opened it, otherwise the jump stops at the
        // oldest entry the window happens to hold and the prompt stays hidden.
        if !self.page_selected()
            && let Some(prompt) = self.entries.iter().rposition(|entry| entry.role == "user")
        {
            let needed = self.entries.len().saturating_sub(prompt);
            self.transcript_window = self.transcript_window.max(needed);
        }
        *self.active_scroll_mut() = u16::MAX;
    }
    /// Scroll the current page back to its latest line.
    pub fn scroll_page_bottom(&mut self) {
        *self.active_scroll_mut() = 0;
    }
    /// Hold the reading position while new output arrives off the last line.
    /// The live offset counts rows back from the last line, so fresh rows shift
    /// the visible lines up. Growing the offset by the same amount keeps them
    /// still. A reader on the last line keeps following the output.
    pub fn hold_transcript_position(&mut self) {
        let bottom = self.transcript_max_scroll.get();
        if let Some(anchor) = self.transcript_anchor
            && !self.page_selected()
            && self.transcript_scroll > 0
        {
            let grown = bottom.saturating_sub(anchor);
            self.transcript_scroll = self.transcript_scroll.saturating_add(grown).min(bottom);
        }
        self.transcript_anchor = Some(bottom);
    }
    /// Load a page the server returned. When the page replaces the live view
    /// of a reader who scrolled back, the page keeps that offset from the last
    /// line. A new page starts at the end, so without this the reader would
    /// jump to the end of the answer when the turn saves its page.
    pub fn load_page(
        &mut self,
        value: &Value,
        follow_latest: bool,
        session: Option<String>,
    ) -> Result<(), &'static str> {
        let held = if self.page_selected() {
            0
        } else {
            self.transcript_scroll
        };
        self.pages.load_from(value, follow_latest, session)?;
        if held > 0 && self.page_selected() && self.pages.scroll == 0 {
            self.pages.scroll = held;
        }
        Ok(())
    }
    /// Move the current viewport up by a fixed number of transcript rows.
    /// Oversized sentinels from `scroll_page_top` collapse to the real bound
    /// first, so one press moves one increment instead of staying pinned.
    pub fn scroll_up(&mut self, lines: u16) {
        let max = self.max_scroll();
        let current = *self.active_scroll_mut();
        // Only a press at the current top reveals older entries; otherwise the
        // viewport moves by one increment.
        if current.min(max) >= max && max > 0 && self.widen_transcript_window() {
            *self.active_scroll_mut() = u16::MAX;
            return;
        }
        *self.active_scroll_mut() = current.min(max).saturating_add(lines).min(max);
    }
    /// Transcript entries the renderer keeps for the live view.
    pub fn transcript_window(&self) -> usize {
        self.transcript_window.max(TRANSCRIPT_WINDOW)
    }
    /// Double the rendered transcript window when older entries exist.
    /// Returns true when the window grew and the view must re-render.
    fn widen_transcript_window(&mut self) -> bool {
        let current = self.transcript_window();
        if current >= self.entries.len() {
            return false;
        }
        self.transcript_window = current.saturating_mul(2).min(self.entries.len());
        true
    }
    /// Move the current viewport down by a fixed number of transcript rows.
    pub fn scroll_down(&mut self, lines: u16) {
        let max = self.max_scroll();
        let scroll = self.active_scroll_mut();
        *scroll = (*scroll).min(max).saturating_sub(lines);
    }
    /// One wheel notch reveals older output; the opposite notch returns.
    pub fn wheel_up(&mut self) {
        self.scroll_up(3);
    }
    pub fn wheel_down(&mut self) {
        self.scroll_down(3);
    }
    /// Expand or collapse every tool-like block. A global toggle clears
    /// per-block choices so all blocks agree afterwards.
    pub fn toggle_all_blocks(&mut self) {
        self.preferences.tool_details = !self.preferences.tool_details;
        self.blocks.clear_overrides();
    }
    /// Toggle the newest collapsible block. Returns false when the page has
    /// none, so the caller can explain the shortcut instead of failing silent.
    pub fn toggle_last_block(&mut self) -> bool {
        let default = self.preferences.tool_details;
        let blocks = self.section_blocks_shared();
        let Some(block) = blocks
            .iter()
            .rev()
            .find(|block| block.section.collapsible())
        else {
            return false;
        };
        self.blocks.focus(&block.id);
        self.blocks.toggle(&block.id, default);
        true
    }
    /// Toggle the focused collapsible block. Returns `None` when the pointer has
    /// not focused a live block, so the caller can fall back to a global toggle.
    pub fn toggle_focused_block(&mut self) -> Option<bool> {
        let default = self.preferences.tool_details;
        let id = self.blocks.focused()?;
        if !self
            .section_blocks_shared()
            .iter()
            .any(|block| block.id == id && block.section.collapsible())
        {
            self.blocks.clear_focus();
            return None;
        }
        Some(self.blocks.toggle(&id, default))
    }
    /// Update block focus from a pointer position without scheduling a redraw.
    pub fn focus_block_at(&mut self, column: u16, row: u16) -> bool {
        self.blocks.focus_at(column, row).is_some()
    }
    /// Toggle the block whose header contains a terminal cell.
    pub fn toggle_block_at(&mut self, column: u16, row: u16) -> Option<bool> {
        let default = self.preferences.tool_details;
        self.blocks.toggle_at(column, row, default)
    }
    fn working_phase(&self) -> String {
        if self.cancellation_requested {
            return "Cancelling".into();
        }
        if self.approval.is_some() {
            return "Waiting for Approval".into();
        }
        if let Some(tool) = self.status.strip_prefix("Running ") {
            return format!("Running Tool ({tool})");
        }
        match self.status.as_str() {
            "Model running" | "Waiting for model" | "Queued" => "Waiting for Model",
            "Thinking" => "Thinking",
            "Receiving model output" => "Responding",
            "Tool completed" => "Tool Completed",
            "Tool failed" => "Tool Failed",
            "Skill loaded" => "Tool Completed (Skill Loaded)",
            "Compacting context" => "Compacting Context",
            other => other,
        }
        .to_owned()
    }

    pub fn is_compacting(&self) -> bool {
        self.manual_compaction_started.is_some() || self.turn_compaction_started.is_some()
    }

    /// Current compaction phase reported by the host, when one is active.
    pub fn compaction_stage(&self) -> Option<&str> {
        if self.manual_compaction_started.is_some() {
            self.manual_compaction_stage.as_deref()
        } else {
            self.turn_compaction_stage.as_deref()
        }
    }

    pub fn working_status(&self, now: std::time::Instant) -> String {
        // The clock may not have started yet (turn start not received, or a
        // reattached turn); the phase still shows with a zero clock.
        if self.busy || self.is_compacting() {
            let phase = self.working_phase();
            // A turn that runs beside a compaction keeps its own clock.
            let compaction_started = self
                .manual_compaction_started
                .or(self.turn_compaction_started);
            let elapsed = compaction_started
                .filter(|_| !self.busy || phase == "Compacting Context")
                .map_or_else(
                    || self.activity.elapsed(now),
                    |started| now.saturating_duration_since(started),
                );
            let theme = crate::theme::Theme::current(self.preferences.colors);
            let frames = if theme.ascii {
                ["|", "/", "-", "\\"]
            } else {
                ["⠋", "⠙", "⠹", "⠸"]
            };
            let hint = if self.cancel_prompt {
                " | Esc again to interrupt"
            } else {
                ""
            };
            // "Working - " marks active model or tool work only. Waiting,
            // retry, approval, and cancel phases show the bare phase.
            let active = [
                "Waiting for Model",
                "Thinking",
                "Responding",
                "Running Tool",
                "Tool ",
                "Compacting",
            ]
            .iter()
            .any(|name| phase.starts_with(name));
            let spinner = frames[((elapsed_or_wall(now, elapsed) / 250) % 4) as usize];
            let elapsed = crate::activity::format_elapsed(elapsed);
            let status = if phase == "Compacting Context" && self.is_compacting() {
                let stage = self
                    .compaction_stage()
                    .map(|stage| format!(" ({stage})"))
                    .unwrap_or_default();
                format!("Compacting Context{stage} - {elapsed}")
            } else if active && self.activity.started() {
                format!("Working - {elapsed} - {phase}")
            } else if active {
                format!("Working - {phase}")
            } else if self.activity.started() {
                format!("{phase} | {elapsed}")
            } else {
                phase
            };
            format!("{spinner} {status}{hint}")
        } else {
            self.status.clone()
        }
    }
    /// Handle Esc after modal and completion handlers. Never change the draft.
    /// Return true only when a second press requests cancellation.
    pub fn composer_escape(&mut self, guard: &mut crate::CancelGuard, now_ms: u64) -> bool {
        if !self.can_cancel() {
            self.cancel_prompt = false;
            guard.reset();
            return false;
        }
        let cancel = guard.press(now_ms, self.active_turn.as_deref());
        self.cancel_prompt = !cancel;
        cancel
    }
    /// A turn or a compaction runs, so a cancel request has a target.
    pub fn can_cancel(&self) -> bool {
        self.busy || self.is_compacting()
    }
    pub(crate) fn compaction_answered(&mut self) {
        self.manual_compaction = false;
        self.manual_compaction_started = None;
        self.manual_compaction_stage = None;
        // A turn owns its own compaction status, for example when the server
        // refuses `/compact` during an automatic one.
        if !self.busy {
            self.cancellation_requested = false;
            self.cancel_prompt = false;
            self.status = if self.is_compacting() {
                "Compacting context".into()
            } else {
                "Ready".into()
            };
        }
    }
    pub fn request_cancellation(&mut self) {
        self.cancellation_requested = true;
        self.cancel_prompt = false;
        self.status = "Cancellation requested".into();
    }
    pub fn disconnected(&mut self) {
        self.manual_compaction_started = None;
        self.manual_compaction_stage = None;
        self.turn_compaction_started = None;
        self.turn_compaction_stage = None;
        self.manual_compaction = false;
        self.activity.finish(std::time::Instant::now());
        self.busy = false;
        self.cancel_prompt = false;
        self.cancellation_requested = false;
        self.status = "Disconnected".into();
        self.question = None;
        self.tool_names.clear();
    }
    /// Number of in-flight tool ids retained for result classification.
    pub fn tracked_tools(&self) -> usize {
        self.tool_names.len()
    }
    fn track_tool(&mut self, id: &str, name: &str) {
        if !self.tool_names.contains_key(id)
            && self.tool_names.len() >= MAX_TRACKED_TOOLS
            && let Some(oldest) = self.tool_names.keys().next().cloned()
        {
            self.tool_names.remove(&oldest);
        }
        self.tool_names.insert(id.to_owned(), name.to_owned());
    }
    /// Show a steering message as soon as it is sent, so the text never
    /// disappears while the engine waits for the next model request.
    pub fn steering_sent(&mut self, id: &str, text: &str) {
        let marker = steering_marker(id);
        if self
            .entries
            .iter()
            .any(|entry| entry.tool_id.as_deref() == Some(marker.as_str()))
        {
            return;
        }
        self.entries.push(Entry {
            role: "steering".into(),
            text: sanitize(text),
            turn: None,
            tool_id: Some(marker),
            images: Vec::new(),
        });
    }
    pub fn note(&mut self, text: impl Into<String>) {
        // Automatic notices stay in the strip and never become command output.
        self.command_note = None;
        self.notes.push_back(sanitize(&text.into()));
        while self.notes.len() > 20 {
            self.notes.pop_front();
        }
        self.notice_deadline = Some(std::time::Instant::now() + NOTICE_TTL);
    }
    /// Deadline for the newest notice, when one is showing.
    pub fn notice_deadline(&self) -> Option<std::time::Instant> {
        self.notice_deadline
    }
    /// Drop an expired notice. Returns true when the strip changed and the
    /// caller must redraw.
    pub fn expire_notices(&mut self, now: std::time::Instant) -> bool {
        let Some(deadline) = self.notice_deadline else {
            return false;
        };
        if now < deadline {
            return false;
        }
        self.notice_deadline = None;
        self.notes.clear();
        true
    }
    /// Save an explicit user command result as a blue local block, even if short.
    /// Use `note` for automatic notices and composer feedback instead.
    pub fn command_note(&mut self, text: impl Into<String>) {
        let text = sanitize(&text.into());
        self.help_scroll = None;
        self.help_search = None;
        self.record_command_output(&text);
        self.entries.push(Entry {
            role: "command".into(),
            text: text.clone(),
            turn: None,
            tool_id: None,
            images: Vec::new(),
        });
        if text.lines().count() > 1 || text.chars().count() > 160 {
            self.command_note = None;
            return;
        }
        let mut note = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if note.chars().count() > MAX_COMMAND_NOTE_CHARS {
            note = note
                .chars()
                .take(MAX_COMMAND_NOTE_CHARS.saturating_sub(1))
                .collect();
            note.push('…');
        }
        self.command_note = Some(note);
    }
    /// Show a command result in the local transcript.
    pub fn command_block(&mut self, text: impl Into<String>) {
        self.command_note(text);
    }
    /// Show a host-written block in the transcript. The text is bounded and
    /// sanitized here, and it never becomes model context.
    pub fn local_block(&mut self, kind: &str, text: impl Into<String>) {
        let text = sanitize(&text.into());
        let role = if kind == "job" { "job" } else { "command" };
        self.help_scroll = None;
        self.help_search = None;
        self.entries.push(Entry {
            role: role.into(),
            text,
            turn: None,
            tool_id: None,
            images: Vec::new(),
        });
        self.command_note = None;
    }
    pub fn submitted(&mut self, text: &str) {
        self.submitted_with(text, &[]);
    }
    /// Mark the live view as a detached side question until the next normal
    /// submission or the server's page state confirms it.
    pub fn mark_detached(&mut self) {
        self.pages.detached = true;
    }
    pub fn submitted_with(&mut self, text: &str, images: &[String]) {
        self.advance_live_commands();
        self.busy = true;
        self.submissions = self.submissions.saturating_add(1);
        self.cancel_prompt = false;
        self.cancellation_requested = false;
        self.command_note = None;
        self.clear_selection();
        self.interaction_output_start = self.output_tokens;
        self.interaction_context_start = self.context_tokens;
        self.entries.clear();
        self.active_turn = None;
        self.tool_names.clear();
        self.transcript = Transcript::default();
        // A new turn always returns to the live transcript. Staying on an
        // older page hid both the new prompt and any skill/tool sections.
        self.pages.prompt_id = None;
        self.pages.text = None;
        self.pages.index = None;
        self.pages.detached = false;
        self.pages.session = None;
        self.pages.view_detached = None;
        self.pages.origin = None;
        self.pages.sections.clear();
        self.pages.offset = 0;
        self.pages.next_offset = None;
        self.pages.follow_latest = true;
        self.pages.scroll = 0;
        self.activity = activity::Activity::default();
        self.blocks.clear_focus();
        self.entries.push(Entry {
            role: "user".into(),
            text: text.into(),
            turn: None,
            tool_id: None,
            images: images.to_vec(),
        });
        self.status = "Waiting for model".into();
    }
    /// Start a continuation of the detached page on screen. The side page and
    /// its context stay put while the answer is written in the same session.
    pub fn continuing_detached(&mut self) {
        self.busy = true;
        self.submissions = self.submissions.saturating_add(1);
        self.cancel_prompt = false;
        self.cancellation_requested = false;
        self.note("Continuing detached context...");
        self.clear_selection();
        self.interaction_output_start = self.output_tokens;
        self.interaction_context_start = self.context_tokens;
        self.status = "Waiting for model".into();
        self.active_turn = None;
        self.activity = activity::Activity::default();
    }
    fn accept_snapshot_pages(&mut self, snapshot: &Value) {
        // A page another session owns is unreachable once the identity changes.
        let session = snapshot["session"].as_str().unwrap_or_default();
        if self.snapshot["session"].as_str().unwrap_or_default() != session {
            self.pages.pending_detached = None;
            self.pages.pending_detached_page = None;
            self.pages.view_detached = None;
            self.pages.session = None;
            self.pages.origin = None;
        }
        let Some(total) = snapshot["page_count"].as_u64() else {
            return;
        };
        let total = total as usize;
        self.pages.main_total = total;
        if self.pages.session.is_none() {
            self.pages.total = total;
            if self.pages.follow_latest
                && let Ok(page) =
                    serde_json::from_value::<spore_protocol::Page>(snapshot["page"].clone())
            {
                self.pages.confirm(&page, total);
            }
        }
    }

    pub fn accept_snapshot(&mut self, snapshot: Value) {
        let session = snapshot["session"].as_str().unwrap_or_default();
        if snapshot["auto_resumed"] == true
            && self.snapshot["auto_resumed"] != true
            && self.auto_resume_notice.as_deref() != Some(session)
        {
            self.auto_resume_notice = Some(session.into());
            self.note("Session auto resumed; use /new to start fresh.");
        }
        if snapshot["read_only_host"] == true
            && self.read_only_host_notice.as_deref() != Some(session)
        {
            self.read_only_host_notice = Some(session.into());
            let reason = snapshot["read_only_reason"]
                .as_str()
                .map(sanitize)
                .map(|reason| reason.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|reason| !reason.is_empty())
                .unwrap_or_else(|| "read-only mode is enforced".into());
            self.note(format!(
                "Read-only host inspection: {reason}. Backend none; inspect/read only; ACT, edits, shell, jobs, and delegation are unavailable."
            ));
        }
        if self.snapshot["session"] != snapshot["session"] {
            self.manual_compaction = false;
            self.manual_compaction_started = None;
            self.manual_compaction_stage = None;
            self.turn_compaction_started = None;
            self.turn_compaction_stage = None;
            self.cancellation_requested = false;
            self.cancel_prompt = false;
            if !self.busy {
                self.status = "Ready".into();
            }
            self.context_tokens = 0;
            self.interaction_context_start = 0;
            self.cache_route.clear();
            self.cache_base = (0, 0, 0);
            self.cache_reset = false;
            self.pages = pages::Pager::default();
            self.load_detached_pages(&snapshot);
            self.detached_turn = None;
            self.question = None;
            self.tasks = None;
            self.show_tasks = false;
            self.task_scroll = 0;
            self.proxy_status = None;
            self.proxy_scroll = 0;
            self.tool_names.clear();
            self.running_jobs = 0;
            self.running_services = 0;
            self.activity = activity::Activity::default();
            if !self.busy {
                self.status = "Ready".into();
            }
        }
        self.input_tokens = snapshot["usage"]["input_tokens"].as_u64().unwrap_or(0);
        self.output_tokens = snapshot["usage"]["output_tokens"].as_u64().unwrap_or(0);
        self.cache_read_tokens = snapshot["usage"]["cache_read_tokens"].as_u64().unwrap_or(0);
        self.cache_write_tokens = snapshot["usage"]["cache_write_tokens"]
            .as_u64()
            .unwrap_or(0);
        self.context_tokens = snapshot["context_used"].as_u64().unwrap_or(0);
        self.agents = snapshot["delegation"]["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|agent| AgentRow {
                id: agent["id"].as_str().unwrap_or_default().into(),
                task: agent["task"].as_str().unwrap_or_default().into(),
                status: agent["status"].as_str().unwrap_or_default().into(),
                started: agent["started"].as_u64().unwrap_or(0),
                output: agent["output"].as_str().unwrap_or_default().into(),
                error: agent["error"].as_str().map(Into::into),
            })
            .collect();
        if self.agents.is_empty() {
            self.show_agents = false;
        }
        self.skills = parse_skills(&snapshot);
        let entries = snapshot_entries(&snapshot);
        // A snapshot also arrives mid-turn, for operator changes such as the
        // mode, the approval policy, or applied settings. The live entries own
        // the streaming answer and its thinking blocks, and the durable history
        // already covers everything before this turn, so replacing them would
        // blank the rest of the turn until a page load re-rendered it.
        // A rebuild also loses formatted tool blocks, because history keeps the
        // raw tool text and no tool call. Replace only an empty transcript or a
        // different session.
        let session_changed = self.snapshot["session"] != snapshot["session"];
        if !self.busy && (self.entries.is_empty() || session_changed) {
            self.entries = entries;
        }
        self.accept_snapshot_pages(&snapshot);
        self.snapshot = snapshot;
        self.select_quota();
        if session_changed {
            self.load_command_output();
        }
        if let Some(active) = self.snapshot["compacting"].as_bool()
            && (active || self.is_compacting())
        {
            self.on_context_compaction("", active, None);
        }
        self.track_cache_route();
    }
    /// Restart the cache-hit rate when the active provider or model changes.
    pub fn track_cache_route(&mut self) {
        let route = format!(
            "{}/{}",
            self.snapshot["provider"].as_str().unwrap_or_default(),
            self.snapshot["model"].as_str().unwrap_or_default()
        );
        if self.cache_route == route {
            return;
        }
        if !self.cache_route.is_empty() {
            self.cache_base = (
                self.cache_read_tokens,
                self.cache_write_tokens,
                self.input_tokens,
            );
            self.cache_reset = true;
        }
        self.cache_route = route;
    }
    /// Move the turn's answer row to the end of the transcript.
    fn move_answer_last(&mut self, turn: &str) {
        if let Some(index) = self.entries.iter().position(|entry| {
            entry.turn.as_deref() == Some(turn)
                && matches!(entry.role.as_str(), "assistant" | "error")
        }) && index + 1 < self.entries.len()
        {
            let answer = self.entries.remove(index);
            self.entries.push(answer);
        }
    }
    fn on_text_delta(&mut self, turn: &str, text: &str) {
        if self.pages.stream_delta(turn, text, false) {
            return;
        }
        if self.side_turn.as_deref() == Some(turn) {
            return;
        }
        self.status = "Receiving model output".into();
        self.transcript.delta(turn, text);
        // Move the turn-start answer placeholder when text arrives, rather than
        // waiting until completion to put it below tools.
        self.move_answer_last(turn);
    }
    fn on_reasoning_delta(&mut self, turn: String, text: String) {
        if self.pages.stream_delta(&turn, &text, true) {
            return;
        }
        if self.side_turn.as_deref() == Some(turn.as_str()) {
            return;
        }
        self.status = "Thinking".into();
        // Thinking belongs to the current phase. A tool call ends the phase, so
        // later reasoning starts a fresh block after that tool instead of
        // mutating the block above it.
        if let Some(entry) = self.entries.last_mut().filter(|entry| {
            entry.role == "thinking" && entry.turn.as_deref() == Some(turn.as_str())
        }) {
            entry.text.push_str(&text);
        } else {
            self.entries.push(Entry {
                role: "thinking".into(),
                text,
                turn: Some(turn),
                tool_id: None,
                images: Vec::new(),
            });
        }
    }
    /// Remove a prompt that the server withdrew after a quick cancellation.
    /// A following state snapshot owns the remaining durable history.
    fn on_prompt_withdrawn(&mut self, turn: &str, _prompt_id: u64) {
        if let Some(index) = self.entries.iter().rposition(|entry| entry.role == "user") {
            self.entries.truncate(index);
        }
        self.entries
            .retain(|entry| entry.turn.as_deref() != Some(turn));
        self.busy = false;
        self.active_turn = None;
        self.cancel_prompt = false;
        self.cancellation_requested = false;
        self.status = "Cancelled".into();
        if self.pages.follow_latest {
            self.pages.prompt_id = None;
            self.pages.index = None;
            self.pages.text = None;
            self.pages.sections.clear();
        }
    }
    /// End a turn. Returns the final text and status for the caller.
    fn on_turn_finished(
        &mut self,
        turn: String,
        text: String,
        status: String,
        prompt_id: Option<u64>,
        elapsed_ms: Option<u64>,
    ) -> Option<(String, String)> {
        let text = if status == "failed" && text.trim().is_empty() {
            "Interaction failed without a diagnostic from the server.".to_owned()
        } else {
            text
        };
        self.pages.finish_stream(&turn, &text);
        if self.detached_turn.as_deref() == Some(turn.as_str()) {
            self.detached_turn = None;
        }
        if self.side_turn.as_deref() == Some(turn.as_str()) {
            // The detached answer now lives on its own page; nothing of it
            // belongs in the live view of the primary turn. A failure can leave
            // only a pending question, so also surface its reason as a notice.
            self.side_turn = None;
            self.entries
                .retain(|entry| entry.turn.as_deref() != Some(turn.as_str()));
            if status != "completed" && !text.is_empty() {
                self.note(format!("Side question failed: {text}"));
            }
            return Some((text, status));
        }
        self.transcript.finish(&turn, &text);
        if self.active_turn.is_some() && self.active_turn.as_deref() != Some(turn.as_str()) {
            // A detached side answer ended; the turn the composer reports is
            // still running, so keep its busy state and status.
            return Some((text, status));
        }
        self.approval = None;
        self.turn_compaction_started = None;
        self.turn_compaction_stage = None;
        self.busy = false;
        // A durable page fetched while the turn ran stops at the output it
        // already had. Keep the live entries, which own the answer, until a
        // later page load refreshes the durable view.
        if self.pages.follow_latest {
            self.pages.text = None;
            self.pages.sections.clear();
        }
        self.cancel_prompt = false;
        self.cancellation_requested = false;
        self.active_turn = None;
        self.activity.finish(std::time::Instant::now());
        self.status = if self.is_compacting() {
            "Compacting context".into()
        } else {
            status.clone()
        };
        if status == "failed" {
            self.show_failure(&turn, &text);
        }
        if let Some(index) = self.entries.iter().position(|e| {
            e.turn.as_ref() == Some(&turn) && matches!(e.role.as_str(), "assistant" | "error")
        }) {
            let answer = self.entries.remove(index);
            self.entries.push(answer);
        }
        if let (Some(prompt_id), Some(elapsed_ms)) = (prompt_id, elapsed_ms)
            && (status == "failed" || self.snapshot["page"]["prompt_id"] == prompt_id)
        {
            self.push_timer(elapsed_ms);
        }
        Some((text, status))
    }
    /// A failed turn names its reason in its finish event, and the durable page
    /// shows that reason in place of the streamed text. The live row must carry
    /// the same text, or the view stops silently and only a page reload shows
    /// why.
    fn show_failure(&mut self, turn: &str, text: &str) {
        let entry = self.entries.iter_mut().find(|entry| {
            entry.turn.as_deref() == Some(turn)
                && matches!(entry.role.as_str(), "assistant" | "error")
        });
        match entry {
            Some(entry) => {
                entry.role = "error".into();
                if !text.trim().is_empty() {
                    entry.text = text.to_owned();
                }
            }
            None if !text.trim().is_empty() => self.entries.push(Entry {
                role: "error".into(),
                text: text.to_owned(),
                turn: Some(turn.to_owned()),
                tool_id: None,
                images: Vec::new(),
            }),
            None => {}
        }
    }
    fn push_timer(&mut self, elapsed_ms: u64) {
        self.entries.push(Entry {
            role: "timer".into(),
            text: spore_protocol::timer::body(
                elapsed_ms,
                spore_protocol::timer::TimerTokens {
                    output_tokens: self
                        .output_tokens
                        .saturating_sub(self.interaction_output_start),
                    context_delta: self.context_tokens as i64
                        - self.interaction_context_start as i64,
                },
            ),
            turn: None,
            tool_id: None,
            images: Vec::new(),
        });
    }
    fn on_tool_started(&mut self, id: String, name: String, arguments: &Value) {
        self.status = format!("Running {name}");
        self.track_tool(&id, &name);
        let text = spore_protocol::preview::tool_preview(&name, arguments).unwrap_or_else(|| {
            if name == "delegate" {
                return spore_protocol::preview::delegate_call(arguments);
            }
            format!(
                "{name}{} · running",
                arguments["command"]
                    .as_str()
                    .map(|s| format!(" $ {s}"))
                    .or_else(|| arguments["path"].as_str().map(|s| format!(" {s}")))
                    .unwrap_or_default()
            )
        });
        self.entries.push(Entry {
            role: if name == "exec" { "exec" } else { "tool" }.into(),
            text,
            turn: None,
            tool_id: Some(id),
            images: Vec::new(),
        });
    }
    fn on_tool_finished(&mut self, id: String, is_error: bool, output: String) {
        let tracked = self.tool_names.remove(&id);
        // A missing ToolStarted still recognizes a verified skill body, but a
        // tracked non-resources tool never does.
        let skill = if is_error || tracked.as_deref().is_some_and(|name| name != "resources") {
            None
        } else {
            loaded_skill(&output)
        };
        if let Some((name, text)) = skill {
            self.show_loaded_skill(id, format!("{name}\n{text}"));
            return;
        }
        self.status = if is_error {
            "Tool failed"
        } else {
            "Tool completed"
        }
        .into();
        let diff_tool = matches!(tracked.as_deref(), Some("edit" | "write"));
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|e| e.tool_id.as_ref() == Some(&id))
        else {
            return;
        };
        if diff_tool {
            finish_diff_entry(entry, tracked.as_deref() == Some("edit"), is_error, &output);
        } else {
            let text = entry.text.clone();
            let (first, rest) = text.split_once('\n').unwrap_or((text.as_str(), ""));
            let name = first.strip_suffix(" · running").unwrap_or(first).to_owned();
            let output = if is_error {
                output
            } else {
                spore_protocol::preview::readable_output(
                    tracked.as_deref().unwrap_or_default(),
                    &output,
                )
                .unwrap_or(output)
            };
            let status = if is_error { "failed" } else { "completed" };
            entry.text = if rest.is_empty() {
                format!("{name} · {status}\n{output}")
            } else {
                format!("{name} · {status}\n{rest}\n{output}")
            };
            if is_error && entry.role != "exec" {
                entry.role = "error".into();
            }
        }
    }
    fn show_loaded_skill(&mut self, id: String, content: String) {
        self.status = "Skill loaded".into();
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.tool_id.as_ref() == Some(&id))
        {
            entry.role = "skill".into();
            entry.text = content;
        } else {
            self.entries.push(Entry {
                role: "skill".into(),
                text: content,
                turn: None,
                tool_id: Some(id),
                images: Vec::new(),
            });
        }
    }
    fn recover_turn_activity(&mut self, kind: &EventKind, turn: &str) {
        // Reattached clients can miss TurnStarted. Actual execution events,
        // unlike a locally queued draft, provide evidence to start the clock.
        let executing = matches!(
            kind,
            EventKind::ToolStarted { .. }
                | EventKind::TextDelta { .. }
                | EventKind::ReasoningDelta { .. }
                | EventKind::TurnElapsed { .. }
        ) || matches!(kind, EventKind::RequestStarted { purpose, .. } if purpose == "main" || purpose == "continuation");
        if executing
            && !turn.is_empty()
            && !self.transcript.is_finished(turn)
            && self
                .active_turn
                .as_deref()
                .is_none_or(|active| active == turn)
        {
            self.busy = true;
            if self.active_turn.is_none() {
                self.status = "Waiting for model".into();
            }
            if self.active_turn.is_none() || !self.activity.started() {
                self.activity.start(std::time::Instant::now());
            }
            self.active_turn = Some(turn.to_owned());
        }
    }

    fn on_page_state(&mut self, page: spore_protocol::Page, total: usize) -> Result<(), String> {
        if page.detached {
            self.pages.designate(&page, total);
            self.save_detached_pages();
            if self.pages.detached_target().is_some() {
                self.pages.read_detached_next();
                if let Some((current, shown_total, ordinal)) = self.pages.latest_detached_label() {
                    self.note(format!(
                        "Side question: Page {current}/{shown_total} - Detached [{ordinal}]."
                    ));
                }
            }
            return Ok(());
        }
        // Main counts change even while the reader shows a detached page.
        self.pages.main_total = total;
        if self.pages.session.is_none() {
            self.snapshot["page_count"] = json!(total);
            self.snapshot["page"] = serde_json::to_value(&page).map_err(|e| e.to_string())?;
            self.pages.total = total;
            if self.pages.follow_latest {
                self.pages.confirm(&page, total);
                self.attach_live_execs();
                self.attach_live_commands();
            }
        }
        Ok(())
    }

    fn discard_response(&mut self, turn: &str, text_bytes: usize, reasoning_bytes: usize) {
        self.pages.discard_stream(turn, text_bytes, reasoning_bytes);
        self.transcript.discard(turn, text_bytes);
        let mut remaining = reasoning_bytes;
        for entry in self
            .entries
            .iter_mut()
            .rev()
            .filter(|entry| entry.role == "thinking" && entry.turn.as_deref() == Some(turn))
        {
            if remaining == 0 {
                break;
            }
            let removed = remaining.min(entry.text.len());
            let mut keep = entry.text.len() - removed;
            while !entry.text.is_char_boundary(keep) {
                keep -= 1;
            }
            remaining = remaining.saturating_sub(entry.text.len() - keep);
            entry.text.truncate(keep);
        }
        self.entries.retain(|entry| {
            !(entry.role == "thinking"
                && entry.turn.as_deref() == Some(turn)
                && entry.text.is_empty())
        });
    }

    fn on_approval_requested(&mut self, request: spore_protocol::ApprovalRequest) {
        if request.session != self.snapshot["session"] {
            return;
        }
        let context = approval_context(&request);
        let name = if request.name.is_empty() {
            "unknown".to_owned()
        } else {
            crate::sanitize(&request.name.chars().take(64).collect::<String>())
        };
        self.note(format!("Tool approval pending{context}. Review {name} arguments in the approval dialog. Argument values are omitted from notices. Up and Down move the highlight, Enter answers the highlighted choice: Allow once, Allow and remember, or Deny. Ctrl+Y allows this call once. Ctrl+A or Ctrl+Shift+Y always allows this exact command or path. Ctrl+N, Ctrl+C, or Escape denies. The prompt waits until you answer or cancel."));
        self.approval_cursor = 0;
        self.approval = Some(request);
    }

    fn on_route(
        &mut self,
        provider: Option<String>,
        model: String,
        role: Option<String>,
        thinking: Option<String>,
        context_tokens: Option<u64>,
    ) {
        let from = self
            .snapshot
            .get("route_role")
            .and_then(|role| role.as_str())
            .filter(|role| !role.is_empty() && *role != "none")
            .map(str::to_owned);
        let from_model = self
            .snapshot
            .get("model")
            .and_then(|model| model.as_str())
            .unwrap_or_default()
            .to_owned();
        let to = role.as_deref().unwrap_or("another route");
        self.note(match from {
            Some(from) => format!(
                "Model moved from {from} ({from_model}) to {to} ({model}). The question was sent again."
            ),
            None => format!("Model moved to {to} ({model}). The question was sent again."),
        });
        self.snapshot["model"] = json!(model);
        if let Some(provider) = provider {
            self.snapshot["provider"] = json!(provider);
        }
        self.track_cache_route();
        if role.is_some() {
            self.snapshot["route_role"] = json!(role);
        }
        if thinking.is_some() {
            self.snapshot["reasoning_effort"] = json!(thinking);
        }
        // A route event changes the window immediately, before another snapshot.
        // Never leave the previous route's compaction hint next to the new one.
        self.snapshot["compact_limit"] = Value::Null;
        self.snapshot["context_limit"] = json!(context_tokens.filter(|tokens| *tokens > 0));
        if let Some(window) = context_tokens.filter(|tokens| *tokens > 0) {
            let policy = &self.snapshot["compact_policy"];
            if let (Some(percent), Some(absolute), Some(reserve)) = (
                policy["percent"].as_u64(),
                policy["absolute"].as_u64(),
                policy["reserve"].as_u64(),
            ) {
                let percent = if percent > 0 {
                    window.saturating_mul(percent) / 100
                } else {
                    u64::MAX
                };
                let absolute = if absolute > 0 { absolute } else { u64::MAX };
                let available = window.saturating_sub(reserve.min(window - 1));
                self.snapshot["compact_limit"] = json!(percent.min(absolute).min(available));
            }
        }
    }

    /// A turn that nobody submitted while a recorded goal is active: the server
    /// continued the goal on its own. A user prompt or a resume marks the client
    /// busy first, so only an idle client reaches this.
    fn automatic_goal_turn(&self) -> bool {
        !self.busy
            && self
                .goal
                .as_ref()
                .is_some_and(|goal| goal["status"] == "active")
    }

    fn on_turn_started(&mut self, turn: String) {
        // A side turn never owns the composer, even after the primary turn ends.
        if self.side_turn.as_deref() == Some(turn.as_str()) {
            return;
        }
        let primary = self.active_turn.is_none();
        if primary && self.goal_resume_page {
            self.goal_resume_page = false;
            self.submitted("Continue your goal");
        } else if primary && self.automatic_goal_turn() {
            // The server started this turn by itself. A reader who scrolled
            // back stays on the page being read, and the new page is added
            // behind it. Any other reader gets a fresh live page.
            if self.scrolled_back() > 0 {
                if self.page_selected() {
                    self.pages.follow_latest = false;
                }
            } else {
                self.submitted("Continue your goal");
            }
        }
        self.busy = true;
        if primary {
            self.cancel_prompt = false;
            self.active_turn = Some(turn.clone());
            self.activity.start(std::time::Instant::now());
            self.status = "Model running".into();
        }
        self.entries.push(Entry {
            role: "assistant".into(),
            text: String::new(),
            turn: Some(turn),
            tool_id: None,
            images: Vec::new(),
        });
    }

    fn on_question_state(
        &mut self,
        session_id: String,
        question: Option<spore_protocol::Question>,
    ) -> Result<(), String> {
        if self.snapshot["session"] != session_id {
            return Ok(());
        }
        if question
            .as_ref()
            .is_some_and(|question| question.session_id != session_id)
        {
            return Err("question session identity mismatch".into());
        }
        self.question = match question {
            Some(question) => {
                Some(crate::question::Form::new(question).map_err(|error| error.to_string())?)
            }
            None => None,
        };
        Ok(())
    }

    fn on_context_compaction(&mut self, turn: &str, active: bool, stage: Option<&str>) {
        // Side agents must not replace the primary turn's activity.
        if !turn.is_empty() && self.active_turn.as_deref() != Some(turn) {
            return;
        }
        let (started, current_stage) = if turn.is_empty() {
            (
                &mut self.manual_compaction_started,
                &mut self.manual_compaction_stage,
            )
        } else {
            (
                &mut self.turn_compaction_started,
                &mut self.turn_compaction_stage,
            )
        };
        if active {
            started.get_or_insert_with(std::time::Instant::now);
            if let Some(stage) = stage {
                *current_stage = Some(stage.into());
            }
        } else {
            *started = None;
            *current_stage = None;
        }
        self.status = if self.is_compacting() {
            "Compacting context"
        } else if self.busy {
            "Waiting for model"
        } else {
            "Ready"
        }
        .into();
    }

    #[allow(clippy::too_many_arguments)]
    fn on_compaction_report(
        &mut self,
        turn: &str,
        elapsed_ms: u64,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        reused: bool,
        fallback: bool,
        discarded: bool,
    ) {
        if !turn.is_empty() && self.active_turn.as_deref() != Some(turn) {
            return;
        }
        if discarded {
            self.note("Discarded a stale prepared context summary.");
            return;
        }
        if reused {
            self.note("Applied a prepared context summary.");
            return;
        }
        let elapsed = crate::activity::format_elapsed(std::time::Duration::from_millis(elapsed_ms));
        let cache = if cache_read_tokens > 0 {
            format!(" · cache read {cache_read_tokens}")
        } else {
            String::new()
        };
        let fallback = if fallback { " · bounded fallback" } else { "" };
        self.note(format!(
            "Context summary {elapsed} · {input_tokens} in / {output_tokens} out{cache}{fallback}"
        ));
    }

    fn on_steering_applied(&mut self, id: String, text: String) {
        self.note(format!("Steering {id} applied"));
        // Replace the submitted composer entry instead of repeating its text.
        let marker = steering_marker(&id);
        match self
            .entries
            .iter_mut()
            .find(|entry| entry.tool_id.as_deref() == Some(marker.as_str()))
        {
            Some(entry) => entry.text = text,
            None => self.entries.push(Entry {
                role: "steering".into(),
                text,
                turn: None,
                tool_id: None,
                images: Vec::new(),
            }),
        }
    }

    fn on_steering_rejected(&mut self, id: String) {
        let marker = steering_marker(&id);
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.tool_id.as_deref() == Some(marker.as_str()))
        {
            entry.role = "error".into();
        }
        self.note(format!(
            "Steering {id} was not applied before the turn ended"
        ));
    }

    fn on_request_activity(&mut self, turn: &str, activity: spore_protocol::RequestActivity) {
        if self.active_turn.as_deref() != Some(turn) {
            return;
        }
        self.status = match activity {
            spore_protocol::RequestActivity::WaitingForModel => "Waiting for model",
            spore_protocol::RequestActivity::Thinking => "Thinking",
            spore_protocol::RequestActivity::Retrying => "Retrying",
            spore_protocol::RequestActivity::SwitchingAccount => "Switching Account",
            spore_protocol::RequestActivity::SwitchingModel => "Switching Model",
        }
        .into();
    }

    fn on_request_started(&mut self, turn: &str, purpose: &str) {
        if self.busy && self.active_turn.as_deref() == Some(turn) {
            self.status = if purpose == "context_retry" {
                "Retrying"
            } else {
                "Waiting for model"
            }
            .into();
        }
    }

    fn on_tasks_state(&mut self, board: spore_protocol::tasks::Board) -> Result<(), String> {
        board.validate().map_err(|error| error.to_string())?;
        if self.snapshot["session"] == board.session_id
            && self
                .tasks
                .as_ref()
                .is_none_or(|current| current.revision <= board.revision)
        {
            self.tasks = Some(board);
        }
        Ok(())
    }

    fn on_usage(&mut self, input: u64, output: u64, cache_read: u64, cache_write: u64) {
        self.input_tokens = self.input_tokens.saturating_add(input);
        self.output_tokens = self.output_tokens.saturating_add(output);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(cache_read);
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(cache_write);
        let prompt = input.saturating_add(cache_read).saturating_add(cache_write);
        if prompt > 0 {
            self.context_tokens = prompt;
            self.snapshot["context_estimated"] = json!(false);
        }
    }

    pub fn apply(&mut self, event: Event) -> Result<Option<(String, String)>, String> {
        if event.sequence <= self.sequence {
            return Ok(None);
        }
        if event.sequence != self.sequence + 1 {
            return Err("server event sequence gap; reconnect and obtain state".into());
        }
        self.sequence = event.sequence;
        let turn = event.turn_id.unwrap_or_default();
        self.recover_turn_activity(&event.kind, &turn);
        if matches!(
            event.kind,
            EventKind::TurnStarted
                | EventKind::TurnFinished { .. }
                | EventKind::ToolFinished { .. }
                | EventKind::ExecFinished { .. }
        ) {
            self.expire_footer_git();
        }
        match event.kind {
            EventKind::ToolApprovalRequested { request } => self.on_approval_requested(request),
            EventKind::SteeringApplied { id, text, .. } => self.on_steering_applied(id, text),
            EventKind::SteeringRejected { id } => self.on_steering_rejected(id),
            EventKind::TurnElapsed { elapsed_ms } => {
                if self.busy {
                    self.activity.sample(
                        std::time::Duration::from_millis(elapsed_ms),
                        std::time::Instant::now(),
                    );
                }
            }
            EventKind::ContextArchived { through } => {
                self.snapshot["archived_through"] = json!(through);
                if self.pages.prompt_id.is_some_and(|id| id <= through) {
                    self.pages.archived = Some(true);
                }
            }
            EventKind::PageState { page, total } => self.on_page_state(page, total)?,
            EventKind::ResponseDiscarded {
                text_bytes,
                reasoning_bytes,
            } => {
                self.discard_response(&turn, text_bytes, reasoning_bytes);
            }
            EventKind::RequestActivity { activity } => self.on_request_activity(&turn, activity),
            EventKind::ContextCompaction { active, stage } => {
                self.on_context_compaction(&turn, active, stage.as_deref())
            }
            EventKind::CompactionReport {
                elapsed_ms,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                reused,
                fallback,
                discarded,
            } => self.on_compaction_report(
                &turn,
                elapsed_ms,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                reused,
                fallback,
                discarded,
            ),
            EventKind::ContextSize { tokens, estimated } => {
                if turn.is_empty() || self.active_turn.as_deref() == Some(turn.as_str()) {
                    self.context_tokens = tokens;
                    self.snapshot["context_used"] = json!(tokens);
                    self.snapshot["context_estimated"] = json!(estimated);
                }
            }
            EventKind::Route {
                provider,
                model,
                role,
                thinking,
                context_tokens,
            } => self.on_route(provider, model, role, thinking, context_tokens),
            EventKind::TurnStarted => self.on_turn_started(turn),
            EventKind::PromptWithdrawn { prompt_id } => {
                self.on_prompt_withdrawn(&turn, prompt_id);
            }
            EventKind::TextDelta { text } => self.on_text_delta(&turn, &text),
            EventKind::ReasoningDelta { text } => self.on_reasoning_delta(turn, text),
            EventKind::TurnFinished {
                text,
                status,
                prompt_id,
                elapsed_ms,
            } => {
                return Ok(self.on_turn_finished(turn, text, status, prompt_id, elapsed_ms));
            }
            EventKind::ExecStarted { id, command } => self.start_exec(id, command),
            EventKind::ExecFinished {
                id,
                output,
                is_error,
            } => self.finish_exec(&id, &output, is_error),
            EventKind::ToolStarted {
                id,
                name,
                arguments,
            } => self.on_tool_started(id, name, &arguments),
            EventKind::Skill { name, content } => self.entries.push(Entry {
                role: "skill".into(),
                text: format!("{name}\n{content}"),
                turn: None,
                tool_id: None,
                images: Vec::new(),
            }),
            EventKind::ToolFinished {
                id,
                is_error,
                output,
            } => self.on_tool_finished(id, is_error, output),
            EventKind::RequestStarted { purpose, .. } => self.on_request_started(&turn, &purpose),
            EventKind::ToolTiming { .. }
            | EventKind::VerificationEvidence { .. }
            | EventKind::RequestComposition { .. }
            | EventKind::RequestSent { .. }
            | EventKind::RequestHeaders { .. }
            | EventKind::RequestFirstResponse { .. }
            | EventKind::RequestFinished { .. } => {}
            EventKind::Notice { message } => {
                self.note(message);
            }
            EventKind::LocalBlock { kind, text } => self.local_block(&kind, text),
            EventKind::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
            } => self.on_usage(
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
            ),
            EventKind::TasksState { board } => self.on_tasks_state(board)?,
            EventKind::QuestionState {
                session_id,
                question,
            } => self.on_question_state(session_id, question)?,
            EventKind::AccountsState { accounts } => self.accounts = accounts,
            EventKind::JobsState { session_id, jobs } => {
                if self.snapshot["session"].as_str() == Some(session_id.as_str()) {
                    self.running_jobs = jobs
                        .iter()
                        .filter(|job| {
                            job.kind == spore_protocol::JobKind::Job
                                && matches!(
                                    job.status,
                                    spore_protocol::JobStatus::Running
                                        | spore_protocol::JobStatus::Stalled
                                )
                        })
                        .count();
                    self.running_services = jobs
                        .iter()
                        .filter(|job| {
                            job.kind == spore_protocol::JobKind::Service
                                && job.status == spore_protocol::JobStatus::Running
                        })
                        .count();
                }
            }
            EventKind::JobCompleted { job } => {
                if self.snapshot["session"] == job.session_id {
                    self.note(format!("Job {}: {:?}", job.id, job.status));
                }
            }
            EventKind::JobStorageError {
                session_id,
                message,
            } => {
                if self.snapshot["session"] == session_id {
                    self.note(format!("Job storage error: {message}"));
                }
            }
            EventKind::Approval { approval_id, tool } => self.note(format!(
                "Approval {approval_id} for {tool} is not granted automatically."
            )),
            EventKind::Error { message } => self.entries.push(Entry {
                role: "error".into(),
                text: message,
                turn: None,
                tool_id: None,
                images: Vec::new(),
            }),
            // The replacement process counts its own events from one, so the
            // client forgets the old sequence instead of reporting a gap.
            EventKind::Restarting { keys } => {
                self.sequence = 0;
                self.ready = false;
                self.status = "Restarting to apply settings".into();
                self.note(if keys.is_empty() {
                    "Restarting the server to apply saved settings".to_string()
                } else {
                    format!("Restarting the server to apply {}", keys.join(", "))
                });
            }
            EventKind::Restarted => self.reinitialize = true,
            EventKind::State { snapshot } => self.accept_snapshot(snapshot.into()),
        }
        Ok(None)
    }
    fn accept_initialization(&mut self, result: &Value) -> Result<(), String> {
        let version = result.get("version").and_then(Value::as_u64);
        if version != Some(u64::from(spore_protocol::VERSION)) {
            return Err(match version {
                Some(version) => format!(
                    "Server speaks protocol version {version}; this client supports {}.",
                    spore_protocol::VERSION
                ),
                None => "Server did not report a protocol version.".to_string(),
            });
        }
        self.capabilities = result
            .get("capabilities")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Ok(())
    }

    pub fn handle(&mut self, value: Value) -> Result<Option<(String, String)>, String> {
        if let Some(error) = value.get("error") {
            self.note(error["message"].as_str().unwrap_or("server error"));
            return Ok(None);
        }
        if value["method"] == "event" {
            let event = serde_json::from_value(value["params"].clone())
                .map_err(|_| "invalid server event")?;
            return self.apply(event);
        }
        if let Some(result) = value.get("result") {
            if let Some(snapshot) = result.get("state") {
                if !self.ready {
                    self.accept_initialization(result)?;
                }
                self.accept_snapshot(snapshot.clone());
                self.ready = true;
                self.status = "Ready".into();
            } else if result.get("session").is_some() && result.get("accepted").is_none() {
                // A `/btw` acknowledgement names the side session but is not a
                // snapshot; replacing the main one would blank the footer. A
                // status reply must not use `session` for the same reason.
                if self.busy {
                    self.snapshot = result.clone();
                    self.track_cache_route();
                } else {
                    self.accept_snapshot(result.clone());
                }
            }
        }
        Ok(None)
    }

    /// True when the server advertised this capability during `initialize`.
    pub fn supports(&self, capability: &str) -> bool {
        self.capabilities.contains(capability)
    }
}
