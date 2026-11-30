use serde_json::json;
use spore_protocol::Command;
use spore_tui::{
    ClientState,
    commands::{Interaction, Mode, PickerKind},
};

fn login(ui: &mut Interaction, state: &mut ClientState, id: &str) {
    let action = ui.submit("/login codex", state).unwrap().unwrap();
    ui.track(id.into(), action.pending);
    ui.receive(&json!({"id":id,"result":{"provider":"codex","method":"oauth","url":"https://auth.openai.com/oauth/authorize?state=fixture","automatic":true}}),state);
}
#[test]
fn automatic_completion_preserves_paste_and_ignores_cancelled_attempts() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    login(&mut ui, &mut state, "start");
    assert!(ui.masked());
    assert!(ui.instructions().join(" ").contains("also paste"));
    let action = ui
        .submit("fixture-code#fixture", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(action.command, Command::LoginComplete { .. }));
    ui.track("manual".into(), action.pending);
    assert!(ui.consume_login_notification(
        &json!({"method":"login","params":{"login_id":"start","status":"completing"}}),
        &mut state
    ));
    assert!(matches!(ui.mode, Mode::Waiting(_)));
    assert!(ui.consume_login_notification(
        &json!({"id":"manual","error":{"message":"already completing"}}),
        &mut state
    ));
    assert!(state.notes.is_empty());
    assert!(state.command_note.is_none());
    ui.consume_login_notification(&json!({"method":"login","params":{"login_id":"start","status":"success","message":"Signed in."}}),&mut state);
    assert!(matches!(ui.mode, Mode::Chat));
    assert!(
        ui.settings.is_some(),
        "successful login returns to the settings window"
    );
    assert_eq!(state.command_note.as_deref(), Some("Signed in."));
    assert!(state.notes.is_empty());
    login(&mut ui, &mut state, "new");
    ui.cancel();
    ui.consume_login_notification(
        &json!({"method":"login","params":{"login_id":"new","status":"failed","message":"stale"}}),
        &mut state,
    );
    assert!(state.notes.is_empty(), "stale failures are ignored");
    assert_eq!(state.command_note.as_deref(), Some("Signed in."));
    assert!(matches!(ui.mode, Mode::Chat));
    assert!(
        ui.settings.is_some(),
        "cancelled login keeps the settings window"
    );
}
#[test]
fn model_picker_adds_a_provider_and_free_text_model_then_selects_the_saved_pair() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    ui.track("models".into(), action.pending);
    ui.receive(&json!({"id":"models","result":{"models":[{"provider":"codex","id":"default","label":"Codex default","current":true}]}}),&mut state);
    ui.add_model_form();
    assert!(matches!(&ui.mode,Mode::Picker(p) if p.kind==PickerKind::Providers));
    ui.move_selection(1);
    assert!(ui.choose().is_none());
    assert!(matches!(&ui.mode,Mode::ModelInput{provider} if provider=="claude"));
    assert!(ui.submit("bad model", &mut state).is_err());
    let action = ui.submit("custom-model-v2", &mut state).unwrap().unwrap();
    assert!(
        matches!(&action.command,Command::AddModel{provider,model} if provider=="claude" && model=="custom-model-v2")
    );
    ui.track("add".into(), action.pending);
    ui.receive(&json!({"id":"add","result":{"models":[{"provider":"codex","id":"default","label":"Codex default"},{"provider":"claude","id":"custom-model-v2","label":"Claude custom"}],"added":{"provider":"claude","id":"custom-model-v2"}}}),&mut state);
    assert!(
        matches!(ui.choose().unwrap().command,Command::SelectModel{provider,model} if provider=="claude" && model=="custom-model-v2")
    );
    assert!(state.entries.is_empty());
}
#[test]
fn model_search_and_back_navigation_keep_the_picker() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    ui.track("models".into(), action.pending);
    ui.receive(&json!({"id":"models","result":{"models":[{"provider":"codex","id":"one","label":"Codex one"},{"provider":"claude","id":"two","label":"Claude two"}]}}),&mut state);
    ui.picker_text('/');
    for c in "CLAUDE".chars() {
        ui.picker_text(c);
    }
    assert!(matches!(&ui.mode,Mode::Picker(p) if p.visible().len()==1));
    ui.picker_text('x');
    assert!(ui.choose().is_none());
    assert!(matches!(ui.mode, Mode::Picker(_)));
    assert!(ui.back());
    ui.add_model_form();
    assert!(ui.back());
    assert!(
        matches!(&ui.mode,Mode::Picker(p) if p.kind==PickerKind::Models && p.visible().len()==2)
    );
}
