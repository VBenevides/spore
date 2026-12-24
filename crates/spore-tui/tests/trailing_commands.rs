use serde_json::json;
use spore_protocol::Command;
use spore_tui::{
    ClientState,
    commands::{Interaction, Mode, Pending},
    completion::SkillSpec,
};

fn prompt(action: Option<spore_tui::commands::Action>) -> String {
    let action = action.expect("prompt action");
    assert!(matches!(action.pending, Pending::Turn));
    match action.command {
        Command::Prompt { text, .. } => text,
        other => panic!("expected Prompt, got {other:?}"),
    }
}

#[test]
fn skill_tokens_are_prompt_text_and_multiple_are_preserved() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.skills = vec![
        SkillSpec {
            name: "one".into(),
            description: String::new(),
            model_invocable: false,
        },
        SkillSpec {
            name: "two".into(),
            description: String::new(),
            model_invocable: false,
        },
    ];
    assert_eq!(
        prompt(ui.submit("/skill:one", &mut state).unwrap()),
        "/skill:one"
    );
    assert_eq!(
        prompt(ui.submit("/skill:one /skill:two", &mut state).unwrap()),
        "/skill:one /skill:two"
    );
    assert_eq!(
        prompt(
            ui.submit("Fix the bug /skill:one /skill:two", &mut state)
                .unwrap()
        ),
        "Fix the bug /skill:one /skill:two"
    );
}

#[test]
fn double_slash_sends_a_literal_prompt_without_directives() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert_eq!(prompt(ui.submit("//nope", &mut state).unwrap()), "/nope");
    assert_eq!(
        prompt(ui.submit("//Fix /clear", &mut state).unwrap()),
        "/Fix /clear"
    );
    assert!(!ui.take_clear_composer());
}

#[test]
fn double_slash_before_a_known_command_runs_the_command() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(ui.submit("//clear", &mut state).unwrap().is_none());
    assert!(ui.take_clear_composer());
    assert!(ui.submit("asdada //clear", &mut state).unwrap().is_none());
    assert!(ui.take_clear_composer());
    // The escape still covers text that names no command.
    assert_eq!(
        prompt(ui.submit("//clearx", &mut state).unwrap()),
        "/clearx"
    );
}

#[test]
fn a_closing_btw_sends_the_message_as_a_side_question() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("what changed /btw", &mut state).unwrap().unwrap();
    assert!(
        matches!(&action.command, Command::Btw { text, .. } if text == "what changed"),
        "{:?}",
        action.command
    );
    let action = ui.submit("/btw what changed", &mut state).unwrap().unwrap();
    assert!(matches!(&action.command, Command::Btw { text, .. } if text == "what changed"));
    assert!(ui.submit("/btw", &mut state).is_err());
}

#[test]
fn a_side_question_is_accepted_during_an_active_turn() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.busy = true;
    let action = ui
        .submit("/btw why is the sky blue", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(&action.command, Command::Btw { text, .. } if text == "why is the sky blue"));
    let action = ui
        .submit("why is the sky blue /btw", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(&action.command, Command::Btw { text, .. } if text == "why is the sky blue"));
}

#[test]
fn a_side_question_during_a_turn_keeps_the_running_turn_primary() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.active_turn = Some("running".into());
    let action = ui.submit("/btw question", &mut state).unwrap().unwrap();
    ui.track("btw".into(), action.pending);
    ui.receive(
        &json!({"id":"btw","result":{"accepted":true,"detached":true,"turn_id":"side"}}),
        &mut state,
    );
    // The side question runs on its own agent, so it neither waits nor takes
    // over the turn the composer reports.
    assert_eq!(state.active_turn.as_deref(), Some("running"));
    assert_eq!(state.command_note, None);
}

#[test]
fn a_sent_turn_never_opens_the_pending_modal() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/btw question", &mut state).unwrap().unwrap();
    ui.track("btw".into(), action.pending);
    assert!(
        matches!(ui.mode, Mode::Chat),
        "a turn must not open a modal"
    );

    // A command response still keeps the visible pending window.
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/adhd on", &mut state).unwrap().unwrap();
    ui.track("adhd".into(), action.pending);
    assert!(matches!(ui.mode, Mode::Waiting(_)), "a command still waits");
}

#[test]
fn trailing_help_and_hotkeys_run_while_the_prompt_is_sent() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("Fix the bug\n/help", &mut state).unwrap();
    assert_eq!(state.help_scroll, Some(0));
    assert_eq!(prompt(action), "Fix the bug");

    let action = ui.submit("Fix the bug /session", &mut state).unwrap();
    assert!(state.entries.iter().any(|entry| entry.role == "command"));
    assert_eq!(prompt(action), "Fix the bug");

    let action = ui.submit("line1\n  line2\n/help", &mut state).unwrap();
    assert_eq!(prompt(action), "line1\n  line2");
}

#[test]
fn clear_clears_the_composer_and_never_sends() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(ui.submit("/clear", &mut state).unwrap().is_none());
    assert!(ui.take_clear_composer());
    assert!(
        ui.submit("Fix the bug\n/clear", &mut state)
            .unwrap()
            .is_none()
    );
    assert!(ui.take_clear_composer());
}

#[test]
fn fs_inserts_quotes_and_appends_to_a_prompt() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    assert!(
        ui.submit("/fs /tmp/My Folder", &mut state)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        ui.take_composer_replacement().as_deref(),
        Some("\"/tmp/My Folder\"")
    );

    let action = ui.submit("Fix\n/fs /tmp/x", &mut state).unwrap();
    assert_eq!(prompt(action), "Fix\n/tmp/x");

    assert!(ui.submit("/fs", &mut state).unwrap().is_none());
    assert!(
        state
            .command_note
            .as_deref()
            .unwrap()
            .contains("Usage: /fs")
    );
}

#[test]
fn chained_adhd_keeps_the_prompt_for_after_the_command_response() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui
        .submit("Fix the bug\n/adhd on", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(action.command, Command::SetAdhd { enabled: true }));
    assert_eq!(ui.take_deferred_prompt().as_deref(), Some("Fix the bug"));
    ui.track("adhd".into(), action.pending);
    ui.receive(
        &json!({"id":"adhd","result":{"session":"s","mode":"act","adhd":true}}),
        &mut state,
    );
    assert!(ui.take_deferred_prompt().is_none(), "already taken");
}

#[test]
fn interactive_commands_with_a_prompt_are_rejected_without_losing_input() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let error = match ui.submit("Fix the bug\n/model", &mut state) {
        Err(error) => error,
        Ok(_) => panic!("/model must be solo"),
    };
    assert!(error.contains("must be sent alone"), "{error}");
    assert!(ui.submit("/model", &mut state).is_ok());
}

#[test]
fn unknown_trailing_slash_text_stays_literal_but_a_solo_unknown_command_fails() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("Fix\n/nope", &mut state).unwrap();
    assert_eq!(prompt(action), "Fix\n/nope");
    assert!(ui.submit("/nope", &mut state).is_err());
}
