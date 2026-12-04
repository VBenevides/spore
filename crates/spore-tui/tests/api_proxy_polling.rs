use serde_json::json;
use spore_protocol::{Command, api_proxy::Action};
use spore_tui::{
    ClientState,
    commands::{Interaction, Pending},
};

fn received(ui: &mut Interaction, state: &mut ClientState, value: serde_json::Value) {
    ui.track("proxy".into(), Pending::ApiProxy);
    ui.receive(&json!({"id":"proxy","result":value}), state);
}

#[test]
fn polling_keeps_scroll_and_never_claims_a_user_command() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.ready = true;
    let action = ui.submit("/api-proxy log", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::ApiProxy(Action::Log)));
    received(
        &mut ui,
        &mut state,
        json!({"enabled":true,"view":"logs","logs":[]}),
    );
    state.proxy_scroll = 7;
    state.command_note = Some("manual notice".into());

    state.proxy_polling = true;
    received(
        &mut ui,
        &mut state,
        json!({"enabled":true,"view":"logs","logs":[{"call":"GET /v1/models"}]}),
    );
    assert_eq!(state.proxy_scroll, 7);
    assert_eq!(state.command_note.as_deref(), Some("manual notice"));
    assert!(!state.proxy_polling);
    assert_eq!(
        state.proxy_status.as_ref().unwrap()["logs"][0]["call"],
        "GET /v1/models"
    );

    // A reply that lands after the panel closed must not reopen it.
    state.proxy_status = None;
    state.proxy_polling = true;
    received(
        &mut ui,
        &mut state,
        json!({"enabled":true,"view":"logs","logs":[]}),
    );
    assert!(state.proxy_status.is_none());
}

#[test]
fn a_manual_open_resets_scroll_and_reports_state() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    state.ready = true;
    ui.submit("/api-proxy status", &mut state).unwrap().unwrap();
    state.proxy_scroll = 5;
    received(&mut ui, &mut state, json!({"enabled":false,"port":9001}));
    assert_eq!(state.proxy_scroll, 0);
    assert!(state.command_note.as_deref().unwrap().contains("stopped"));
    assert!(!ui.has_pending());
}
