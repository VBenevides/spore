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
    pub ready: bool,
    /// Capabilities the server advertised during `initialize`.
    pub capabilities: BTreeSet<String>,
    pub status: String,
    pub activity: activity::Activity,
    pub pages: pages::Pager,
    pub preferences: settings::Preferences,
    pub snapshot: Value,
    pub entries: Vec<Entry>,
    /// Reader-owned shell output. It never enters the transcript, the session
    /// journal, or a model turn, and each block stays on the page it ran on.
    pub execs: Vec<execs::ExecBlock>,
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
    pub notes: VecDeque<String>,
    /// Latest slash-command result. Replaced by the next result, never queued
    /// and never appended to the conversation.
    pub command_note: Option<String>,
    /// Latest `/api-proxy status` report shown in its overlay panel. The status
    /// is server-global, so a session identity change clears it.
    pub proxy_status: Option<serde_json::Value>,
    /// First visible row of the proxy status overlay.
    pub proxy_scroll: u16,
    pub queued: VecDeque<QueuedPrompt>,
    pub question: Option<crate::question::Form>,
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
    pub agents: Vec<AgentRow>,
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
    pub fn working_status(&self, now: std::time::Instant) -> String {
        // The clock may not have started yet (turn start not received, or a
        // reattached turn); the phase still shows with a zero clock.
        if self.busy {
            let elapsed = self.activity.elapsed(now);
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
            let phase = if self.cancellation_requested {
                "Cancelling".into()
            } else if self.approval.is_some() {
                "Waiting for Approval".into()
            } else if let Some(tool) = self.status.strip_prefix("Running ") {
                format!("Running Tool ({tool})")
            } else {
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
            let elapsed = crate::activity::format_elapsed(elapsed);
            let status = if active && self.activity.started() {
                format!("Working - {elapsed} - {phase}")
            } else if active {
                format!("Working - {phase}")
            } else if self.activity.started() {
                format!("{phase} | {elapsed}")
            } else {
                phase
            };
            format!(
                "{} {status}{hint}",
                frames[((elapsed_or_wall(now, self.activity.elapsed(now)) / 250) % 4) as usize],
            )
        } else {
            self.status.clone()
        }
    }
    /// Handle Esc after modal and completion handlers. Never change the draft.
    /// Return true only when a second press requests cancellation.
    pub fn composer_escape(&mut self, guard: &mut crate::CancelGuard, now_ms: u64) -> bool {
        if !self.busy {
            self.cancel_prompt = false;
            guard.reset();
            return false;
        }
        let cancel = guard.press(now_ms, self.active_turn.as_deref());
        self.cancel_prompt = !cancel;
        cancel
    }
    pub fn request_cancellation(&mut self) {
        self.cancellation_requested = true;
        self.cancel_prompt = false;
        self.status = "Cancellation requested".into();
    }
    pub fn disconnected(&mut self) {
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
        // A hard error or system notice supersedes a transient command result
        // so the bottom strip never hides the newer notice.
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
    /// Replace the latest command result with a sanitized, single-line value.
    /// The previous result is discarded; command output is never a history.
    pub fn command_note(&mut self, text: impl Into<String>) {
        let text = sanitize(&text.into());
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
    pub fn submitted(&mut self, text: &str) {
        self.submitted_with(text, &[]);
    }
    /// Mark the live view as a detached side question until the next normal
    /// submission or the server's page state confirms it.
    pub fn mark_detached(&mut self) {
        self.pages.detached = true;
    }
    pub fn submitted_with(&mut self, text: &str, images: &[String]) {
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
        self.command_note = Some("Continuing detached context...".into());
        self.clear_selection();
        self.interaction_output_start = self.output_tokens;
        self.interaction_context_start = self.context_tokens;
        self.status = "Waiting for model".into();
        self.active_turn = None;
        self.activity = activity::Activity::default();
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
        if let Some(used) = snapshot["context_used"].as_u64() {
            self.context_tokens = used;
        }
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
                let explicit = message["skills"].as_array();
                if let Some(explicit) = explicit.filter(|skills| !skills.is_empty()) {
                    for skill in explicit {
                        let Some(name) = skill["name"].as_str() else {
                            continue;
                        };
                        let Some(body) = skill["text"].as_str() else {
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
                            images: images.clone(),
                        });
                    }
                    continue;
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
                        images: images.clone(),
                    });
                }
                continue;
            }
            entries.push(Entry {
                role: role.into(),
                text: text.into(),
                turn: None,
                tool_id: None,
                images: images.clone(),
            });
        }
        // A snapshot also arrives mid-turn, for operator changes such as the
        // mode, the approval policy, or applied settings. The live entries own
        // the streaming answer and its thinking blocks, and the durable history
        // already covers everything before this turn, so replacing them would
        // blank the rest of the turn until a page load re-rendered it.
        if !self.busy {
            self.entries = entries;
        }
        // A page another session owns is unreachable once the identity changes.
        // The registry itself was just reset or restored with the Pager above.
        let session = snapshot["session"].as_str().unwrap_or_default();
        if self.snapshot["session"].as_str().unwrap_or_default() != session {
            self.pages.pending_detached = None;
            self.pages.pending_detached_page = None;
            self.pages.view_detached = None;
            self.pages.session = None;
            self.pages.origin = None;
        }
        if let Some(total) = snapshot["page_count"].as_u64() {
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
        self.snapshot = snapshot;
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
    pub fn apply(&mut self, event: Event) -> Result<Option<(String, String)>, String> {
        if event.sequence <= self.sequence {
            return Ok(None);
        }
        if event.sequence != self.sequence + 1 {
            return Err("server event sequence gap; reconnect and obtain state".into());
        }
        self.sequence = event.sequence;
        let turn = event.turn_id.unwrap_or_default();
        // Reattached clients can miss TurnStarted. Actual execution events,
        // unlike a locally queued draft, provide evidence to start the clock.
        let executing = matches!(
            &event.kind,
            EventKind::ToolStarted { .. }
                | EventKind::TextDelta { .. }
                | EventKind::ReasoningDelta { .. }
                | EventKind::TurnElapsed { .. }
        ) || matches!(&event.kind, EventKind::RequestStarted { purpose, .. } if purpose == "main" || purpose == "continuation");
        if executing
            && !turn.is_empty()
            && !self.transcript.is_finished(&turn)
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
            self.active_turn = Some(turn.clone());
        }
        match event.kind {
            EventKind::ToolApprovalRequested { request } => {
                if request.session == self.snapshot["session"] {
                    let context = approval_context(&request);
                    let name = if request.name.is_empty() {
                        "unknown"
                    } else {
                        &request.name
                    };
                    self.note(format!("Tool approval pending{context}. Review {name} arguments: {}. Up and Down move the highlight, Enter answers the highlighted choice: Allow once, Allow and remember, or Deny. Ctrl+Y allows this call once. Ctrl+A or Ctrl+Shift+Y always allows this exact command or path. Ctrl+N, Ctrl+C, or Escape denies. The prompt waits until you answer or cancel.", request.arguments));
                    self.approval_cursor = 0;
                    self.approval = Some(request);
                }
            }
            EventKind::SteeringApplied { id, text, .. } => {
                self.note(format!("Steering {id} applied"));
                // The composer already showed this text when it was submitted;
                // update that entry instead of repeating it.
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
            EventKind::SteeringRejected { id } => {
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
            EventKind::PageState { page, total } => {
                if page.detached {
                    // A detached agent writes its own page in its own session. Point
                    // the reader at it and follow the side answer there instead of
                    // leaving it off screen while the primary page keeps streaming.
                    self.pages.designate(&page, total);
                    // A continuation keeps the same index and grows the side
                    // page, so save on every accepted side page state.
                    self.save_detached_pages();
                    if self.pages.detached_target().is_some() {
                        self.pages.read_detached_next();
                        if let Some((current, shown_total, ordinal)) =
                            self.pages.latest_detached_label()
                        {
                            self.command_note(format!(
                                "Side answer saved: Page {current}/{shown_total} - Detached [{ordinal}]."
                            ));
                        }
                    }
                } else {
                    // The main count changes even while a detached page is read.
                    self.pages.main_total = total;
                    if self.pages.session.is_none() {
                        self.snapshot["page_count"] = json!(total);
                        self.snapshot["page"] =
                            serde_json::to_value(&page).map_err(|e| e.to_string())?;
                        self.pages.total = total;
                        if self.pages.follow_latest {
                            self.pages.confirm(&page, total);
                            // Shell work done in the live transcript belongs to the
                            // page this turn just saved.
                            self.attach_live_execs();
                        }
                    }
                }
            }
            EventKind::ResponseDiscarded {
                text_bytes,
                reasoning_bytes,
            } => {
                self.transcript.discard(&turn, text_bytes);
                let mut remaining = reasoning_bytes;
                for entry in self.entries.iter_mut().rev().filter(|entry| {
                    entry.role == "thinking" && entry.turn.as_deref() == Some(turn.as_str())
                }) {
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
                        && entry.turn.as_deref() == Some(turn.as_str())
                        && entry.text.is_empty())
                });
            }
            EventKind::RequestActivity { activity } => {
                if self.active_turn.as_deref() != Some(turn.as_str()) {
                    return Ok(None);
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
            EventKind::ContextCompaction { active } => {
                // Side agents must not replace the primary turn's activity.
                if !turn.is_empty() && self.active_turn.as_deref() != Some(turn.as_str()) {
                    return Ok(None);
                }
                self.status = if active {
                    "Compacting context"
                } else if self.busy {
                    "Waiting for model"
                } else {
                    "Ready"
                }
                .into();
            }
            EventKind::Route {
                provider,
                model,
                role,
                thinking,
            } => {
                // An automatic switch serves the running turn: stop naming the
                // exhausted model, and say where the work went.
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
                    None => format!(
                        "Model moved to {to} ({model}). The question was sent again."
                    ),
                });
                self.snapshot["model"] = serde_json::json!(model);
                if let Some(provider) = provider {
                    self.snapshot["provider"] = serde_json::json!(provider);
                }
                self.track_cache_route();
                if role.is_some() {
                    self.snapshot["route_role"] = serde_json::json!(role);
                }
                if thinking.is_some() {
                    self.snapshot["reasoning_effort"] = serde_json::json!(thinking);
                }
            }
            EventKind::TurnStarted => {
                if self.side_turn.as_deref() == Some(turn.as_str()) {
                    // The side turn never owns the composer, even if the primary
                    // turn ended first; its answer is read from its own page.
                    return Ok(None);
                }
                // A detached side question runs on its own agent. Its turn gets a
                // transcript entry, but it never takes over the turn the composer
                // reports, so the main turn keeps streaming into this view.
                let primary = self.active_turn.is_none();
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
            EventKind::TextDelta { text } => {
                if self.side_turn.as_deref() == Some(turn.as_str()) {
                    return Ok(None);
                }
                self.status = "Receiving model output".into();
                self.transcript.delta(&turn, &text);
                // Move the turn-start answer placeholder when text arrives,
                // rather than waiting until completion to put it below tools.
                if let Some(index) = self.entries.iter().position(|entry| {
                    entry.turn.as_ref() == Some(&turn)
                        && matches!(entry.role.as_str(), "assistant" | "error")
                }) && index + 1 < self.entries.len()
                {
                    let answer = self.entries.remove(index);
                    self.entries.push(answer);
                }
            }
            EventKind::ReasoningDelta { text } => {
                if self.side_turn.as_deref() == Some(turn.as_str()) {
                    return Ok(None);
                }
                self.status = "Thinking".into();
                // Thinking belongs to the current phase. A tool call ends the
                // phase, so later reasoning starts a fresh block after that
                // tool instead of mutating the block above it.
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
            EventKind::TurnFinished {
                text,
                status,
                prompt_id,
                elapsed_ms,
            } => {
                if self.detached_turn.as_deref() == Some(turn.as_str()) {
                    self.detached_turn = None;
                }
                if self.side_turn.as_deref() == Some(turn.as_str()) {
                    // The detached answer now lives on its own page; nothing of it
                    // belongs in the live view of the primary turn. A failure has no
                    // page, so its reason has to surface here.
                    self.side_turn = None;
                    self.entries
                        .retain(|entry| entry.turn.as_deref() != Some(turn.as_str()));
                    if status != "completed" && !text.is_empty() {
                        self.note(format!("Side question failed: {text}"));
                    }
                    return Ok(Some((text, status)));
                }
                self.transcript.finish(&turn, &text);
                if self.active_turn.is_some() && self.active_turn.as_deref() != Some(turn.as_str())
                {
                    // A detached side answer ended; the turn the composer reports
                    // is still running, so keep its busy state and status.
                    return Ok(Some((text, status)));
                }
                self.approval = None;
                self.busy = false;
                // A durable page fetched while the turn ran stops at the output
                // it already had. Keep the live entries, which own the answer,
                // until a later page load refreshes the durable view.
                if self.pages.follow_latest {
                    self.pages.text = None;
                    self.pages.sections.clear();
                }
                self.cancel_prompt = false;
                self.cancellation_requested = false;
                self.active_turn = None;
                self.activity.finish(std::time::Instant::now());
                self.status = status.clone();
                // A failed turn names its reason in this event, and the durable
                // page shows that reason in place of the streamed text. The live
                // row must carry the same text, or the view stops silently and
                // only a page reload shows why.
                if status == "failed" {
                    let entry = self.entries.iter_mut().find(|entry| {
                        entry.turn.as_ref() == Some(&turn)
                            && matches!(entry.role.as_str(), "assistant" | "error")
                    });
                    match entry {
                        Some(entry) => {
                            entry.role = "error".into();
                            if !text.trim().is_empty() {
                                entry.text = text.clone();
                            }
                        }
                        None if !text.trim().is_empty() => self.entries.push(Entry {
                            role: "error".into(),
                            text: text.clone(),
                            turn: Some(turn.clone()),
                            tool_id: None,
                            images: Vec::new(),
                        }),
                        None => {}
                    }
                }
                if let Some(index) = self.entries.iter().position(|e| {
                    e.turn.as_ref() == Some(&turn)
                        && matches!(e.role.as_str(), "assistant" | "error")
                }) {
                    let answer = self.entries.remove(index);
                    self.entries.push(answer);
                }
                if let (Some(prompt_id), Some(elapsed_ms)) = (prompt_id, elapsed_ms)
                    && (status == "failed" || self.snapshot["page"]["prompt_id"] == prompt_id)
                {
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
                return Ok(Some((text, status)));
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
            } => {
                self.status = format!("Running {name}");
                self.track_tool(&id, &name);
                let text =
                    spore_protocol::preview::tool_preview(&name, &arguments).unwrap_or_else(|| {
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
            } => {
                let tracked = self.tool_names.remove(&id);
                // A missing ToolStarted still recognizes a verified skill body,
                // but a tracked non-resources tool never does.
                let skill =
                    if is_error || tracked.as_deref().is_some_and(|name| name != "resources") {
                        None
                    } else {
                        loaded_skill(&output)
                    };
                if let Some((name, text)) = skill {
                    let content = format!("{name}\n{text}");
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
                } else {
                    self.status = if is_error {
                        "Tool failed"
                    } else {
                        "Tool completed"
                    }
                    .into();
                    let diff_tool = matches!(tracked.as_deref(), Some("edit" | "write"));
                    if let Some(entry) = self
                        .entries
                        .iter_mut()
                        .find(|e| e.tool_id.as_ref() == Some(&id))
                    {
                        if diff_tool {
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
                                spore_protocol::preview::append_error_output(
                                    &mut entry.text,
                                    &output,
                                );
                                entry.role = "error".into();
                            } else if tracked.as_deref() == Some("edit")
                                && let Some(ranges) = spore_protocol::preview::match_ranges(&output)
                            {
                                entry.text =
                                    spore_protocol::preview::number_preview(&entry.text, &ranges);
                            }
                        } else {
                            let name = entry
                                .text
                                .strip_suffix(" · running")
                                .unwrap_or(&entry.text)
                                .to_owned();
                            entry.text = format!(
                                "{name} · {}\n{output}",
                                if is_error { "failed" } else { "completed" }
                            );
                            if is_error && entry.role != "exec" {
                                entry.role = "error".into();
                            }
                        }
                    }
                }
            }
            EventKind::RequestStarted { purpose, .. } => {
                if self.busy && self.active_turn.as_deref() == Some(turn.as_str()) {
                    self.status = if purpose == "context_retry" {
                        "Retrying"
                    } else {
                        "Waiting for model"
                    }
                    .into();
                }
            }
            EventKind::ToolTiming { .. }
            | EventKind::RequestSent { .. }
            | EventKind::RequestHeaders { .. }
            | EventKind::RequestFirstResponse { .. }
            | EventKind::RequestFinished { .. } => {}
            EventKind::Notice { message } => {
                self.note(message);
            }
            EventKind::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
            } => {
                self.input_tokens = self.input_tokens.saturating_add(input_tokens);
                self.output_tokens = self.output_tokens.saturating_add(output_tokens);
                self.cache_read_tokens = self.cache_read_tokens.saturating_add(cache_read_tokens);
                self.cache_write_tokens =
                    self.cache_write_tokens.saturating_add(cache_write_tokens);
                let prompt = input_tokens
                    .saturating_add(cache_read_tokens)
                    .saturating_add(cache_write_tokens);
                if prompt > 0 {
                    self.context_tokens = prompt;
                }
            }
            EventKind::TasksState { board } => {
                board.validate().map_err(|error| error.to_string())?;
                if self.snapshot["session"] == board.session_id
                    && self
                        .tasks
                        .as_ref()
                        .is_none_or(|current| current.revision <= board.revision)
                {
                    self.tasks = Some(board);
                }
            }
            EventKind::QuestionState {
                session_id,
                question,
            } => {
                if self.snapshot["session"] == session_id {
                    if question
                        .as_ref()
                        .is_some_and(|question| question.session_id != session_id)
                    {
                        return Err("question session identity mismatch".into());
                    }
                    self.question = match question {
                        Some(question) => Some(
                            crate::question::Form::new(question)
                                .map_err(|error| error.to_string())?,
                        ),
                        None => None,
                    };
                }
            }
            EventKind::AccountsState { accounts } => self.accounts = accounts,
            EventKind::JobsState { .. } => {}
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
                }
                self.accept_snapshot(snapshot.clone());
                self.ready = true;
                self.status = "Ready".into();
            } else if result.get("session").is_some() && result.get("accepted").is_none() {
                // A `/btw` acknowledgement names the side session but is not a
                // snapshot; replacing the main one would blank the footer.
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
