//! Recover orphaned SGR mouse reports after Esc without filtering composer text.
//!
//! Crossterm treats ESC ESC as one Esc event and clears both bytes. If the
//! second ESC belonged to a mouse report, its `[<button;x;yM` tail arrives as
//! keys. Only recognize a complete tail immediately after Esc. Other input,
//! bracketed paste, and timed-out prefixes are replayed unchanged.
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures_util::{Stream, StreamExt};
use std::{collections::VecDeque, io, time::Duration};
use tokio::time::Instant;

const REPORT_WINDOW: Duration = Duration::from_millis(100);

pub struct TerminalEvents<S> {
    source: S,
    filter: EscapeMouseFilter,
    ended: bool,
}

impl<S: Stream<Item = io::Result<Event>> + Unpin> TerminalEvents<S> {
    pub fn new(source: S) -> Self {
        Self {
            source,
            filter: EscapeMouseFilter::default(),
            ended: false,
        }
    }

    /// State lives on the receiver, so cancelling this future in select! does
    /// not discard a partially buffered report or a replayed user key.
    pub async fn next(&mut self) -> Option<io::Result<Event>> {
        loop {
            self.filter.expire(Instant::now());
            if let Some(event) = self.filter.ready.pop_front() {
                return Some(event);
            }
            if self.ended {
                return None;
            }
            let deadline = self.filter.deadline;
            tokio::select! {
                event = self.source.next() => match event {
                    Some(Ok(event)) => self.filter.push(event, Instant::now()),
                    Some(Err(error)) => {
                        self.filter.flush();
                        self.filter.ready.push_back(Err(error));
                    }
                    None => { self.filter.flush(); self.ended = true; }
                },
                _ = async {
                    match deadline {
                        Some(time) => tokio::time::sleep_until(time).await,
                        None => std::future::pending().await,
                    }
                } => self.filter.expire(Instant::now()),
            }
        }
    }
}

#[derive(Default)]
struct EscapeMouseFilter {
    deadline: Option<Instant>,
    candidate: Vec<KeyEvent>,
    ready: VecDeque<io::Result<Event>>,
}

impl EscapeMouseFilter {
    fn flush(&mut self) {
        self.ready
            .extend(self.candidate.drain(..).map(|key| Ok(Event::Key(key))));
        self.deadline = None;
    }

    fn expire(&mut self, now: Instant) {
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            self.flush();
        }
    }

    fn push(&mut self, event: Event, now: Instant) {
        self.expire(now);
        if !self.candidate.is_empty() {
            if let Event::Key(key) = &event
                && plain_character(key).is_some()
            {
                self.candidate.push(*key);
                let text: String = self.candidate.iter().filter_map(plain_character).collect();
                match report_tail(&text) {
                    Tail::Prefix => return,
                    Tail::Complete => {
                        self.candidate.clear();
                        self.deadline = None;
                        return;
                    }
                    Tail::Other => {
                        self.flush();
                        return;
                    }
                }
            }
            self.flush();
        }
        if let Event::Key(key) = &event {
            if key.code == KeyCode::Esc && key.kind != KeyEventKind::Release {
                self.deadline = Some(now + REPORT_WINDOW);
            } else if self.deadline.is_some() && plain_character(key) == Some('[') {
                self.candidate.push(*key);
                return;
            } else {
                self.deadline = None;
            }
        } else {
            self.deadline = None;
        }
        self.ready.push_back(Ok(event));
    }
}

/// The character a key press types into a text field. A terminal that reports
/// the base codepoint plus SHIFT (`a` + Shift) still produces `A`; a terminal
/// that reports the shifted codepoint or a literal uppercase byte already
/// carries it. Ctrl and Alt combinations are shortcuts, not text.
pub fn typed_char(key: &KeyEvent) -> Option<char> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return None;
    }
    let KeyCode::Char(character) = key.code else {
        return None;
    };
    if key.modifiers.contains(KeyModifiers::SHIFT)
        && character.is_lowercase()
        && let Some(upper) = character.to_uppercase().next()
    {
        return Some(upper);
    }
    Some(character)
}

fn plain_character(key: &KeyEvent) -> Option<char> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    if let KeyCode::Char(c) = key.code {
        // Crossterm adds SHIFT when decoding a literal uppercase byte, so the
        // final M of a leaked report is not an unmodified key.
        (key.modifiers.is_empty()
            || (key.modifiers == KeyModifiers::SHIFT && c.is_ascii_uppercase()))
        .then_some(c)
    } else {
        None
    }
}

#[derive(Debug, PartialEq)]
enum Tail {
    Prefix,
    Complete,
    Other,
}

/// Classify one field of a mouse report. `None` means the field is valid.
/// `Some(Tail::Prefix)` marks an empty last field of an unfinished report.
fn field_verdict(index: usize, field: &str, complete: bool, last: bool) -> Option<Tail> {
    if field.is_empty() {
        return Some(if !complete && last {
            Tail::Prefix
        } else {
            Tail::Other
        });
    }
    if field.len() > 5 || !field.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(Tail::Other);
    }
    let Ok(value) = field.parse::<u16>() else {
        return Some(Tail::Other);
    };
    ((index == 0 && value > 255) || (complete && index > 0 && value == 0)).then_some(Tail::Other)
}

fn report_tail(text: &str) -> Tail {
    if matches!(text, "[" | "[<") {
        return Tail::Prefix;
    }
    let Some(body) = text.strip_prefix("[<") else {
        return Tail::Other;
    };
    if text.len() > 25 {
        return Tail::Other;
    }
    let complete = body.ends_with(['M', 'm']);
    let body = if complete {
        &body[..body.len() - 1]
    } else {
        body
    };
    let fields: Vec<_> = body.split(';').collect();
    if fields.len() > 3 {
        return Tail::Other;
    }
    for (index, field) in fields.iter().enumerate() {
        if let Some(verdict) = field_verdict(index, field, complete, index == fields.len() - 1) {
            return verdict;
        }
    }
    if !complete {
        Tail::Prefix
    } else if fields.len() == 3 {
        Tail::Complete
    } else {
        Tail::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }
    fn character(c: char) -> Event {
        Event::Key(KeyEvent::new(
            KeyCode::Char(c),
            if c.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            },
        ))
    }
    fn feed(filter: &mut EscapeMouseFilter, text: &str, now: Instant) {
        for c in text.chars() {
            filter.push(character(c), now);
        }
    }
    fn drain(filter: &mut EscapeMouseFilter) -> Vec<Event> {
        filter.ready.drain(..).map(Result::unwrap).collect()
    }

    #[test]
    fn escape_is_immediate_and_complete_mouse_tails_are_not_text() {
        for tail in ["[<35;112;45M", "[<0;1;1m", "[<64;112;45M"] {
            let mut filter = EscapeMouseFilter::default();
            let now = Instant::now();
            filter.push(key(KeyCode::Esc), now);
            assert_eq!(drain(&mut filter), [key(KeyCode::Esc)]);
            feed(&mut filter, tail, now);
            assert!(drain(&mut filter).is_empty());
            feed(&mut filter, "hello", now);
            assert_eq!(drain(&mut filter).len(), 5);
        }
    }

    #[test]
    fn ordinary_text_paste_and_malformed_reports_are_preserved() {
        let now = Instant::now();
        let literal = "[<35;112;45M";
        let mut filter = EscapeMouseFilter::default();
        feed(&mut filter, literal, now);
        assert_eq!(drain(&mut filter).len(), literal.len());
        filter.push(key(KeyCode::Esc), now);
        filter.push(Event::Paste(literal.into()), now);
        assert_eq!(
            drain(&mut filter),
            [key(KeyCode::Esc), Event::Paste(literal.into())]
        );
        for text in [
            "[hello",
            "[<35;112;xM",
            "[<999;112;45M",
            "[<35;0;45M",
            "[<35;112;45;1M",
        ] {
            filter.push(key(KeyCode::Esc), now);
            drain(&mut filter);
            feed(&mut filter, text, now);
            filter.expire(now + REPORT_WINDOW);
            let expected: Vec<_> = text.chars().map(character).collect();
            assert_eq!(drain(&mut filter), expected);
        }
    }

    #[test]
    fn partial_prefixes_and_late_text_are_replayed() {
        let mut filter = EscapeMouseFilter::default();
        let now = Instant::now();
        filter.push(key(KeyCode::Esc), now);
        drain(&mut filter);
        feed(&mut filter, "[<35;", now);
        assert!(drain(&mut filter).is_empty());
        filter.expire(now + REPORT_WINDOW);
        assert_eq!(drain(&mut filter).len(), 5);
        feed(&mut filter, "112;45M", now + REPORT_WINDOW);
        assert_eq!(drain(&mut filter).len(), 7);
    }

    #[tokio::test]
    async fn cancelling_next_does_not_lose_buffered_keys() {
        let source =
            futures_util::stream::iter([Ok(key(KeyCode::Esc)), Ok(key(KeyCode::Char('[')))])
                .chain(futures_util::stream::pending());
        let mut events = TerminalEvents::new(source);
        assert_eq!(events.next().await.unwrap().unwrap(), key(KeyCode::Esc));
        assert!(
            tokio::time::timeout(Duration::from_millis(1), events.next())
                .await
                .is_err()
        );
        assert_eq!(
            events.next().await.unwrap().unwrap(),
            key(KeyCode::Char('['))
        );
    }
}
