use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_tui::{
    ClientState, Editor, Entry,
    commands::{Interaction, LoginAction, Mode, Pending},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

fn device_login() -> (ClientState, Interaction) {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    let action = ui
        .submit("/login opencode-go", &mut state)
        .unwrap()
        .unwrap();
    ui.track("click-device".into(), action.pending);
    ui.receive(
        &json!({
            "id": "click-device",
            "result": {
                "provider": "opencode-go",
                "method": "device",
                "url": "https://opencode.ai/console/device?user_code=ABCD-EFGH&client_id=opencode-cli",
                "user_code": "ABCD-EFGH",
                "expires_in": 300,
                "automatic": false,
                "access_token": "must-not-render-access",
                "device_code": "must-not-render-device"
            }
        }),
        &mut state,
    );
    (state, ui)
}

fn render(
    width: u16,
    height: u16,
    state: &ClientState,
    editor: &Editor,
    ui: &Interaction,
) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw_interactive(frame, state, editor, 0, ui))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn render_rows(
    width: u16,
    height: u16,
    state: &ClientState,
    editor: &Editor,
    ui: &Interaction,
) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| spore_tui::ui::draw_interactive(frame, state, editor, 0, ui))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .chunks(usize::from(width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}
#[test]
fn layout_has_rounded_panes_and_only_the_requested_commands() {
    let mut state = ClientState::default();
    state.ready = true;
    let text = render(120, 24, &state, &Editor::default(), &Interaction::default());
    for command in ["/new", "/resume", "/model", "/login", "/settings"] {
        assert!(text.contains(command));
    }
    for removed in ["/help", "/state", "/compact", "/quit", "┌", "┐"] {
        assert!(!text.contains(removed));
    }
}
#[test]
fn login_input_stays_hidden_at_all_terminal_sizes() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    let action = ui.submit("/login openai", &mut state).unwrap().unwrap();
    ui.track("1".into(), action.pending);
    ui.receive(
        &json!({"id":"1","result":{"provider":"openai","method":"api_key"}}),
        &mut state,
    );
    let mut editor = Editor::default();
    for c in "test-secret-key".chars() {
        editor.insert(c);
    }
    for (width, height) in [(1, 1), (2, 2), (10, 4), (40, 10), (120, 24)] {
        let text = render(width, height, &state, &editor, &ui);
        assert!(!text.contains("test-secret-key"));
        if height == 24 {
            assert!(text.contains("****"));
            assert!(text.contains("Input hidden"));
            assert!(!text.contains("Click URL/O"));
            assert!(ui.login_hits().is_empty());
        }
    }
}
#[test]
fn menus_render_at_small_sizes_and_keep_selection_visible() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    ui.submit("/login", &mut state).unwrap();
    // Open API Keys, then select Anthropic.
    ui.move_selection(1);
    ui.choose();
    ui.move_selection(2);
    for (width, height) in [(1, 1), (2, 2), (40, 10), (120, 24)] {
        render(width, height, &state, &Editor::default(), &ui);
    }
    let text = render(120, 24, &state, &Editor::default(), &ui);
    assert!(text.contains(&format!(
        "{} Anthropic",
        spore_tui::theme::Theme::current(true).marker()
    )));
    assert!(text.contains("API billing"));
}

#[test]
fn footer_renders_three_rows_and_switches_to_streaming_hints() {
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({
        "isolation": {"backend": "none", "filesystem": false},
        "mode": "act",
        "provider": "codex",
        "model": "model",
        "workspace": "/work/project",
        "context_used": 15000,
        "context_limit": 128000,
        "cost_usd": 0.0123,
        "quota": {"remaining_percent": 25.0}
    });
    state.input_tokens = 970;
    state.output_tokens = 109;
    let ui = Interaction::default();
    for width in [20u16, 40, 80, 120] {
        for height in [3u16, 5, 24] {
            let rows = render_rows(width, height, &state, &Editor::default(), &ui);
            assert_eq!(rows.len(), usize::from(height));
            for row in &rows {
                // A wide glyph occupies one cell plus a skipped continuation
                // cell, so joining buffer symbols reports one extra column per
                // wide glyph.
                let wide = row.chars().filter(|c| c.width() == Some(2)).count();
                assert!(
                    row.width() <= usize::from(width) + wide,
                    "width {width} height {height}: {row:?}"
                );
            }
        }
    }
    let wide = render(120, 24, &state, &Editor::default(), &ui);
    assert!(wide.contains("UNSANDBOXED"));
    assert!(wide.contains("codex/model"));
    assert!(!wide.contains("ACT · codex/model"));
    assert!(wide.contains("ACT"));
    assert!(wide.contains("Sub-agents"));
    assert!(wide.contains("ctx 15k/128k"));
    assert!(!wide.contains("spore 0.1.0"));
    assert!(!wide.contains("session "));
    assert!(wide.contains("Enter send · Shift+Enter newline · / commands · Ctrl+O details"));

    state.busy = true;
    let streaming = render(120, 24, &state, &Editor::default(), &ui);
    assert!(streaming.contains("Esc cancel · send: steer · Alt+Enter steer · Ctrl+O details"));
    assert!(!streaming.contains("Enter send"));

    state.queued.push_back("queued follow-up".into());
    let queued = render(120, 24, &state, &Editor::default(), &ui);
    assert!(queued.contains("Queue (1)"), "{queued}");
    assert!(queued.contains("[1/1] queued follow-up"), "{queued}");
    assert!(queued.contains("Alt+Up edit queue"), "{queued}");
}

#[test]
fn input_remains_visible_at_an_exact_wrap_boundary() {
    let mut editor = Editor::default();
    for c in "abcdefgh".chars() {
        editor.insert(c);
    }
    let text = render(
        10,
        12,
        &ClientState::default(),
        &editor,
        &Interaction::default(),
    );
    assert!(text.contains("abcdefgh"));
}

#[test]
fn device_login_registers_known_url_and_code_hit_rects_at_120_and_40() {
    for (width, height) in [(120, 40), (40, 40)] {
        let (state, ui) = device_login();
        let text = render(width, height, &state, &Editor::default(), &ui);
        let rows = render_rows(width, height, &state, &Editor::default(), &ui);
        assert!(!text.contains("must-not-render-access"));
        assert!(!text.contains("must-not-render-device"));
        let hits = ui.login_hits();
        let open = hits
            .iter()
            .find(|hit| hit.action == LoginAction::Open)
            .expect("URL must register an open hit");
        let copy = hits
            .iter()
            .find(|hit| hit.action == LoginAction::CopyCode)
            .expect("code must register a copy hit");
        assert!(
            open.rect.y < copy.rect.y,
            "URL and code need separate lines"
        );
        assert!(
            rows[usize::from(open.rect.y)].contains("Open:"),
            "open hit must point at the URL line: {:?}",
            rows[usize::from(open.rect.y)]
        );
        assert!(
            rows[usize::from(copy.rect.y)].contains("Code: ABCD-EFGH"),
            "copy hit must point at the code line: {:?}",
            rows[usize::from(copy.rect.y)]
        );
        assert_eq!(
            ui.login_action_at(open.rect.x, open.rect.y),
            Some(LoginAction::Open)
        );
        assert_eq!(
            ui.login_action_at(copy.rect.x, copy.rect.y),
            Some(LoginAction::CopyCode)
        );
        assert_eq!(
            ui.login_action_value(LoginAction::CopyCode),
            Some("ABCD-EFGH")
        );
        assert_eq!(
            ui.login_action_value(LoginAction::Open),
            Some("https://opencode.ai/console/device?user_code=ABCD-EFGH&client_id=opencode-cli")
        );
        // Pointer lookup is read-only: a click target never submits hidden input.
        assert!(matches!(ui.mode, spore_tui::commands::Mode::Login { .. }));
    }
}

#[test]
fn login_clicks_dispatch_open_and_copy_targets() {
    for (width, height) in [(120, 40), (40, 40)] {
        let (state, ui) = device_login();
        render(width, height, &state, &Editor::default(), &ui);
        for (action, expected) in [
            (
                LoginAction::Open,
                "https://opencode.ai/console/device?user_code=ABCD-EFGH&client_id=opencode-cli",
            ),
            (LoginAction::CopyCode, "ABCD-EFGH"),
        ] {
            let hit = ui
                .login_hits()
                .into_iter()
                .find(|hit| hit.action == action)
                .expect("click target");
            let clicked = ui
                .login_action_at(hit.rect.right().saturating_sub(1), hit.rect.y)
                .expect("hit mapping");
            assert_eq!(clicked, action);
            assert_eq!(ui.login_action_value(clicked), Some(expected));
        }
    }
}

#[test]
fn device_login_shows_clickable_o_and_x_hints() {
    let (state, ui) = device_login();
    let text = render(120, 40, &state, &Editor::default(), &ui).replace('|', "·");
    assert!(text.contains("O open · X copy · Esc cancel"));
    assert!(text.contains("Ctrl+O open"));
    assert!(text.contains("Ctrl+X copy"));
    let hits = ui.login_hits();
    for action in [LoginAction::Open, LoginAction::CopyCode] {
        let labels: Vec<_> = hits
            .iter()
            .filter(|hit| hit.action == action && hit.rect.width == 6)
            .collect();
        assert!(
            !labels.is_empty(),
            "O/X label must be clickable: {action:?}"
        );
        let label = labels[0].rect;
        assert_eq!(
            ui.login_action_at(label.x, label.y),
            Some(action),
            "label at {label:?}"
        );
    }
}

#[test]
fn device_login_renders_the_url_and_open_copy_hints() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    let action = ui
        .submit("/login opencode-go", &mut state)
        .unwrap()
        .unwrap();
    ui.track("device-hint".into(), action.pending);
    ui.receive(
        &json!({
            "id": "device-hint",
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
    let text = render(120, 24, &state, &Editor::default(), &ui);
    assert!(text.contains("https://opencode.ai/console/device?user_code=ABCD-EFGH"));
    assert!(text.contains("ABCD-EFGH"));
    assert!(text.contains("Ctrl+O open"));
    assert!(text.contains("Ctrl+X copy"));
    assert!(text.contains("Esc cancel"));
    assert!(!text.contains("must-not-render-access"));
    assert!(!text.contains("must-not-render-device"));
}

fn conversation() -> ClientState {
    let mut state = ClientState::default();
    // Suppress the first-page greeting so the transcript marker sits directly
    // below the header, above every modal panel.
    state.pages.offset = 1;
    state.entries.push(Entry {
        role: "user".into(),
        text: "conversation survives behind overlays".into(),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    });
    state
}

/// The modal panel starts at row 8 or 9 on a 100x40 screen, so rows 1..8 are
/// always base-layer transcript. Menu guidance must exist only in the overlay.
fn assert_conversation_base(state: &ClientState, ui: &Interaction, leaks: &[&str]) {
    let rows = render_rows(100, 40, state, &Editor::default(), ui);
    let base = rows[1..8].join("\n");
    assert!(
        base.contains("conversation survives behind overlays"),
        "conversation must stay behind the overlay: {base:?}"
    );
    for leak in leaks {
        assert!(
            !base.contains(leak),
            "menu instruction leaked into the base transcript: {leak:?}\n{base:?}"
        );
    }
}

#[test]
fn settings_keeps_the_conversation_visible_behind_it() {
    let mut state = conversation();
    let mut ui = Interaction::default();
    ui.submit("/settings", &mut state).unwrap();
    assert!(ui.settings.is_some());
    assert_conversation_base(&state, &ui, &["Esc back", "Settings *"]);
}

#[test]
fn login_keeps_the_conversation_visible_behind_it() {
    let (mut state, ui) = device_login();
    state.pages.offset = 1;
    state.entries.push(Entry {
        role: "user".into(),
        text: "conversation survives behind overlays".into(),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    });
    assert!(matches!(ui.mode, Mode::Login { .. }));
    assert_conversation_base(&state, &ui, &["Click URL/O", "Input hidden", "Esc cancel"]);
}

#[test]
fn account_manager_renders_rows_and_the_footer_hint() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    ui.track("accounts-render".into(), Pending::Accounts);
    ui.receive(
        &json!({"id":"accounts-render","result":{"accounts":[
            {"provider":"claude","account_id":"account-1","label":"Work","kind":"oauth","active":true,"status":"ok","cooldown_until":0},
            {"provider":"codex","account_id":"account-2","label":"Main","kind":"api_key","active":false,"status":"quota","remaining_percent":25,"cooldown_until":0}
        ]}}),
        &mut state,
    );
    let text = render(120, 30, &state, &Editor::default(), &ui);
    assert!(text.contains("✓ claude · Work · OAuth · ok"));
    assert!(text.contains("codex · Main · API key · quota · 25% left"));
    assert!(text.contains("Enter switch · Alt+Up/Down reorder · X logout · Esc back"));
}

#[test]
fn picker_keeps_the_conversation_visible_behind_it() {
    let mut state = conversation();
    let mut ui = Interaction::default();
    ui.submit("/login", &mut state).unwrap();
    assert!(matches!(ui.mode, Mode::Picker(_)));
    assert_conversation_base(
        &state,
        &ui,
        &[
            "Esc back | Enter select",
            "Esc back | Enter select | arrows",
        ],
    );
}

#[test]
fn model_input_keeps_the_conversation_visible_behind_it() {
    let mut state = conversation();
    let mut ui = Interaction::default();
    let action = ui.submit("/model", &mut state).unwrap().unwrap();
    ui.track("background-models".into(), action.pending);
    ui.receive(
        &json!({
            "id": "background-models",
            "result": {
                "models": [{"provider": "codex", "id": "default", "label": "Codex default"}]
            }
        }),
        &mut state,
    );
    ui.add_model_form();
    ui.move_selection(1);
    ui.choose();
    assert!(matches!(ui.mode, Mode::ModelInput { .. }));
    assert_conversation_base(
        &state,
        &ui,
        &["Add model · Provider:", "Enter saves this pair"],
    );
}

#[test]
fn an_explicitly_selected_page_still_wins_over_conversation_and_menus() {
    let mut state = conversation();
    state.pages.text = Some("page view marker".into());
    state.pages.follow_latest = false;
    let text = render(100, 40, &state, &Editor::default(), &Interaction::default());
    assert!(text.contains("page view marker"));
    assert!(!text.contains("conversation survives behind overlays"));

    let mut ui = Interaction::default();
    ui.submit("/login", &mut state).unwrap();
    let text = render(100, 40, &state, &Editor::default(), &ui);
    assert!(text.contains("page view marker"));
    assert!(!text.contains("conversation survives behind overlays"));
}

fn operations_state() -> ClientState {
    let mut state = ClientState::default();
    state.snapshot = json!({"session":"s1"});
    state.pages.offset = 1;
    state.entries.push(Entry {
        role: "user".into(),
        text: "conversation survives behind overlays".into(),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    });
    state
}

#[test]
fn jobs_panel_renders_tabs_status_elapsed_and_keeps_conversation() {
    let mut state = operations_state();
    let mut ui = Interaction::default();
    let action = ui.submit("/jobs", &mut state).unwrap().unwrap();
    ui.track("jobs".into(), action.pending);
    ui.receive(
        &json!({"id":"jobs","result":{"jobs":[
            {"session_id":"s1","id":"j1","status":"running","command":"cargo test","started_at":100,"finished_at":0},
            {"session_id":"s2","id":"j2","status":"succeeded","command":"cargo build","started_at":90,"finished_at":95}
        ]}}),
        &mut state,
    );
    for (width, height) in [(60, 24), (80, 24), (100, 40), (120, 40)] {
        let text = render(width, height, &state, &Editor::default(), &ui);
        assert!(text.contains("Jobs"), "{width}x{height}: {text}");
        assert!(text.contains("Current Session"), "{width}x{height}: {text}");
        assert!(text.contains("All Sessions"), "{width}x{height}: {text}");
        assert!(text.contains("cargo test"), "{width}x{height}: {text}");
    }
    let text = render(120, 40, &state, &Editor::default(), &ui);
    assert!(
        text.contains("conversation survives behind overlays"),
        "{text}"
    );
    ui.ops_switch_tab(true);
    let text = render(120, 40, &state, &Editor::default(), &ui);
    assert!(text.contains("j2"), "{text}");
    assert!(text.contains("cargo build"), "{text}");
}

#[test]
fn agent_detail_opens_over_chat_and_shows_sub_agent_header() {
    let mut state = operations_state();
    let mut ui = Interaction::default();
    let action = ui.submit("/agents", &mut state).unwrap().unwrap();
    ui.track("agents".into(), action.pending);
    ui.receive(
        &json!({"id":"agents","result":{"agents":[
            {"session_id":"s1","id":"a1","task":"inspect the failure","status":"running","started_at":100,"finished_at":0,"output":"working","output_truncated":false,"error":null}
        ]}}),
        &mut state,
    );
    let action = ui.open_selected_agent().unwrap();
    ui.track("detail".into(), action.pending);
    ui.receive(
        &json!({"id":"detail","result":{
            "agent":{"session_id":"s1","id":"a1","task":"inspect the failure","status":"running","started_at":100,"finished_at":0,"output":"working","output_truncated":false,"error":null},
            "transcript":[
                {"role":"assistant","text":"checking the logs","tool":null,"is_error":false},
                {"role":"tool","text":"rg failure","tool":"search","is_error":false}
            ]
        }}),
        &mut state,
    );
    let text = render(120, 40, &state, &Editor::default(), &ui);
    assert!(text.contains("[SUB-AGENT]"), "{text}");
    assert!(text.contains("inspect the failure"), "{text}");
    assert!(text.contains("checking the logs"), "{text}");
    assert!(text.contains("rg failure"), "{text}");
    assert!(
        text.contains("conversation survives behind overlays"),
        "the chat stays visible behind the detail modal: {text}"
    );
    assert!(text.contains("Agent detail"), "{text}");
}

#[test]
fn explicit_command_results_render_once_and_keep_previous_output() {
    let mut state = ClientState::default();
    let editor = Editor::default();
    let ui = Interaction::default();
    state.command_note("Tool mode: ACT.");
    state.command_note("Goal cleared.");
    let rows = render_rows(100, 24, &state, &editor, &ui);
    assert_eq!(
        rows.iter()
            .filter(|row| row.contains("Goal cleared."))
            .count(),
        1
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row.contains("Tool mode: ACT."))
            .count(),
        1
    );
    assert!(state.display().contains("Goal cleared."));
    assert_eq!(
        state
            .sections()
            .iter()
            .filter(|s| s.kind == spore_tui::sections::Kind::Command)
            .count(),
        2
    );
}

#[test]
fn system_notices_fall_back_to_the_notice_strip() {
    let mut state = ClientState::default();
    state.note("Approval pending for bash");
    let rows = render_rows(100, 24, &state, &Editor::default(), &Interaction::default());
    assert_eq!(
        rows.iter()
            .filter(|row| row.contains("[notice] Approval pending"))
            .count(),
        1
    );
    assert!(!rows.iter().any(|row| row.contains("[command]")));
    assert!(!state.display().contains("Approval pending"));
    assert!(!state.sections().iter().any(|s| s.text.contains("Approval")));
}

#[test]
fn narrow_widths_wrap_command_results_and_clip_notice_strips() {
    let editor = Editor::default();
    let ui = Interaction::default();
    let mut state = ClientState::default();
    state.command_note("Favorite saved.");
    for width in [4, 8, 12, 20] {
        let rows = render_rows(width, 24, &state, &editor, &ui);
        assert_eq!(rows.len(), 24);
    }
    let rows = render_rows(12, 24, &state, &editor, &ui);
    assert!(rows.iter().any(|row| row.contains("Favorite")), "{rows:?}");
    assert!(rows.iter().any(|row| row.contains("saved.")), "{rows:?}");
    assert!(!rows.iter().any(|row| row.contains("[command]")));

    let mut state = ClientState::default();
    state.note("Approval pending for bash");
    let rows = render_rows(12, 24, &state, &editor, &ui);
    assert!(rows.iter().any(|row| row.contains("[notice]")), "{rows:?}");
    assert!(!rows.iter().any(|row| row.contains("Approval pending")));
}

#[test]
fn compatible_login_prompts_for_endpoint_then_accepts_an_empty_key() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    let action = ui
        .submit("/login openai-compatible", &mut state)
        .unwrap()
        .unwrap();
    ui.track("start".into(), action.pending);
    ui.receive(&json!({"id":"start","result":{"provider":"openai-compatible","method":"compatible_endpoint"}}), &mut state);
    assert!(ui.instructions().join(" ").contains("endpoint"));
    let mut editor = Editor::default();
    for c in "http://127.0.0.1:8000/v1".chars() {
        editor.insert(c);
    }
    let screen = render(120, 24, &state, &editor, &ui);
    assert!(screen.contains("http://127.0.0.1:8000/v1"), "{screen}");
    assert!(ui.submit("", &mut state).is_err());
    let action = ui
        .submit("http://127.0.0.1:8000/v1", &mut state)
        .unwrap()
        .unwrap();
    ui.track("endpoint".into(), action.pending);
    ui.receive(&json!({"id":"endpoint","result":{"provider":"openai-compatible","method":"compatible_key"}}), &mut state);
    assert!(ui.instructions().join(" ").contains("optional API key"));
    assert!(ui.masked());
    let mut secret_editor = Editor::default();
    for c in "fixture-secret".chars() {
        secret_editor.insert(c);
    }
    let screen = render(120, 24, &state, &secret_editor, &ui);
    assert!(!screen.contains("fixture-secret"), "{screen}");
    assert!(screen.contains("********"), "{screen}");
    let action = ui.submit("", &mut state).unwrap().unwrap();
    assert!(matches!(
        action.command,
        spore_protocol::Command::LoginComplete { .. }
    ));
}

#[test]
fn command_results_do_not_replace_chat_login_or_picker_hints() {
    let editor = Editor::default();
    let mut state = ClientState::default();
    state.command_note("Favorite saved.");
    let text = render(100, 24, &state, &editor, &Interaction::default());
    assert!(text.contains("Enter send"), "{text}");
    assert!(!text.contains("Command result"), "{text}");
    assert!(text.contains("Favorite saved."), "{text}");

    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    let action = ui.submit("/login openai", &mut state).unwrap().unwrap();
    ui.track("login".into(), action.pending);
    ui.receive(
        &json!({"id":"login","result":{"provider":"openai","method":"api_key"}}),
        &mut state,
    );
    state.command_note("Logged in.");
    let text = render(100, 24, &state, &editor, &ui);
    assert!(text.contains("Input hidden"), "{text}");
    assert!(text.contains("Esc cancel"), "{text}");

    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    assert!(ui.submit("/login", &mut state).unwrap().is_none());
    state.command_note("Login menu.");
    let text = render(100, 24, &state, &editor, &ui);
    assert!(text.contains("Esc back"), "{text}");
}
