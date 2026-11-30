//! Event-driven redraw deadlines with bounded streaming and active-clock work.
use std::time::{Duration, Instant};
#[derive(Default)]
pub struct Redraw {
    last: Option<Instant>,
    dirty: bool,
    input_dirty: bool,
}
impl Redraw {
    pub fn changed(&mut self) {
        self.dirty = true;
    }
    /// Prioritize composer input while still grouping rapid edits into frames.
    pub fn input_changed(&mut self) {
        self.input_dirty = true;
    }
    pub fn drawn(&mut self, now: Instant) {
        self.last = Some(now);
        self.dirty = false;
        self.input_dirty = false;
    }
    pub fn deadline(&self, now: Instant, active: bool) -> Option<Instant> {
        match self.last {
            None => Some(now),
            Some(last) if self.input_dirty => Some((last + Duration::from_millis(16)).max(now)),
            Some(last) if self.dirty => Some((last + Duration::from_millis(33)).max(now)),
            Some(last) if active => Some((last + Duration::from_millis(250)).max(now)),
            _ => None,
        }
    }
    pub fn ready(&self, now: Instant, active: bool) -> bool {
        self.deadline(now, active).is_some_and(|d| d <= now)
    }
}

/// Report whether the terminal size differs from the last drawn size.
/// The first frame and every resize return true, so the caller repaints fully.
pub fn resized(drawn: &mut Option<(u16, u16)>, size: (u16, u16)) -> bool {
    let changed = *drawn != Some(size);
    *drawn = Some(size);
    changed
}

#[cfg(test)]
mod tests {
    use super::resized;
    #[test]
    fn first_frame_and_each_new_size_require_a_full_repaint() {
        let mut drawn = None;
        assert!(resized(&mut drawn, (80, 24)));
        assert!(!resized(&mut drawn, (80, 24)));
        assert!(resized(&mut drawn, (120, 24)));
        assert!(resized(&mut drawn, (80, 24)));
        assert!(!resized(&mut drawn, (80, 24)));
    }
}
