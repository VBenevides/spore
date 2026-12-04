//! Notices and the queued-follow-up strip stay visible only while intended.

use ratatui::{Terminal, backend::TestBackend};
use spore_tui::{ClientState, Editor, NOTICE_TTL, commands::Interaction};
use std::time::{Duration, Instant};

fn screen(width: u16, height: u16, state: &ClientState, editor: &Editor) -> String {
    let ui = Interaction::default();
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw_interactive(frame, state, editor, 0, &ui))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|row| {
            (0..width)
                .map(|column| buffer[(column, row)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn drafted(text: &str) -> Editor {
    let mut editor = Editor::default();
    for character in text.chars() {
        editor.insert(character);
    }
    editor
}

#[test]
fn a_notice_stays_for_ten_seconds_and_then_expires() {
    assert_eq!(NOTICE_TTL, Duration::from_secs(10));
    let mut state = ClientState::default();
    state.ready = true;
    state.note("Session auto resumed");

    assert!(
        !state.expire_notices(Instant::now() + Duration::from_secs(9)),
        "a fresh notice must stay"
    );
    assert!(screen(80, 24, &state, &Editor::default()).contains("Session auto resumed"));

    assert!(
        state.expire_notices(Instant::now() + NOTICE_TTL + Duration::from_millis(1)),
        "an expired notice must clear"
    );
    assert!(
        !screen(80, 24, &state, &Editor::default()).contains("Session auto resumed"),
        "the strip must not keep an expired notice"
    );
}

#[test]
fn a_new_notice_restarts_the_timer() {
    let mut state = ClientState::default();
    state.ready = true;
    state.note("first notice");
    state.expire_notices(Instant::now() + Duration::from_secs(9));
    state.note("second notice");

    assert!(
        !state.expire_notices(Instant::now() + Duration::from_secs(9)),
        "the newest notice must get the full ten seconds"
    );
    assert!(screen(80, 24, &state, &Editor::default()).contains("second notice"));
}

#[test]
fn automatic_continuation_notice_stays_above_the_composer() {
    for width in [40, 80, 120] {
        let mut state = ClientState::default();
        state.ready = true;
        state.continuing_detached();
        let text = screen(width, 24, &state, &Editor::default());
        let rows = text.lines().collect::<Vec<_>>();
        let notice_row = rows
            .iter()
            .position(|row| row.contains("[notice] Continuing detached context..."))
            .expect("a fitting automatic notice must appear in the strip");
        let composer = state.composer_area.get().unwrap();
        assert_eq!(notice_row + 2, usize::from(composer.y), "{text}");
        assert!(state.entries.is_empty());
        assert!(state.sections().is_empty());
    }
}

#[test]
fn queued_messages_show_in_the_strip_at_ordinary_sizes() {
    for (width, height) in [(100u16, 30u16), (80, 24), (60, 18)] {
        let mut state = ClientState::default();
        state.ready = true;
        state.queued.push_back("run the tests".into());
        let text = screen(width, height, &state, &drafted("draft"));
        assert!(
            text.contains("Queue (1)"),
            "the queue header must render at {width}x{height}: {text}"
        );
        assert!(
            text.contains("run the tests"),
            "the queued text must render at {width}x{height}: {text}"
        );
    }
}
