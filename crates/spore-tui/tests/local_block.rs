use ratatui::{Terminal, backend::TestBackend};
use spore_protocol::EventKind;
use spore_tui::{ClientState, Editor};

fn apply(state: &mut ClientState, kind: EventKind) {
    state
        .apply(spore_protocol::Event {
            sequence: 1,
            turn_id: None,
            kind,
        })
        .unwrap();
}

fn render(state: &ClientState) -> String {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw(frame, state, &Editor::default(), 0))
        .unwrap();
    let buffer = terminal.backend().buffer();
    buffer.content.iter().map(|cell| cell.symbol()).collect()
}

#[test]
fn a_job_block_is_one_yellow_transcript_row() {
    let mut state = ClientState::default();
    apply(&mut state, EventKind::LocalBlock {
        kind: "job".into(),
        text: "The job build finished with status succeeded.\n- Job objective: ship it\nNext steps: Acknowledge the job and ask to analyze the result".into(),
    });
    let entry = state.entries.last().expect("block entry");
    assert_eq!(entry.role, "job");
    assert!(entry.text.contains("Job objective: ship it"));
    // It is a transcript block, not a strip notice.
    assert!(state.command_note.is_none());
    let text = render(&state);
    assert!(text.contains("The job build finished"), "{text}");
}

#[test]
fn unsafe_terminal_sequences_are_removed_from_a_host_block() {
    let mut state = ClientState::default();
    apply(
        &mut state,
        EventKind::LocalBlock {
            kind: "job".into(),
            text: "before\u{1b}[2Jafter\u{7}".into(),
        },
    );
    let entry = state.entries.last().expect("block entry");
    assert!(!entry.text.contains('\u{1b}'), "{:?}", entry.text);
    assert!(!entry.text.contains('\u{7}'), "{:?}", entry.text);
    assert!(entry.text.contains("before") && entry.text.contains("after"));
}

#[test]
fn an_unknown_block_kind_uses_the_plain_local_block() {
    let mut state = ClientState::default();
    apply(
        &mut state,
        EventKind::LocalBlock {
            kind: "other".into(),
            text: "note".into(),
        },
    );
    assert_eq!(state.entries.last().unwrap().role, "command");
    // Every local block is a transcript row, so it never doubles as a strip note.
    assert!(state.command_note.is_none());
}

#[test]
fn the_overlay_shows_the_memory_report_over_the_conversation() {
    let mut state = ClientState::default();
    state.overlay_text = Some("Spore memory\n- parsed records kept in memory: 41.0 MB".into());
    state.help_scroll = Some(0);
    let text = render(&state);
    assert!(text.contains("Spore memory"), "{text}");
    assert!(text.contains("parsed records kept in memory"), "{text}");
    assert!(
        text.contains("Memory · Wheel/Up/Down scroll · Esc close"),
        "{text}"
    );
}
