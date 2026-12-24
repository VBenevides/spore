//! One loop glyph for a running service. The frame follows the clock, so a
//! redraw without a new tick shows the same frame.
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Frame positions for a running service.
pub const GLYPHS: [&str; 4] = ["◐", "◓", "◑", "◒"];
/// Portable frame positions for an ASCII terminal.
pub const ASCII_GLYPHS: [&str; 4] = ["|", "/", "-", "\\"];
/// Mark for a service that no longer runs. A hollow circle reads as the idle
/// form of the half-filled frames, and it stays distinct from the `·` badge
/// separator.
pub const STOPPED: &str = "○";
/// Length of one frame.
pub const PHASE: Duration = Duration::from_millis(250);

fn origin_cell() -> &'static OnceLock<Instant> {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    &ORIGIN
}

/// First frame reference. Every service glyph uses this one clock.
pub fn origin() -> Instant {
    *origin_cell().get_or_init(Instant::now)
}

fn frame(millis: u128) -> usize {
    (millis / PHASE.as_millis() % GLYPHS.len() as u128) as usize
}

/// Glyph for a running service at `now`. Two draws at one clock value show one
/// frame. An `Instant` before the origin shows the first frame.
pub fn glyph(now: Instant, ascii: bool) -> &'static str {
    let millis = now.saturating_duration_since(origin()).as_millis();
    let frames = if ascii { ASCII_GLYPHS } else { GLYPHS };
    frames[frame(millis)]
}

/// Glyph for a panel that reads the wall clock instead of an `Instant`.
pub fn wall_glyph(ascii: bool) -> &'static str {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let frames = if ascii { ASCII_GLYPHS } else { GLYPHS };
    frames[frame(millis)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_clock_value_shows_one_frame() {
        let now = origin() + PHASE;
        assert_eq!(glyph(now, false), glyph(now, false));
        assert_ne!(glyph(now, false), glyph(now + PHASE, false));
        assert_eq!(glyph(now, false), GLYPHS[1]);
        assert_eq!(glyph(now, true), ASCII_GLYPHS[1]);
    }

    #[test]
    fn frames_advance_in_order_and_wrap() {
        let start = origin() + PHASE * 4;
        assert_eq!(glyph(start, false), GLYPHS[0]);
        assert_eq!(glyph(start + PHASE, false), GLYPHS[1]);
        assert_eq!(glyph(start + PHASE * 4, false), GLYPHS[0]);
    }
}
