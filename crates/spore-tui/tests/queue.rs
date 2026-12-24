use ratatui::{Terminal, backend::TestBackend};
use spore_protocol::Command;
use spore_tui::{ClientState, Editor, commands::Interaction};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n0000";

fn render_rows(state: &ClientState, editor: &Editor) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(frame, state, editor, 0, &Interaction::default())
        })
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .chunks(100)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

fn drafted(text: &str) -> Editor {
    let mut editor = Editor::default();
    for character in text.chars() {
        editor.insert(character);
    }
    editor
}

#[test]
fn queue_strip_shows_the_header_and_only_the_last_three_messages() {
    let mut state = ClientState::default();
    state.ready = true;
    for text in ["first queue", "second queue", "third queue", "fourth queue"] {
        state.queued.push_back(text.into());
    }
    let rows = render_rows(&state, &drafted("composer draft"));
    let text = rows.join("\n");

    assert!(text.contains("Queue (4)"), "{text}");
    assert!(text.contains("Alt+Up recalls the last"), "{text}");
    assert!(text.contains("[2/4] second queue"), "{text}");
    assert!(text.contains("[3/4] third queue"), "{text}");
    assert!(text.contains("[4/4] fourth queue"), "{text}");
    assert!(!text.contains("first queue"), "{text}");
    assert!(text.contains("composer draft"), "{text}");
}

#[test]
fn queue_strip_renders_a_single_item_and_keeps_the_composer_draft() {
    let mut state = ClientState::default();
    state.ready = true;
    state.queued.push_back("only queued".into());
    let rows = render_rows(&state, &drafted("keep this draft"));
    let text = rows.join("\n");

    assert!(text.contains("Queue (1)"), "{text}");
    assert!(text.contains("[1/1] only queued"), "{text}");
    assert!(text.contains("keep this draft"), "{text}");
}

#[test]
fn an_image_queued_with_a_follow_up_reaches_the_next_turn() {
    let directory = tempfile::tempdir().unwrap();
    let images = directory.path().join("images");
    std::fs::create_dir_all(&images).unwrap();
    let mut interaction = Interaction::default();
    interaction
        .attach_image_bytes(PNG, directory.path(), Some((&images, "session-1")))
        .unwrap();
    let attached = interaction.pending_attachments()[0].clone();
    let mut state = ClientState::default();
    state.busy = true;

    // A trailing directive queues this prompt with its image while the turn is
    // active. It changes no persistent mode and writes no command output.
    let queued = interaction
        .submit("look at [Image 1] //send-queue", &mut state)
        .unwrap();
    assert!(queued.is_none(), "a busy turn queues the prompt");
    assert_eq!(
        state.notes.back().map(String::as_str),
        Some("Queued for after the current turn.")
    );
    assert!(state.command_note.is_none());
    assert!(
        state.entries.is_empty(),
        "queue feedback is not command output"
    );
    assert!(
        interaction.pending_attachments().is_empty(),
        "the image leaves the composer with the queued text"
    );
    let waiting = state.queued.back().expect("the follow-up waits");
    assert_eq!(waiting.attachments, vec![attached.clone()]);

    // The automatic follow-up sends the image with the text.
    state.busy = false;
    let queued = state.queued.pop_front().unwrap();
    let action = interaction.submit_queued(&queued, &mut state).unwrap();
    match action.expect("a queued turn starts").command {
        Command::Prompt { text, attachments } => {
            assert_eq!(text, "look at [Image 1]");
            assert_eq!(attachments, [attached]);
        }
        other => panic!("expected a prompt, got {other:?}"),
    }
    assert!(
        interaction.pending_attachments().is_empty(),
        "the queued image is not left behind as a pending attachment"
    );
}
