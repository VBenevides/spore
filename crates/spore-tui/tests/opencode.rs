use spore_protocol::Command;
use spore_tui::{ClientState, commands::Interaction};

#[test]
fn opencode_routes_are_accepted_by_login_and_model_commands() {
    for route in ["opencode", "opencode-go"] {
        let mut ui = Interaction::default();
        let mut state = ClientState::default();
        let action = ui
            .submit(&format!("/login {route}"), &mut state)
            .unwrap()
            .unwrap();
        assert!(matches!(action.command, Command::Login { provider } if provider == route));
        let action = ui
            .submit(&format!("/model {route} kimi-k3"), &mut state)
            .unwrap()
            .unwrap();
        assert!(
            matches!(action.command, Command::SelectModel { provider, model } if provider == route && model == "kimi-k3")
        );
    }
}
