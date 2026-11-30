use spore_tui::redraw::Redraw;
use std::time::{Duration, Instant};
#[test]
fn idle_has_no_deadline_and_active_clock_is_bounded() {
    let start = Instant::now();
    let mut schedule = Redraw::default();
    assert!(schedule.ready(start, false));
    schedule.drawn(start);
    for millis in 1..60_000 {
        assert!(!schedule.ready(start + Duration::from_millis(millis), false));
    }
    assert!(schedule.deadline(start, false).is_none());
    let mut frames = 0;
    for millis in 1..60_000 {
        let now = start + Duration::from_millis(millis);
        if schedule.ready(now, true) {
            frames += 1;
            schedule.drawn(now);
        }
    }
    assert_eq!(frames, 239);
}
#[test]
fn streaming_coalesces_bursts_without_delaying_keyboard_beyond_one_frame() {
    let start = Instant::now();
    let mut schedule = Redraw::default();
    let mut frames = 0;
    for millis in 0..60_000 {
        let now = start + Duration::from_millis(millis);
        schedule.changed();
        if schedule.ready(now, true) {
            frames += 1;
            schedule.drawn(now);
        }
    }
    assert!(frames <= 60_000 / 33 + 1);
    assert!(frames > 1700);
    let now = start + Duration::from_secs(60);
    schedule.changed();
    assert!(schedule.deadline(now, false).unwrap() <= now + Duration::from_millis(33));
}

#[test]
fn input_uses_a_shorter_deadline_without_changing_streaming_cadence() {
    let start = Instant::now();
    let mut schedule = Redraw::default();
    schedule.drawn(start);
    schedule.input_changed();
    schedule.changed();
    assert!(!schedule.ready(start + Duration::from_millis(15), true));
    let input_frame = start + Duration::from_millis(16);
    assert!(schedule.ready(input_frame, true));
    schedule.drawn(input_frame);
    assert!(schedule.deadline(input_frame, false).is_none());

    schedule.changed();
    assert_eq!(
        schedule.deadline(input_frame, true),
        Some(input_frame + Duration::from_millis(33))
    );
    let after_pause = start + Duration::from_secs(1);
    schedule.input_changed();
    assert!(schedule.ready(after_pause, false));
}
