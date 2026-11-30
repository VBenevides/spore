use crossterm::event::{KeyCode, KeyModifiers};
use serde_json::json;
use spore_protocol::Command;
use spore_tui::{
    ClientState,
    commands::{Interaction, LoginShortcut, Mode},
};

#[test]
fn opencode_go_device_challenge_shows_url_and_code_without_secret() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui
        .submit("/login opencode-go", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(action.command, Command::Login { provider } if provider == "opencode-go"));
    ui.track("device-1".into(), action.pending);
    ui.receive(
        &json!({
            "id": "device-1",
            "result": {
                "provider": "opencode-go",
                "method": "device",
                "url": "https://console.test/device?code=ABCD-EFGH",
                "verification_url": "https://console.test/device?code=ABCD-EFGH",
                "user_code": "ABCD-EFGH",
                "interval": 5,
                "expires_in": 300,
                "automatic": false,
                "notice": "Open the URL in a browser and approve.",
                "access_token": "must-not-render-access",
                "device_code": "must-not-render-device"
            }
        }),
        &mut state,
    );
    assert!(matches!(
        &ui.mode,
        Mode::Login {
            provider,
            user_code: Some(code),
            expires_in: Some(300),
            url: Some(url),
            ..
        } if provider == "opencode-go" && code == "ABCD-EFGH" && url.contains("console.test")
    ));
    assert!(ui.masked());
    assert_eq!(
        ui.login_url(),
        Some("https://console.test/device?code=ABCD-EFGH")
    );
    let text = ui.instructions().join("\n");
    assert!(text.contains("https://console.test/device?code=ABCD-EFGH"));
    assert!(text.contains("ABCD-EFGH"));
    assert!(text.contains("browser"));
    assert!(text.contains("expires in 300s"));
    assert!(!text.contains("must-not-render-access"));
    assert!(!text.contains("must-not-render-device"));
    assert!(matches!(
        ui.submit("should-not-be-sent", &mut state),
        Err(message) if message.contains("automatically")
    ));
}

#[test]
fn device_challenge_accepts_the_verification_url_alias() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui
        .submit("/login opencode-go", &mut state)
        .unwrap()
        .unwrap();
    ui.track("device-alias".into(), action.pending);
    ui.receive(
        &json!({
            "id": "device-alias",
            "result": {
                "provider": "opencode-go",
                "method": "device",
                "verification_url": "https://console.test/device?user_code=ABCD-EFGH",
                "user_code": "ABCD-EFGH",
                "expires_in": 300
            }
        }),
        &mut state,
    );
    assert_eq!(
        ui.login_url(),
        Some("https://console.test/device?user_code=ABCD-EFGH")
    );
}

#[test]
fn device_success_and_failure_notifications_finish_the_login_mode() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    for (id, status, message, is_success) in [
        (
            "device-2",
            "success",
            "Signed in to the OpenCode Go subscription.",
            true,
        ),
        (
            "device-3",
            "failed",
            "device authorization was denied",
            false,
        ),
    ] {
        let action = ui
            .submit("/login opencode-go", &mut state)
            .unwrap()
            .unwrap();
        ui.track(id.into(), action.pending);
        ui.receive(
            &json!({
                "id": id,
                "result": {
                    "provider": "opencode-go",
                    "method": "device",
                    "url": "https://console.test/device",
                    "user_code": "CODE",
                    "expires_in": 300
                }
            }),
            &mut state,
        );
        ui.consume_login_notification(
            &json!({"method":"login","params":{"login_id":id,"status":status,"message":message}}),
            &mut state,
        );
        assert!(matches!(ui.mode, Mode::Chat));
        if is_success {
            assert_eq!(state.command_note.as_deref(), Some(message));
            assert!(state.notes.is_empty());
        } else {
            assert_eq!(state.notes.back().map(String::as_str), Some(message));
            assert!(state.command_note.is_none());
        }
    }
}

#[test]
fn malformed_device_challenge_is_rejected_without_entering_login_mode() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui
        .submit("/login opencode-go", &mut state)
        .unwrap()
        .unwrap();
    ui.track("bad".into(), action.pending);
    ui.receive(
        &json!({"id":"bad","result":{"provider":"opencode-go","method":"device","url":"https://console.test/device","user_code":"CODE\nINJECT"}}),
        &mut state,
    );
    assert!(matches!(ui.mode, Mode::Chat));
    assert!(
        state
            .notes
            .back()
            .is_some_and(|note| note.contains("device login code"))
    );
}

#[test]
fn login_mode_enables_mouse_capture_without_enabling_motion_redraw() {
    let mut ui = Interaction::default();
    assert!(!ui.captures_mouse());
    let mut state = ClientState::default();
    let action = ui
        .submit("/login opencode-go", &mut state)
        .unwrap()
        .unwrap();
    ui.track("capture".into(), action.pending);
    ui.receive(
        &json!({
            "id": "capture",
            "result": {
                "provider": "opencode-go",
                "method": "device",
                "url": "https://opencode.ai/console/device?user_code=ABCD-EFGH",
                "user_code": "ABCD-EFGH",
                "expires_in": 300
            }
        }),
        &mut state,
    );
    assert!(matches!(ui.mode, Mode::Login { .. }));
    assert!(ui.captures_mouse());
    assert_eq!(ui.login_copy_text(), Some("ABCD-EFGH"));
    ui.cancel();
    // `/login` also prepares the settings window for auth state, so clear it to
    // prove the mode itself no longer requests pointer capture.
    ui.settings = None;
    assert!(!ui.captures_mouse());
}

#[test]
fn login_shortcuts_dispatch_only_while_a_url_is_displayed() {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui
        .submit("/login opencode-go", &mut state)
        .unwrap()
        .unwrap();
    ui.track("shortcut".into(), action.pending);
    ui.receive(
        &json!({
            "id": "shortcut",
            "result": {
                "provider": "opencode-go",
                "method": "device",
                "url": "https://opencode.ai/console/device?user_code=ABCD-EFGH&client_id=opencode-cli",
                "user_code": "ABCD-EFGH",
                "expires_in": 300,
                "access_token": "must-not-render-access",
                "device_code": "must-not-render-device"
            }
        }),
        &mut state,
    );
    assert_eq!(
        ui.login_shortcut(KeyCode::Char('o'), KeyModifiers::CONTROL),
        Some(LoginShortcut::Open)
    );
    assert_eq!(
        ui.login_shortcut(KeyCode::Char('x'), KeyModifiers::CONTROL),
        Some(LoginShortcut::Copy)
    );
    assert_eq!(
        ui.login_shortcut(KeyCode::Char('o'), KeyModifiers::NONE),
        None
    );
    assert_eq!(
        ui.login_shortcut(KeyCode::Char('c'), KeyModifiers::CONTROL),
        None
    );
    let text = ui.instructions().join("\n");
    assert!(!text.contains("must-not-render-access"));
    assert!(!text.contains("must-not-render-device"));
}
