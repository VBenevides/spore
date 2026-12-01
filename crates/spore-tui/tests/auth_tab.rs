use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use spore_protocol::{
    AccountKind, AccountStatus, AccountSummary, Command,
    settings::{GROUPS, Setting, Snapshot},
};
use spore_tui::{
    ClientState, Editor,
    commands::{Interaction, Mode, PickerKind},
    settings::{Effect, Window},
};

fn entry(provider: &str, order: u32) -> Setting {
    let key = format!("auth.{provider}");
    Setting {
        key: key.clone(),
        group: GROUPS[1].into(),
        kind: "text".into(),
        value: json!("connected"),
        saved: None,
        source: "credentials".into(),
        scope: "user".into(),
        application: "live".into(),
        restriction: None,
        choices: vec![],
        confirmation: None,
        description: String::new(),
        default: Value::Null,
        max_length: 64,
        order,
    }
}

fn window() -> Window {
    let mut window = Window::default();
    window.load(Snapshot {
        revision: 1,
        entries: vec![entry("codex", 0), entry("claude", 1)],
    });
    window.group = 1;
    window.select_section("Providers");
    window
}

fn account(provider: &str, id: &str, label: &str) -> AccountSummary {
    AccountSummary {
        provider: provider.into(),
        account_id: id.into(),
        label: Some(label.into()),
        kind: AccountKind::OAuth,
        active: false,
        status: AccountStatus::Ok,
        remaining_percent: None,
        cooldown_until: 0,
        expires_at: None,
        last_used_at: None,
    }
}

fn screen(ui: &Interaction) -> String {
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(
                frame,
                &ClientState::default(),
                &Editor::default(),
                0,
                ui,
            )
        })
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn auth_has_providers_and_usage_subtabs_without_auth_prefixes() {
    let window = window();
    assert_eq!(window.sections(), ["Providers", "Usage"]);
    let mut ui = Interaction::default();
    ui.settings = Some(window);
    let text = screen(&ui);
    assert!(text.contains("Codex") && text.contains("Claude"));
    assert!(!text.contains("Auth Codex") && !text.contains("Auth Claude"));
}

#[test]
fn provider_row_opens_that_providers_accounts_with_add_and_remove() {
    let mut window = window();
    window.selected = window
        .entries()
        .iter()
        .position(|entry| entry.key == "auth.claude")
        .unwrap();
    let Effect::Accounts(provider) = window.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("accounts expected")
    };
    assert_eq!(provider, "claude");
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    ui.settings = Some(window);
    let action = ui.submit("/accounts claude", &mut state).unwrap().unwrap();
    assert!(
        matches!(&action.command, Command::ListAccounts { provider: Some(p) } if p == "claude")
    );
    ui.track("accounts".into(), action.pending);
    ui.receive(
        &json!({"id":"accounts","result":{"accounts":[account("claude","a1","Work"),account("claude","a2","Home")]}}),
        &mut state,
    );
    let Mode::Picker(picker) = &ui.mode else {
        panic!("picker expected")
    };
    assert!(matches!(picker.kind, PickerKind::Accounts));
    let labels: Vec<_> = picker.items.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.iter().any(|l| l.contains("Work")) && labels.iter().any(|l| l.contains("Home")));
    assert!(labels.iter().any(|l| l.contains("Add account")));
    assert!(ui.can_add_account());
    let add = ui.add_account().unwrap();
    assert!(matches!(add.command, Command::Login { provider } if provider == "claude"));
}

#[test]
fn an_empty_provider_still_offers_add_account_and_unknown_providers_are_rejected() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    assert!(ui.submit("/accounts nope", &mut state).is_err());
    let action = ui.submit("/accounts codex", &mut state).unwrap().unwrap();
    ui.track("accounts".into(), action.pending);
    ui.receive(
        &json!({"id":"accounts","result":{"accounts":[]}}),
        &mut state,
    );
    assert!(ui.can_add_account());
}

#[test]
fn usage_subtab_requests_quotas_once_and_renders_accounts() {
    let mut window = window();
    window.focus = spore_tui::settings::Focus::Sections;
    let mut effect = Effect::None;
    while !window.auth_usage_visible() {
        effect = window.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    assert!(matches!(effect, Effect::Usage));
    assert!(window.auth_usage_visible());
    let usage: Vec<spore_protocol::UsageAccount> = serde_json::from_value(json!([{
        "provider":"claude","account_id":"a1","label":"Work","kind":"oauth","active":true,
        "status":"ok","cooldown_until":0,
        "quota":{"five_hour":{"remaining_percent":42,"resets_at":0},"weekly":null,"monthly":null},
        "local":{}
    }]))
    .unwrap();
    window.set_usage(usage);
    let mut ui = Interaction::default();
    ui.settings = Some(window);
    let text = screen(&ui);
    assert!(text.contains("Work") && text.contains("42"), "{text}");
}

#[test]
fn accounts_and_usage_commands_open_the_auth_settings_sections() {
    for (command, section, usage) in [("/accounts", "Providers", false), ("/usage", "Usage", true)]
    {
        let mut state = ClientState::default();
        let mut ui = Interaction::default();
        let action = ui.submit(command, &mut state).unwrap().unwrap();
        assert!(matches!(action.command, Command::GetSettings), "{command}");
        ui.track("settings".into(), action.pending);
        let snapshot = Snapshot {
            revision: 1,
            entries: vec![entry("codex", 0)],
        };
        ui.receive(&json!({"id":"settings","result":snapshot}), &mut state);
        let window = ui.settings.as_ref().unwrap();
        assert_eq!(window.group, 1, "{command}");
        assert_eq!(window.active_section(), Some(section), "{command}");
        assert_eq!(window.auth_usage_visible(), usage);
        let follow = ui.refresh_settings();
        assert_eq!(
            follow.is_some_and(|a| matches!(a.command, Command::Usage)),
            usage
        );
    }
}

#[test]
fn last_used_is_formatted_in_minutes_hours_and_days() {
    use spore_tui::usage_panel::format_last_used as f;
    assert_eq!(f(None, 1_000_000), "never");
    assert_eq!(f(Some(999_990), 1_000_000), "just now");
    assert_eq!(f(Some(1_000_000 - 600), 1_000_000), "10 minutes ago");
    assert_eq!(f(Some(1_000_000 - 7_300), 1_000_000), "2 hours ago");
    assert_eq!(f(Some(1_000_000 - 3 * 86_400), 1_000_000), "3 days ago");
}

#[test]
fn monitoring_commands_remain_available_while_a_turn_runs() {
    for command in ["/usage", "/jobs", "/accounts", "/settings"] {
        let mut ui = Interaction::default();
        let mut state = ClientState::default();
        state.busy = true;
        let action = ui
            .submit(command, &mut state)
            .unwrap_or_else(|error| panic!("{command}: {error}"))
            .expect("monitoring command must submit immediately");
        if command == "/jobs" {
            assert!(matches!(action.command, Command::ListJobs { .. }));
        } else {
            assert!(matches!(action.command, Command::GetSettings));
        }
        assert!(state.busy);
    }
}

#[test]
fn model_choices_remain_available_while_a_turn_runs() {
    for command in ["/model", "/models", "/model openai gpt-4.1"] {
        let mut ui = Interaction::default();
        let mut state = ClientState::default();
        state.busy = true;
        let action = ui.submit(command, &mut state).unwrap().unwrap();
        assert!(matches!(
            action.command,
            Command::ListModels | Command::SelectModel { .. }
        ));
        assert!(state.busy);
    }
}

#[test]
fn deferred_selections_report_pending_instead_of_applied() {
    use spore_tui::commands::Pending;
    for pending in [Pending::Model, Pending::AccountSelect] {
        let mut ui = Interaction::default();
        let mut state = ClientState::default();
        state.busy = true;
        ui.track("select".into(), pending);
        ui.receive(
            &json!({"id":"select","result":{"deferred":true}}),
            &mut state,
        );
        assert!(state.busy);
        assert!(
            state
                .command_note
                .as_deref()
                .unwrap()
                .contains("queued for the next interaction")
        );
        assert!(
            !state
                .command_note
                .as_deref()
                .unwrap()
                .contains("Primary model:")
        );
    }
}

#[test]
fn failed_usage_requests_require_an_explicit_retry() {
    use spore_tui::commands::Pending;
    for response in [
        json!({"error":{"message":"request id budget exhausted; reconnect"}}),
        json!({"result":{"accounts":"invalid"}}),
        json!({"result":{}}),
    ] {
        let mut ui = Interaction::default();
        let mut window = window();
        window.open_auth("Usage");
        window.requested = true;
        ui.settings = Some(window);
        let action = ui.refresh_settings().expect("initial usage request");
        assert!(matches!(action.pending, Pending::AuthUsage));
        ui.track("usage".into(), action.pending);
        let mut response = response;
        response["id"] = json!("usage");
        ui.receive(&response, &mut ClientState::default());
        assert!(!ui.settings.as_ref().unwrap().message.is_empty());
        for _ in 0..3 {
            assert!(
                ui.refresh_settings().is_none(),
                "failed usage must not loop"
            );
        }
        let window = ui.settings.as_mut().unwrap();
        window.focus = spore_tui::settings::Focus::Fields;
        assert!(matches!(
            window.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)),
            Effect::Usage
        ));
    }
}

#[test]
fn account_changes_invalidate_the_cached_provider_counts() {
    let mut window = window();
    window.requested = true;
    window.accounts_stale();
    assert!(!window.requested);
}

#[test]
fn model_rows_providers_and_usage_share_one_auth_and_models_tab() {
    let mut snapshot = Snapshot {
        revision: 1,
        entries: vec![
            entry("codex", 0),
            entry("claude", 1),
            Setting {
                key: "pinned_model".into(),
                ..entry("codex", 2)
            },
        ],
    };
    for item in &mut snapshot.entries {
        if item.key == "pinned_model" {
            item.group = GROUPS[1].into();
        }
    }
    let mut window = Window::default();
    window.load(snapshot);
    window.group = 1;
    assert_eq!(
        spore_tui::settings::TAB_AUTH,
        spore_tui::settings::TAB_MODEL
    );
    assert_eq!(
        window.sections(),
        ["Default Models", "Providers", "Usage"],
        "model rows come first, then providers, then usage"
    );
    window.select_section("Providers");
    assert!(
        window
            .entries()
            .iter()
            .all(|entry| entry.key.starts_with("auth.")),
        "the Providers section shows credential rows only"
    );
    window.select_section("Default Models");
    assert!(
        window
            .entries()
            .iter()
            .any(|entry| entry.key == "pinned_model"),
        "model rows stay on the merged tab"
    );
}
