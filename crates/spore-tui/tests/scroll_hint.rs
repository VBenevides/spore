//! A scroll hint sits above the working strip while the reader is away from the
//! newest line of a view, and disappears once the view is back on it.

use ratatui::{Terminal, backend::TestBackend};
use spore_tui::{ClientState, Editor, commands::Interaction};

const WIDTH: u16 = 100;
const HEIGHT: u16 = 24;

fn rows(state: &ClientState) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw(frame, state, &Editor::default(), 0))
        .unwrap();
    (0..HEIGHT)
        .map(|y| {
            (0..WIDTH)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol().to_string())
                .collect()
        })
        .collect()
}

fn hint_row(rows: &[String]) -> Option<(usize, String)> {
    rows.iter()
        .enumerate()
        .find(|(_, row)| row.contains("Ctrl+End"))
        .map(|(index, row)| (index, row.trim_end().to_string()))
}

fn state_with_prompt() -> ClientState {
    let mut state = ClientState::default();
    state.accept_snapshot(serde_json::json!({
        "model": "test",
        "mode": "act",
        "isolation": {"backend": "none", "filesystem": false},
        "messages": [],
    }));
    state.submitted("first question");
    state.busy = false;
    for index in 0..40 {
        state.entries.push(spore_tui::Entry {
            role: "tool".into(),
            text: format!("output line {index}"),
            turn: None,
            tool_id: None,
            images: Vec::new(),
        });
    }
    state
}

/// Scroll back by `lines`, after one render reports the real scroll bound.
fn scroll_up(state: &mut ClientState, lines: u16) {
    let _ = rows(state);
    state.scroll_up(lines);
}

#[test]
fn scrolled_transcript_shows_a_centered_hint_above_the_working_strip() {
    let mut state = state_with_prompt();
    assert!(
        hint_row(&rows(&state)).is_none(),
        "the hint must stay away while the last line is on screen"
    );

    scroll_up(&mut state, 10);
    assert!(state.scrolled_back() > 0);
    let rendered = rows(&state);
    let (index, row) = hint_row(&rendered).expect("scrolled view shows the hint");
    assert!(row.contains("Jump to latest message"), "{row}");
    assert!(row.contains("Ctrl+End"), "{row}");
    // The pill is centered on its row and sits just above the working strip.
    let full = rendered[index].trim_matches(|character| character == '\u{2502}');
    let left = full
        .chars()
        .take_while(|character| *character == ' ')
        .count();
    let right = full
        .chars()
        .rev()
        .take_while(|character| *character == ' ')
        .count();
    assert!(
        left.abs_diff(right) <= 1,
        "the pill is centered: {left} | {right} | {full}"
    );
    assert!(
        row.trim_matches(|c: char| c == '\u{2502}' || c == ' ')
            .starts_with("↓ Jump to latest message"),
        "{row}"
    );
    // It floats on the last conversation row, directly above the working strip.
    state.busy = true;
    state.activity.start(std::time::Instant::now());
    state.status = "Model running".into();
    let working_rows = rows(&state);
    let (hint, _) = hint_row(&working_rows).expect("the hint survives a running turn");
    let working = working_rows
        .iter()
        .position(|row| row.contains("Working - "))
        .expect("the working strip renders");
    assert!(
        hint < working,
        "the hint stays above the working strip: {hint} {working}"
    );
    state.busy = false;

    // Ctrl+End clears the offset and the hint goes with it.
    state.scroll_page_bottom();
    assert!(hint_row(&rows(&state)).is_none());
}

#[test]
fn the_hint_is_a_click_target_that_clears_with_the_jump() {
    let mut state = state_with_prompt();
    scroll_up(&mut state, 10);
    let rendered = rows(&state);
    let (index, _) = hint_row(&rendered).expect("scrolled view shows the hint");
    let area = state
        .scroll_hint
        .get()
        .expect("the hint publishes its rect");
    assert_eq!(usize::from(area.y), index);
    assert_eq!(area.height, 1);
    // The pill is clickable across its whole width, including the padding.
    assert!(state.scroll_hint_at(area.x, area.y));
    assert!(state.scroll_hint_at(area.x + area.width - 1, area.y));
    assert!(!state.scroll_hint_at(area.x.saturating_sub(1), area.y));
    assert!(!state.scroll_hint_at(area.x, area.y + 1));
    // The label the reader sees sits inside the hit rect.
    let arrow = rendered[index].find('↓').unwrap() as u16;
    assert!(area.x <= arrow && arrow < area.right());

    // Ctrl+End and a click on the pill share the same effect, and the next frame
    // takes the hit rect away so it cannot swallow a later click.
    state.scroll_page_bottom();
    let _ = rows(&state);
    assert!(state.scroll_hint.get().is_none());
    assert!(!state.scroll_hint_at(area.x, area.y));
}

#[test]
fn an_older_page_offers_the_end_of_that_page() {
    let mut state = state_with_prompt();
    state
        .pages
        .load(
            &serde_json::json!({
                "index": 1, "total": 3, "text": "older answer", "offset": 0,
            }),
            false,
        )
        .unwrap();
    state.pages.scroll = 12;
    let rendered = rows(&state);
    let (_, row) = hint_row(&rendered).expect("scrolled page shows the hint");
    assert!(row.contains("Jump to end of page"), "{row}");
    assert!(!row.contains("latest message"), "{row}");
}

/// Render one frame and hold the reading position, as the live loop does.
fn render_held(state: &mut ClientState) {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw(frame, state, &Editor::default(), 0))
        .unwrap();
    state.hold_transcript_position();
}

fn entry(text: &str) -> spore_tui::Entry {
    spore_tui::Entry {
        role: "tool".into(),
        text: text.into(),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    }
}

#[test]
fn e12_a_held_view_keeps_the_same_hint_while_output_arrives() {
    let mut state = state_with_prompt();
    render_held(&mut state);
    state.scroll_up(10);
    render_held(&mut state);
    let first = state
        .scroll_hint
        .get()
        .expect("a scrolled view shows the hint");
    let before = rows(&state);
    let (_, first_row) = hint_row(&before).expect("hint row");

    for index in 40..48 {
        state.entries.push(entry(&format!("output line {index}")));
    }
    render_held(&mut state);

    let second = state
        .scroll_hint
        .get()
        .expect("the hint stays visible while output arrives");
    let after = rows(&state);
    let (_, second_row) = hint_row(&after).expect("hint row after growth");
    assert_eq!(first, second, "the pill does not move between frames");
    assert_eq!(first_row, second_row, "the label does not flicker");
    assert_eq!(before, after, "the visible rows stay still");
}

#[test]
fn e13_a_hint_click_reaches_the_end_resumes_following_and_selects_nothing() {
    let mut state = state_with_prompt();
    scroll_up(&mut state, 10);
    let _ = rows(&state);
    let pill = state.scroll_hint.get().expect("hint rect");
    if let Some(composer) = state.composer_area.get() {
        assert!(
            pill.y < composer.y || pill.y >= composer.bottom(),
            "the pill {pill:?} never shares a row with the composer {composer:?}"
        );
    }
    assert!(state.selection.is_none() && state.transcript_selection.is_none());

    // A click on the pill runs the same jump as Ctrl+End.
    assert!(state.scroll_hint_at(pill.x + pill.width / 2, pill.y));
    state.scroll_page_bottom();
    assert_eq!(state.scrolled_back(), 0);
    assert!(state.selection.is_none() && state.transcript_selection.is_none());
    let _ = rows(&state);
    assert!(
        state.scroll_hint.get().is_none(),
        "the jump takes the hint away"
    );

    // Following resumed, so a fresh row lands at the end of the view.
    state.entries.push(entry("fresh row"));
    let rendered = rows(&state);
    assert!(
        rendered.iter().any(|row| row.contains("fresh row")),
        "new rows show at the end again"
    );
}

#[test]
fn e14_a_panel_hides_the_hint_and_ctrl_end_still_works() {
    let mut state = state_with_prompt();
    scroll_up(&mut state, 10);
    let mut interaction = Interaction::default();
    let _ = interaction.submit("/model", &mut state).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(frame, &state, &Editor::default(), 0, &interaction)
        })
        .unwrap();
    assert!(
        state.scroll_hint.get().is_none(),
        "a panel keeps the hint hidden"
    );
    assert!(state.scrolled_back() > 0);

    state.scroll_page_bottom();
    assert_eq!(state.scrolled_back(), 0, "Ctrl+End still reaches the end");
}
