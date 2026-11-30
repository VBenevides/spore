use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;
use spore_protocol::{
    Command,
    settings::{GROUPS, Setting, Snapshot},
};
use spore_tui::{
    ClientState,
    commands::{Interaction, Pending},
    footer,
    settings::{Effect, Window},
    theme::{Theme, Token},
};
use std::time::Instant;

#[test]
fn thinking_cycles_supported_levels_sets_explicit_levels_and_resets() {
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({"reasoning_efforts":["low","high"], "reasoning_effort":"low"});
    let mut interaction = Interaction::default();
    let action = interaction
        .submit("/thinking", &mut state)
        .unwrap()
        .unwrap();
    assert!(
        matches!(action.command, Command::SetThinking { effort: Some(ref level) } if level == "high")
    );
    interaction.track("thinking".into(), Pending::Thinking);
    interaction.receive(
        &json!({"id":"thinking", "result":{"reasoning_effort":"high"}}),
        &mut state,
    );
    assert_eq!(state.snapshot["reasoning_effort"], "high");
    let action = interaction
        .submit("/thinking", &mut state)
        .unwrap()
        .unwrap();
    assert!(
        matches!(action.command, Command::SetThinking { effort: Some(ref level) } if level == "low")
    );
    let action = interaction
        .submit("/thinking off", &mut state)
        .unwrap()
        .unwrap();
    assert!(
        matches!(action.command, Command::SetThinking { effort: Some(ref level) } if level == "none")
    );
    let action = interaction
        .submit("/thinking default", &mut state)
        .unwrap()
        .unwrap();
    assert!(matches!(
        action.command,
        Command::SetThinking { effort: None }
    ));
    state.busy = true;
    assert!(interaction.submit("/thinking high", &mut state).is_err());
    state.busy = false;
    state.snapshot["reasoning_efforts"] = json!([]);
    assert!(interaction.submit("/thinking", &mut state).is_err());
}

#[test]
fn thinking_failure_preserves_current_level() {
    let mut state = ClientState::default();
    state.snapshot = json!({"reasoning_effort":"low"});
    let mut interaction = Interaction::default();
    interaction.track("thinking".into(), Pending::Thinking);
    interaction.receive(
        &json!({"id":"thinking", "error":{"message":"unsupported level"}}),
        &mut state,
    );
    assert_eq!(state.snapshot["reasoning_effort"], "low");
}

#[test]
fn model_alias_and_settings_use_the_model_picker() {
    let mut state = ClientState::default();
    state.ready = true;
    let mut interaction = Interaction::default();
    assert!(matches!(
        interaction
            .submit("/models", &mut state)
            .unwrap()
            .unwrap()
            .command,
        Command::ListModels
    ));
    for name in ["provider", "model"] {
        let mut window = Window::default();
        window.load(Snapshot {
            revision: 1,
            entries: vec![Setting {
                key: name.into(),
                group: GROUPS[1].into(),
                kind: "text".into(),
                value: json!("current"),
                saved: None,
                source: "default".into(),
                scope: "user".into(),
                application: "new launch".into(),
                restriction: None,
                choices: vec![],
                confirmation: None,
                description: String::new(),
                default: json!(null),
                max_length: 256,
                order: 1,
            }],
        });
        window.open_group(1);
        assert!(matches!(
            window.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Effect::Models
        ));
        assert!(window.editing.is_none());
    }
}

#[test]
fn footer_shows_accent_colored_thinking_and_plain_text_without_color() {
    let mut state = ClientState::default();
    state.snapshot = json!({"provider":"codex", "model":"gpt-5", "reasoning_effort":"high"});
    state.preferences.colors = true;
    let rows = footer::styled_rows(&state, 200, Instant::now());
    let span = rows
        .iter()
        .flat_map(|row| &row.spans)
        .find(|span| span.content == "high")
        .unwrap();
    assert_eq!(span.style, Theme::current(true).style(Token::Emerald));
    state.preferences.colors = false;
    assert!(
        footer::rows(&state, 200, Instant::now())
            .iter()
            .any(|row| row.contains("codex/gpt-5 high"))
    );
}
