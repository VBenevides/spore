use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_tui::{
    ClientState, Editor,
    commands::{Interaction, Mode},
};
fn render(ui: &Interaction, state: &ClientState, editor: &Editor, width: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
    terminal
        .draw(|f| spore_tui::ui::draw_interactive(f, state, editor, 0, ui))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect()
}
#[test]
fn shared_picker_keeps_last_selection_visible_and_reports_empty_search() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    ui.track("models".into(), action.pending);
    ui.receive(&json!({"id":"models","result":{"models":(0..400).map(|i|json!({"provider":"codex","id":format!("model-{i:03}"),"label":format!("Codex model-{i:03}")})).collect::<Vec<_>>()}}), &mut state);
    ui.move_selection(isize::MAX);
    state.preferences.colors = false;
    for width in [45, 60, 80, 120] {
        let text = render(&ui, &state, &Editor::default(), width);
        assert!(text.contains("400/400"));
        assert!(text.contains("model-399"));
        assert!(text.contains("Esc back"));
    }
    ui.picker_text('/');
    for c in "not-present".chars() {
        ui.picker_text(c);
    }
    let text = render(&ui, &state, &Editor::default(), 80);
    assert!(text.contains("No matching entries"));
    assert!(text.contains("0/0"));
    assert!(ui.back());
    assert!(matches!(&ui.mode,Mode::Picker(p) if !p.searching));
}
#[test]
fn login_overlay_masks_secrets_and_keeps_notice_above_actions() {
    let mut ui = Interaction::default();
    ui.mode = Mode::Login {
        provider: "openai".into(),
        url: None,
        automatic: false,
        user_code: None,
        expires_in: None,
    };
    let mut editor = Editor::default();
    for c in "private-test-api-value".chars() {
        editor.insert(c);
    }
    let mut state = ClientState::default();
    state.note("Authentication unavailable; retry later.");
    let text = render(&ui, &state, &editor, 80);
    assert!(text.contains("Authentication unavailable"));
    assert!(text.contains("Enter submits"));
    assert!(!text.contains("private-test-api-value"));
}

#[test]
fn pasted_text_reaches_the_hidden_sign_in_input() {
    let mut ui = Interaction::default();
    ui.mode = Mode::Login {
        provider: "openai".into(),
        url: None,
        automatic: false,
        user_code: None,
        expires_in: None,
    };
    // The hidden sign-in input is the editor, so paste must reach the composer
    // path even though the settings window can be open behind it.
    assert!(ui.accepts_composer_paste());
    assert!(!ui.menu_accepts_paste());
    assert!(!ui.paste_into_menu("sk-test-value"));
    ui.settings = Some(spore_tui::settings::Window::default());
    assert!(ui.accepts_composer_paste(), "sign-in still owns the text");
    assert!(
        !ui.menu_accepts_paste(),
        "the settings search must not take it"
    );
    // Chat without overlays also keeps paste in the editor.
    let plain = Interaction::default();
    assert!(plain.accepts_composer_paste());
}
