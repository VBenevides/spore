use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use serde_json::json;
use spore_protocol::{Command, api_proxy::Action};
use spore_tui::{
    ClientState,
    commands::{Interaction, Pending},
    proxy_panel,
    theme::Theme,
};

#[test]
fn log_command_opens_shared_log_view_and_status_keeps_logs_shortcut() {
    let mut interaction = Interaction::default();
    let mut state = ClientState::default();
    state.ready = true;
    let action = interaction
        .submit("/api-proxy log", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(action.command, Command::ApiProxy(Action::Log)));
    interaction.track("log".into(), Pending::ApiProxy);
    let logs = json!({"enabled":true,"view":"logs","logs":[{
        "time":3661,"duration_ms":42,"call":"POST /v1/responses",
        "model":"openai/example","status":502,"error":"Provider request failed"}]});
    interaction.receive(&json!({"id":"log","result":logs}), &mut state);
    assert_eq!(state.proxy_status.as_ref().unwrap()["view"], "logs");
    let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
    terminal
        .draw(|frame| proxy_panel::draw(frame, &logs, None, 0, Theme::current(false)))
        .unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    for expected in [
        "API proxy logs",
        "Response",
        "POST /v1/responses",
        "openai/example",
        "502",
        "Provider request failed",
        "L Logs",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert!(proxy_panel::logs_hit(Rect::new(0, 0, 140, 40), 15, 30));
    // The table must not wrap a row into the next column.
    let narrow = proxy_panel::log_lines(&logs, 40, Theme::current(false));
    for line in narrow {
        assert!(line.width() <= 40, "{line:?}");
    }
    assert!(!proxy_panel::logs_hit(Rect::new(0, 0, 140, 40), 0, 0));
}
