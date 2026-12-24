//! One bounded history chunk at a time, with independent page scroll positions.
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Most detached pages the client remembers. Older entries fall away first.
pub const MAX_DETACHED_PAGES: usize = 64;

/// One page a detached agent wrote in its own session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetachedPage {
    pub session: String,
    /// Side-session page index, `None` until its `PageState` arrives.
    pub index: Option<usize>,
    pub total: usize,
    /// Main-session page index where `/btw` was invoked.
    pub origin: usize,
    /// Main-session page total at invocation.
    pub origin_total: usize,
    /// 1-based among detached pages from the same origin.
    pub ordinal: usize,
}

/// Bounded side-turn output retained independently of the primary transcript.
#[derive(Default)]
pub struct DetachedStream {
    pub session: String,
    pub turn: String,
    pub text: String,
    pub reasoning: String,
    pub finished: bool,
}

pub struct Pager {
    pub live: Option<DetachedStream>,
    pub index: Option<usize>,
    pub prompt_id: Option<u64>,
    pub total: usize,
    pub favorite: bool,
    pub archived: Option<bool>,
    pub detached: bool,
    /// Pages written by detached agents, in invocation order.
    pub detached_pages: Vec<DetachedPage>,
    /// Origin page and total recorded when `/btw` is submitted.
    pub pending_detached: Option<(usize, usize)>,
    /// Side page and total when its `PageState` wins the race with the reply.
    pub pending_detached_page: Option<(usize, usize)>,
    /// Detached session whose next saved page should update its existing entry.
    pub pending_detached_session: Option<String>,
    /// Session of the detached page currently displayed.
    pub view_detached: Option<String>,
    /// Current main-session page total. Side reads never change it.
    pub main_total: usize,
    /// Set when a side answer was just saved: the next loop reads its page so
    /// the reader follows the answer instead of staying on the primary page.
    pub read_detached: bool,
    /// Session that owns the page on screen. `None` is the session the turn owns.
    pub session: Option<String>,
    /// Page of this session the reader left to read a detached page.
    pub origin: Option<usize>,
    pub favorite_pending: bool,
    pub follow_latest: bool,
    pub text: Option<String>,
    pub sections: Vec<crate::sections::Section>,
    pub offset: usize,
    pub next_offset: Option<usize>,
    pub scroll: u16,
    /// Pin the next loaded chunk to its first line. A long page is read from
    /// its tail chunk, so a jump to the first line must load the head chunk.
    pub top_pending: bool,
}
impl Default for Pager {
    fn default() -> Self {
        Self {
            live: None,
            index: None,
            prompt_id: None,
            total: 0,
            favorite: false,
            archived: None,
            detached: false,
            detached_pages: Vec::new(),
            pending_detached: None,
            pending_detached_page: None,
            pending_detached_session: None,
            view_detached: None,
            main_total: 0,
            read_detached: false,
            session: None,
            origin: None,
            favorite_pending: false,
            follow_latest: true,
            text: None,
            sections: Vec::new(),
            offset: 0,
            next_offset: None,
            scroll: 0,
            top_pending: false,
        }
    }
}
impl Pager {
    pub fn begin_stream(&mut self, session: &str, turn: &str) {
        self.live = Some(DetachedStream {
            session: session.into(),
            turn: turn.into(),
            ..Default::default()
        });
    }
    pub fn stream_delta(&mut self, turn: &str, text: &str, reasoning: bool) -> bool {
        let Some(live) = self.live.as_mut().filter(|live| live.turn == turn) else {
            return false;
        };
        let target = if reasoning {
            &mut live.reasoning
        } else {
            &mut live.text
        };
        let mut end = text
            .len()
            .min((1024 * 1024usize).saturating_sub(target.len()));
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        target.push_str(&text[..end]);
        true
    }
    pub fn discard_stream(&mut self, turn: &str, text_bytes: usize, reasoning_bytes: usize) {
        if let Some(live) = self.live.as_mut().filter(|live| live.turn == turn) {
            for (text, bytes) in [
                (&mut live.text, text_bytes),
                (&mut live.reasoning, reasoning_bytes),
            ] {
                let mut keep = text.len().saturating_sub(bytes);
                while !text.is_char_boundary(keep) {
                    keep -= 1;
                }
                text.truncate(keep);
            }
        }
    }
    pub fn finish_stream(&mut self, turn: &str, text: &str) {
        if let Some(live) = self.live.as_mut().filter(|live| live.turn == turn) {
            // Keep the final tail so the authoritative tail-page read can
            // acknowledge completion even when the live buffer hit its cap.
            let mut start = text.len().saturating_sub(1024 * 1024);
            while !text.is_char_boundary(start) {
                start += 1;
            }
            live.text = text[start..].into();
            live.finished = true;
            if self.session.as_deref() == Some(live.session.as_str()) {
                self.read_detached_next();
            }
        }
    }
    pub fn live_sections(&self) -> Vec<crate::sections::Section> {
        use crate::sections::{Kind, Section};
        let Some(live) = self.live.as_ref().filter(|live| {
            self.session.as_deref() == Some(live.session.as_str()) && self.next_offset.is_none()
        }) else {
            return Vec::new();
        };
        if !live.finished && live.text.is_empty() && live.reasoning.is_empty() {
            return vec![Section {
                kind: Kind::Notice,
                text: "Waiting for the detached model...".into(),
                images: Vec::new(),
            }];
        }
        [
            (Kind::Thinking, &live.reasoning),
            (Kind::Assistant, &live.text),
        ]
        .into_iter()
        .filter(|(_, text)| !text.is_empty())
        .map(|(kind, text)| Section {
            kind,
            text: text.clone(),
            images: Vec::new(),
        })
        .collect()
    }
    pub fn confirm(&mut self, page: &spore_protocol::Page, total: usize) {
        self.index = Some(page.index);
        self.prompt_id = Some(page.prompt_id);
        self.total = total;
        self.main_total = total;
        self.favorite = page.favorite;
        self.archived = page.archived;
        self.detached = page.detached;
    }
    /// Current main-session total, even while a detached page is displayed.
    pub fn main_page_total(&self) -> usize {
        if self.session.is_none() {
            self.total.max(self.main_total)
        } else {
            self.main_total
        }
    }
    /// Record the main page a `/btw` was invoked from.
    pub fn begin_detached(&mut self) {
        self.pending_detached = Some((self.origin_page().unwrap_or(0), self.main_page_total()));
        self.pending_detached_page = None;
    }
    /// Forget a `/btw` that never produced a side page.
    pub fn clear_pending_detached(&mut self) {
        self.pending_detached = None;
        self.pending_detached_page = None;
        self.pending_detached_session = None;
    }
    /// Register the session that writes the side answer.
    pub fn detach(&mut self, session: &str) {
        // The next side page belongs to this session, whether it is a new
        // detached question or a continuation of an existing side context.
        self.pending_detached_session = Some(session.to_owned());
        if let Some(entry) = self
            .detached_pages
            .iter_mut()
            .find(|entry| entry.session == session)
        {
            // A continuation reuses the detached slot it continues. Its origin
            // and ordinal stay put; `designate` only moves its page index.
            self.pending_detached.take();
            if entry.index.is_none()
                && let Some((index, total)) = self.pending_detached_page.take()
            {
                entry.index = Some(index);
                entry.total = total;
            }
            return;
        }
        let pending_page = self.pending_detached_page.take();
        let (origin, origin_total) = self
            .pending_detached
            .take()
            .unwrap_or_else(|| (self.origin_page().unwrap_or(0), self.main_page_total()));
        let ordinal = self
            .detached_pages
            .iter()
            .filter(|entry| entry.origin == origin)
            .count()
            + 1;
        let (index, total) = pending_page.map_or((None, 0), |(index, total)| (Some(index), total));
        self.detached_pages.push(DetachedPage {
            session: session.to_owned(),
            index,
            total,
            origin,
            origin_total,
            ordinal,
        });
        while self.detached_pages.len() > MAX_DETACHED_PAGES {
            self.detached_pages.remove(0);
        }
    }
    /// Attach a side `PageState` to the entry its answer belongs to.
    pub fn designate(&mut self, page: &spore_protocol::Page, total: usize) {
        let update = |entry: &mut DetachedPage| {
            entry.index = Some(page.index);
            entry.total = total;
        };
        // A continuation knows its session before the page arrives, so the
        // existing detached slot moves to the new page even when it already
        // had an index.
        if let Some(session) = self.pending_detached_session.take()
            && let Some(entry) = self
                .detached_pages
                .iter_mut()
                .find(|entry| entry.session == session)
        {
            update(entry);
            return;
        }
        if let Some(entry) = self
            .detached_pages
            .iter_mut()
            .rev()
            .find(|entry| entry.index.is_none())
        {
            update(entry);
            return;
        }
        if let Some(viewed) = self.view_detached.as_deref()
            && let Some(entry) = self
                .detached_pages
                .iter_mut()
                .find(|entry| entry.session == viewed)
            && entry.index.is_none()
        {
            update(entry);
            return;
        }
        if self.detached_pages.is_empty() {
            self.pending_detached_page = Some((page.index, total));
        }
    }
    fn active_detached_entry(&self) -> Option<&DetachedPage> {
        self.live
            .as_ref()
            .and_then(|live| {
                self.detached_pages
                    .iter()
                    .find(|entry| entry.session == live.session && entry.index.is_some())
            })
            .or_else(|| {
                self.detached_pages
                    .iter()
                    .rev()
                    .find(|entry| entry.index.is_some())
            })
    }
    /// Session-qualified target of the page the detached agent is writing.
    pub fn detached_target(&self) -> Option<(&str, usize)> {
        self.active_detached_entry()
            .and_then(|entry| entry.index.map(|index| (entry.session.as_str(), index)))
    }
    /// Ask the next main-loop tick to open the detached page.
    pub fn read_detached_next(&mut self) {
        self.read_detached = true;
    }
    /// One-shot target of the side answer the reader should follow.
    pub fn take_detached_read(&mut self) -> Option<(String, usize)> {
        if !std::mem::take(&mut self.read_detached) {
            return None;
        }
        self.detached_target()
            .map(|(session, index)| (session.to_owned(), index))
    }
    /// Origin-based numbers of the newest side answer, for the save notice.
    pub fn latest_detached_label(&self) -> Option<(usize, usize, usize)> {
        let entry = self.active_detached_entry()?;
        let total = self
            .main_total
            .max(entry.origin_total)
            .max(entry.origin.saturating_add(1));
        let current = if total == 0 {
            0
        } else {
            entry.origin.saturating_add(1).min(total)
        };
        Some((current, total, entry.ordinal))
    }
    /// Page number the header shows: main pages use the main count, detached
    /// pages use the main page they were invoked from.
    pub fn display_page(&self) -> (usize, usize) {
        if let Some(entry) = self.viewing_detached_entry() {
            let total = self
                .main_total
                .max(entry.origin_total)
                .max(entry.origin.saturating_add(1));
            let current = if total == 0 {
                0
            } else {
                entry.origin.saturating_add(1).min(total)
            };
            return (current, total);
        }
        (
            self.index
                .filter(|index| index.saturating_add(1) <= self.total)
                .map_or(0, |index| index + 1),
            self.total,
        )
    }
    /// Ordinal of the detached page on screen, when it is registered.
    pub fn detached_ordinal(&self) -> Option<usize> {
        self.viewing_detached_entry().map(|entry| entry.ordinal)
    }
    /// Session of the detached page currently displayed.
    pub fn viewing_detached_session(&self) -> Option<String> {
        self.view_detached.clone()
    }
    /// Registry entry of the detached page currently displayed.
    pub fn viewing_detached_entry(&self) -> Option<&DetachedPage> {
        let session = self.view_detached.as_deref()?;
        self.detached_pages
            .iter()
            .find(|entry| entry.session == session)
    }
    /// Main page the reader left, or is viewing, that detached pages follow.
    pub fn origin_page(&self) -> Option<usize> {
        if let Some(entry) = self.viewing_detached_entry() {
            return Some(entry.origin);
        }
        if self.session.is_some() {
            return self.origin;
        }
        self.index
            .or_else(|| self.main_total.checked_sub(1))
            .or_else(|| self.total.checked_sub(1))
    }
    /// Next detached page after the current one, from the same origin.
    pub fn next_detached_target(&self) -> Option<(String, usize)> {
        let (origin, after) = match self.viewing_detached_entry() {
            Some(entry) => (entry.origin, Some(entry.ordinal)),
            None => (self.origin_page()?, None),
        };
        self.detached_pages
            .iter()
            .filter(|entry| entry.origin == origin && entry.index.is_some())
            .filter(|entry| after.is_none_or(|ordinal| entry.ordinal > ordinal))
            .min_by_key(|entry| entry.ordinal)
            .and_then(|entry| entry.index.map(|index| (entry.session.clone(), index)))
    }
    /// Previous detached page before the current one, from the same origin.
    pub fn previous_detached_target(&self) -> Option<(String, usize)> {
        let current = self.viewing_detached_entry()?;
        self.detached_pages
            .iter()
            .filter(|entry| entry.origin == current.origin && entry.index.is_some())
            .filter(|entry| entry.ordinal < current.ordinal)
            .max_by_key(|entry| entry.ordinal)
            .and_then(|entry| entry.index.map(|index| (entry.session.clone(), index)))
    }
    /// True when the reader holds the last page of the session the turn owns.
    pub fn at_last_page(&self) -> bool {
        self.session.is_none()
            && self.total > 0
            && self.index.is_some_and(|index| index + 1 >= self.total)
    }
    pub fn load(&mut self, value: &Value, follow_latest: bool) -> Result<(), &'static str> {
        self.load_from(value, follow_latest, None)
    }
    /// Load a page together with the session it was read from, so the reader
    /// knows whether it is looking at its own session or at a detached page.
    pub fn load_from(
        &mut self,
        value: &Value,
        follow_latest: bool,
        session: Option<String>,
    ) -> Result<(), &'static str> {
        let page = parse_page(value)?;
        self.apply_page(value, page, follow_latest, session);
        Ok(())
    }
    /// Commit a validated page. A change of page, chunk, or session starts at the
    /// live bottom; only a reload of the same page and offset keeps the scroll.
    fn apply_page(
        &mut self,
        value: &Value,
        page: PageData,
        follow_latest: bool,
        session: Option<String>,
    ) {
        let PageData {
            index,
            offset,
            text,
            sections,
        } = page;
        let known_origin = self.known_origin(session.as_deref());
        let same = self.index == Some(index) && self.offset == offset && self.session == session;
        self.scroll = if same { self.scroll } else { 0 };
        if self.top_pending {
            self.scroll = u16::MAX;
            self.top_pending = false;
        }
        self.origin = self.next_origin(known_origin, session.as_deref());
        self.view_detached = session.clone();
        if session.is_none()
            && let Some(total) = value["total"].as_u64()
        {
            self.main_total = total as usize;
        }
        self.session = session;
        self.index = Some(index);
        self.prompt_id = value["prompt_id"].as_u64();
        self.total = value["total"].as_u64().map_or(self.total, |v| v as usize);
        self.favorite = value["favorite"].as_bool().unwrap_or(false);
        self.archived = value["archived"].as_bool();
        self.detached = if known_origin.is_some() {
            true
        } else {
            value["detached"].as_bool().unwrap_or(false)
        };
        self.offset = offset;
        self.next_offset = value["next_offset"].as_u64().map(|n| n as usize);
        if self.live.as_ref().is_some_and(|live| {
            live.finished
                && self.session.as_deref() == Some(live.session.as_str())
                && (live.text.is_empty()
                    || sections.iter().rev().any(|section| {
                        section.kind == crate::sections::Kind::Assistant
                            && !section.text.is_empty()
                            && live
                                .text
                                .trim_end_matches(['\n', '\r'])
                                .ends_with(&section.text)
                    }))
        }) {
            self.live = None;
        }
        self.sections = sections;
        self.text = Some(text);
        self.follow_latest = self.next_follow_latest(follow_latest);
    }
    /// Origin page of a registered side page, if the session has one.
    fn known_origin(&self, session: Option<&str>) -> Option<usize> {
        let session = session?;
        self.detached_pages
            .iter()
            .find(|entry| entry.session == session)
            .map(|entry| entry.origin)
    }
    /// Next origin: a registered side page returns to the main page it was
    /// invoked from; a new side page remembers the page it replaced.
    fn next_origin(&self, known_origin: Option<usize>, session: Option<&str>) -> Option<usize> {
        match (known_origin, session) {
            (Some(origin), _) => Some(origin),
            (None, Some(_)) if self.session.is_none() => self.index,
            (None, Some(_)) => self.origin,
            (None, None) => None,
        }
    }
    /// Loading the newest page follows live output again. A detached page
    /// belongs to another agent, so it is only as live as the read that fetched it.
    fn next_follow_latest(&self, follow_latest: bool) -> bool {
        if self.session.is_some() {
            return follow_latest;
        }
        let newest = self
            .index
            .is_some_and(|index| index.saturating_add(1) == self.total);
        follow_latest || newest
    }
}

/// The fields of one page that the reader stores after validation.
struct PageData {
    index: usize,
    offset: usize,
    text: String,
    sections: Vec<crate::sections::Section>,
}

/// Validate one page frame and convert it into the fields the reader stores.
fn parse_page(value: &Value) -> Result<PageData, &'static str> {
    let index = value["index"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or("invalid page index")?;
    let text = value["text"]
        .as_str()
        .filter(|s| s.chars().count() <= 24_576)
        .ok_or("invalid page content")?;
    let offset = value["offset"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or("invalid page offset")?;
    let sections = parse_page_sections(value)?;
    if !sections_within_limits(&sections) {
        return Err("oversized page sections");
    }
    if !page_images_valid(&sections) {
        return Err("invalid page image attachment");
    }
    Ok(PageData {
        index,
        offset,
        text: text.to_owned(),
        sections,
    })
}

fn parse_page_sections(value: &Value) -> Result<Vec<crate::sections::Section>, &'static str> {
    if value["blocks"].is_null() {
        return Ok(Vec::new());
    }
    serde_json::from_value(value["blocks"].clone()).map_err(|_| "invalid page sections")
}

fn sections_within_limits(sections: &[crate::sections::Section]) -> bool {
    sections.len() <= 128
        && sections
            .iter()
            .map(|s| s.text.chars().count())
            .sum::<usize>()
            <= 24_576
}

fn page_images_valid(sections: &[crate::sections::Section]) -> bool {
    let image_bytes = sections
        .iter()
        .flat_map(|section| &section.images)
        .map(String::len)
        .sum::<usize>();
    image_bytes <= 8192 && sections.iter().all(section_images_valid)
}

fn section_images_valid(section: &crate::sections::Section) -> bool {
    section.images.len() <= 4 && section.images.iter().all(|label| valid_image_label(label))
}

fn valid_image_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 1024
        && !label.chars().any(char::is_control)
        && !label.starts_with('/')
        && !label.split('/').any(|part| part == "..")
}
