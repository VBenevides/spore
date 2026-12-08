use serde_json::json;
use spore_protocol::Command;
use spore_tui::{
    ClientState,
    commands::{Interaction, Mode, Pending},
};

#[test]
fn session_subcommands_dispatch_and_reject_invalid_arguments() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.snapshot = json!({"session":"current"});
    let action = ui.submit("/session delete", &mut state).unwrap().unwrap();
    assert!(
        matches!(action.command, Command::DeleteSession { session, target: None } if session == "current")
    );
    assert!(matches!(action.pending, Pending::DeleteSession));
    let action = ui.submit("/session trash", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::ListSessionTrash));
    assert!(matches!(action.pending, Pending::SessionTrash));
    assert!(ui.submit("/session", &mut state).unwrap().is_none());
    for text in [
        "/session delete other",
        "/session trash extra",
        "/session unknown",
        "keep this prompt\n/session delete",
        "keep this prompt\n/session trash",
    ] {
        assert!(ui.submit(text, &mut state).is_err(), "{text}");
    }
}

#[test]
fn project_trash_picker_restores_without_resuming() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.snapshot = json!({"session":"current"});
    let action = ui.submit("/session trash", &mut state).unwrap().unwrap();
    ui.track("trash".into(), action.pending);
    ui.receive(
        &json!({"id":"trash","result":{"sessions":[{
            "id":"deleted", "preview":"Fix tests", "workspace":"/work", "deleted_at":100
        }]}}),
        &mut state,
    );
    let Mode::Picker(picker) = &ui.mode else {
        panic!("expected trash picker")
    };
    assert!(picker.title.contains("trash"));
    let restore = ui.choose().unwrap();
    assert!(matches!(restore.command, Command::RestoreSession { session } if session == "deleted"));
    assert!(matches!(restore.pending, Pending::RestoreSession));
    ui.track("restore".into(), restore.pending);
    ui.receive(
        &json!({"id":"restore","result":{"restored":"deleted"}}),
        &mut state,
    );
    assert_eq!(state.snapshot["session"], "current");
    assert!(state.command_note.as_deref().unwrap().contains("/resume"));
}

#[test]
fn deleted_session_reply_explains_the_restore_window() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.snapshot = json!({"session":"current"});
    let action = ui.submit("/session delete", &mut state).unwrap().unwrap();
    ui.track("delete".into(), action.pending);
    ui.receive(
        &json!({"id":"delete","result":{"session":"fresh"}}),
        &mut state,
    );
    assert!(state.command_note.as_deref().unwrap().contains("7 days"));
}
