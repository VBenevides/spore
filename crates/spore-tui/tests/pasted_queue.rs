use serde_json::json;
use spore_protocol::Command;
use spore_tui::{ClientState, Editor, commands::Interaction, completion::Completion};

#[test]
fn completed_queue_directive_keeps_both_paste_payloads_until_dispatch() {
    // Both payloads deliberately have the same marker counts.
    let first = "á ".repeat(600) + "FIRST";
    let second = "β ".repeat(600) + "SECOND";
    let expected = format!("Prefácio {first}|{second}");
    let mut editor = Editor::default();
    editor.insert_paste("Prefácio ");
    editor.insert_paste(&first);
    editor.insert('|');
    editor.insert_paste(&second);
    editor.insert_paste("\n//send-qu");
    assert!(editor.text().contains("[Pasted text"));

    let mut completion = Completion::default();
    completion.refresh_with_workspace(&editor, true, &[], None);
    assert!(completion.is_open());
    assert!(completion.accept(&mut editor));
    assert!(editor.expanded_text().contains("//send-queue"));
    assert!(editor.undo());
    assert_eq!(editor.expanded_text(), format!("{expected}\n//send-qu"));
    assert!(editor.redo());

    let mut state = ClientState::default();
    state.ready = true;
    state.busy = true;
    state.active_turn = Some("turn-1".into());
    state.snapshot = json!({"session": "session-1"});
    let mut interaction = Interaction::default();
    assert!(
        interaction
            .submit(&editor.expanded_text(), &mut state)
            .unwrap()
            .is_none()
    );
    editor.clear();
    let queued = state
        .queued
        .pop_front()
        .expect("the pasted message is queued");
    assert_eq!(queued.text, expected);
    state.busy = false;
    let action = interaction
        .submit_queued(&queued, &mut state)
        .unwrap()
        .unwrap();
    let Command::Prompt { text, .. } = action.command else {
        panic!("expected the queued prompt");
    };
    assert_eq!(text, expected);
}

#[test]
fn history_navigation_restores_the_pasted_draft_not_just_its_marker() {
    let payload = "conteúdo\n".repeat(400) + "END";
    let mut editor = Editor::default();
    editor.load_history(vec!["older prompt".into()]);
    editor.insert_paste(&payload);
    assert!(editor.text().contains("[Pasted text"));
    editor.previous();
    assert_eq!(editor.expanded_text(), "older prompt");
    editor.next_history();
    assert!(editor.text().contains("[Pasted text"));
    assert!(editor.text().len() < 100, "the marker stays compact");
    assert_eq!(editor.expanded_text(), payload);
}

#[test]
fn completion_preserves_a_paste_after_the_cursor() {
    let payload = "尾 ".repeat(600) + "END";
    let mut editor = Editor::default();
    editor.insert_paste("/send-qu ");
    editor.insert_paste(&payload);
    editor.buffer_start();
    for _ in 0.."/send-qu".len() {
        editor.right();
    }
    let mut completion = Completion::default();
    completion.refresh_with_workspace(&editor, true, &[], None);
    assert!(completion.accept(&mut editor));
    assert_eq!(editor.expanded_text(), format!("/send-queue {payload}"));
    assert_eq!(editor.before_cursor(), "/send-queue ");
}
