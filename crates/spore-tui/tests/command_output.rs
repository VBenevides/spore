use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use spore_tui::{
    ClientState, Editor,
    commands::Interaction,
    sections::Kind,
    theme::{Theme, Token},
};

fn snapshot(directory: &std::path::Path, session: &str) -> Value {
    json!({"state_dir": directory, "session": session})
}

fn command_texts(state: &ClientState) -> Vec<String> {
    state
        .sections()
        .into_iter()
        .filter(|section| section.kind == Kind::Command)
        .map(|section| section.text)
        .collect()
}

#[test]
fn short_statuses_render_once_as_blue_blocks_not_in_the_status_strip() {
    let mut state = ClientState::default();
    state.ready = true;
    state.preferences.colors = true;
    state.command_note("Tool mode: ACT.");
    state.command_block("Goal active");
    assert_eq!(command_texts(&state), ["Tool mode: ACT.", "Goal active"]);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(
                frame,
                &state,
                &Editor::default(),
                0,
                &Interaction::default(),
            )
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let screen: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
    assert_eq!(screen.matches("Tool mode: ACT.").count(), 1, "{screen}");
    assert_eq!(screen.matches("Goal active").count(), 1, "{screen}");
    assert!(!screen.contains("[command]"), "{screen}");
    let blue = Theme::current(true).color(Token::Blue);
    let cell = buffer
        .content
        .iter()
        .position(|cell| cell.symbol() == "T" && cell.bg == blue);
    assert!(
        cell.is_some(),
        "short statuses need the blue block background"
    );
}

#[test]
fn statuses_survive_snapshots_reload_and_session_switches() {
    let root = tempfile::tempdir().unwrap();
    let identity = snapshot(root.path(), "session-a");
    let mut state = ClientState::default();
    state.accept_snapshot(identity.clone());
    state.command_note("First\u{1b} result");
    state.command_block("Second\nresult");
    state.accept_snapshot(identity.clone());
    assert_eq!(command_texts(&state), ["First result", "Second\nresult"]);
    let mut restored = ClientState::default();
    restored.accept_snapshot(identity.clone());
    assert_eq!(command_texts(&restored), command_texts(&state));
    restored.accept_snapshot(snapshot(root.path(), "session-b"));
    assert!(command_texts(&restored).is_empty());
    restored.command_note("Other session");
    restored.accept_snapshot(identity);
    assert_eq!(command_texts(&restored), ["First result", "Second\nresult"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = root.path().join("sessions/session-a/command-output.json");
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn page_results_stay_on_their_page_after_reload_and_new_prompts() {
    let root = tempfile::tempdir().unwrap();
    let identity = snapshot(root.path(), "session-a");
    let mut state = ClientState::default();
    state.accept_snapshot(identity.clone());
    state.pages.index = Some(0);
    state.pages.text = Some("Saved answer".into());
    state.command_note("Page zero status");
    state.pages.index = Some(1);
    state.command_note("Page one status");
    assert_eq!(command_texts(&state), ["Page one status"]);
    let mut restored = ClientState::default();
    restored.accept_snapshot(identity);
    restored.pages.index = Some(0);
    restored.pages.text = Some("Saved answer".into());
    assert_eq!(command_texts(&restored), ["Page zero status"]);
    restored.submitted("New prompt");
    assert!(command_texts(&restored).is_empty());
}

#[test]
fn results_before_and_during_a_turn_join_its_saved_page() {
    use spore_protocol::{Event, EventKind, Page};
    let root = tempfile::tempdir().unwrap();
    let identity = snapshot(root.path(), "session-a");
    let mut state = ClientState::default();
    state.accept_snapshot(identity.clone());
    state.command_note("Before turn");
    state.submitted("Prompt");
    state.command_note("During turn");
    assert_eq!(command_texts(&state), ["Before turn", "During turn"]);
    let page = Page {
        index: 0,
        prompt_id: 1,
        archived: None,
        favorite: false,
        detached: false,
    };
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::PageState { page, total: 1 },
        })
        .unwrap();
    let mut restored = ClientState::default();
    restored.accept_snapshot(identity);
    restored.pages.index = Some(0);
    restored.pages.text = Some("Saved answer".into());
    assert_eq!(command_texts(&restored), ["Before turn", "During turn"]);
}

#[cfg(unix)]
#[test]
fn unsafe_targets_and_invalid_session_ids_are_not_written() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    std::fs::write(&outside, "unchanged").unwrap();
    let parent = root.path().join("sessions/session-a");
    std::fs::create_dir_all(&parent).unwrap();
    symlink(&outside, parent.join("command-output.json")).unwrap();
    let mut state = ClientState::default();
    state.accept_snapshot(snapshot(root.path(), "session-a"));
    state.command_note("Do not follow symlinks");
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "unchanged");
    assert!(
        state
            .notes
            .back()
            .unwrap()
            .contains("Could not save command output")
    );
    state.accept_snapshot(snapshot(root.path(), "../escaped"));
    state.command_note("Invalid session");
    assert!(!root.path().join("escaped").exists());
}
