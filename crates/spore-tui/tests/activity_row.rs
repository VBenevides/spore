use ratatui::{Terminal, backend::TestBackend};
use spore_tui::{ClientState, Editor};
use std::time::{Duration, Instant};
#[test]
fn active_phase_and_time_appear_once_above_the_input_and_stop_on_disconnect() {
    let mut state = ClientState::default();
    state.submitted("prompt");
    state
        .activity
        .start(Instant::now() - Duration::from_secs(3661));
    state.status = "Running read".into();
    let mut editor = Editor::default();
    for c in "editable draft".chars() {
        editor.insert(c);
    }
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal
        .draw(|f| spore_tui::ui::draw(f, &state, &editor, 0))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let rows = (0..24)
        .map(|y| {
            (0..100)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>();
    let status = rows
        .iter()
        .position(|r| r.contains("01h 01m 01s"))
        .expect("live elapsed row");
    let input = rows
        .iter()
        .position(|r| r.contains("editable draft"))
        .unwrap();
    assert!(rows[status].contains("Working - 01h 01m 01s - Running Tool (read)"));
    assert_eq!(
        status + 3,
        input,
        "the border row sits between the strip and the input"
    );
    assert_eq!(
        rows.iter()
            .filter(|r| r.contains("Running Tool (read)"))
            .count(),
        1
    );
    assert!(!rows[0].contains("Running Tool"));
    assert!(!rows[23].contains("Running Tool"));
    state.disconnected();
    terminal
        .draw(|f| spore_tui::ui::draw(f, &state, &editor, 0))
        .unwrap();
    assert!(
        !terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
            .contains("Working -")
    );
}
#[test]
fn submission_waits_for_execution_before_starting_the_live_clock() {
    let mut state = ClientState::default();
    state.submitted("waiting");
    assert!(!state.activity.started());
    assert!(!state.working_status(Instant::now()).contains("00h"));
    assert_eq!(
        spore_tui::activity::format_elapsed(Duration::from_secs(360_061)),
        "100h 01m 01s"
    );
    state.queued.push_back("queued draft".into());
    assert_eq!(state.queued.len(), 1);
    assert!(!state.activity.started());
}
