use serde_json::json;
use spore_protocol::{AccountKind, AccountStatus, AccountSummary, Command, Event, EventKind};
use spore_tui::{
    ClientState,
    commands::{
        Action, COMMANDS, CommandKind, Interaction, Mode, Pending, PickerKind, command_spec,
    },
};

fn summary(
    provider: &str,
    id: &str,
    label: Option<&str>,
    kind: AccountKind,
    active: bool,
    status: AccountStatus,
) -> AccountSummary {
    AccountSummary {
        provider: provider.into(),
        account_id: id.into(),
        label: label.map(Into::into),
        kind,
        active,
        status,
        remaining_percent: None,
        cooldown_until: 0,
        expires_at: None,
        last_used_at: None,
    }
}

fn accounts() -> Vec<AccountSummary> {
    let mut work = summary(
        "claude",
        "account-claude-work",
        Some("Work"),
        AccountKind::OAuth,
        true,
        AccountStatus::Quota,
    );
    work.remaining_percent = Some(80);
    vec![
        summary(
            "codex",
            "account-codex-secret",
            Some("Main"),
            AccountKind::OAuth,
            false,
            AccountStatus::Ok,
        ),
        summary(
            "claude",
            "account-claude-personal",
            Some("Personal"),
            AccountKind::OAuth,
            false,
            AccountStatus::Ok,
        ),
        work,
    ]
}

fn labels(ui: &Interaction) -> Vec<&str> {
    match &ui.mode {
        Mode::Picker(picker) => picker
            .items
            .iter()
            .map(|choice| choice.label.as_str())
            .collect(),
        _ => panic!("expected a picker"),
    }
}

fn open_accounts(ui: &mut Interaction, state: &mut ClientState) {
    let action = Action {
        command: Command::ListAccounts { provider: None },
        pending: Pending::Accounts,
    };
    ui.track("accounts".into(), action.pending);
    ui.receive(
        &json!({"id":"accounts","result":{"accounts":accounts()}}),
        state,
    );
}

#[test]
fn accounts_is_advertised_and_opens_auth_providers_in_settings() {
    assert!(COMMANDS.contains(&"/accounts"));
    assert_eq!(
        command_spec("/accounts").unwrap().kind,
        CommandKind::Accounts
    );
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    let action = ui.submit("/accounts", &mut state).unwrap().unwrap();
    assert!(matches!(action.command, Command::GetSettings));
    assert!(ui.settings.is_some());
}

#[test]
fn accounts_state_event_populates_sorted_rows_with_an_active_marker() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    let action = Action {
        command: Command::ListAccounts { provider: None },
        pending: Pending::Accounts,
    };
    ui.track("accounts-event".into(), action.pending);
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::AccountsState {
                accounts: accounts(),
            },
        })
        .unwrap();
    assert_eq!(state.accounts.len(), 3);
    let refreshed = state.accounts.clone();
    ui.accounts_changed(&refreshed, &mut state);
    let rows = labels(&ui);
    assert_eq!(
        rows,
        [
            "  claude · Personal · OAuth · ok · last used never",
            "✓ claude · Work · OAuth · quota · 80% left · last used never",
            "  codex · Main · OAuth · ok · last used never",
        ],
        "rows keep the provider groups and the server order inside a group"
    );
    assert!(matches!(
        &ui.mode,
        Mode::Picker(picker) if picker.kind == PickerKind::Accounts
    ));
}

#[test]
fn accounts_rows_keep_labels_but_never_expose_account_ids_or_tokens() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    let mut metadata = accounts();
    metadata[1].label = None;
    let action = Action {
        command: Command::ListAccounts { provider: None },
        pending: Pending::Accounts,
    };
    ui.track("accounts-secret".into(), action.pending);
    ui.receive(
        &json!({"id":"accounts-secret","result":{"accounts":metadata}}),
        &mut state,
    );
    let rows = labels(&ui).join("\n");
    assert!(rows.contains("Work"));
    assert!(!rows.contains("account-claude-work"));
    assert!(!rows.contains("account-codex-secret"));
    assert!(!rows.contains("access_token"));
    assert!(!rows.contains("refresh_token"));
    assert!(!rows.contains("api_key"));
    assert!(rows.contains("account …rsonal"), "short safe fallback");
}

#[test]
fn enter_selects_the_focused_account_and_closes_the_manager() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    open_accounts(&mut ui, &mut state);
    ui.move_selection(-1);
    let action = ui.choose().unwrap();
    assert!(matches!(
        action.command,
        Command::SelectAccount { provider, account_id }
            if provider == "claude" && account_id == "account-claude-personal"
    ));
    assert!(matches!(ui.mode, Mode::Chat));
    ui.track("select".into(), action.pending);
    ui.receive(
        &json!({"id":"select","result":{"accounts":accounts(),"selected":{"provider":"claude","account_id":"account-claude-personal"}}}),
        &mut state,
    );
    assert!(matches!(ui.mode, Mode::Chat));
    assert!(
        state
            .command_note
            .as_deref()
            .is_some_and(|note| note.contains("Active account switched: claude · Personal")),
        "{:?}",
        state.command_note
    );
    assert!(state.notes.is_empty());
}

#[test]
fn x_logs_out_the_selected_account_and_keeps_the_manager_open() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    open_accounts(&mut ui, &mut state);
    ui.move_selection(-1);
    let action = ui.logout_selected().unwrap();
    assert!(matches!(
        action.command,
        Command::LogoutAccount { provider, account_id }
            if provider == "claude" && account_id == "account-claude-personal"
    ));
    ui.track("logout".into(), action.pending);
    assert!(matches!(
        &ui.mode,
        Mode::Picker(picker) if picker.kind == PickerKind::Accounts
    ));
    ui.receive(
        &json!({"id":"logout","result":{"accounts":accounts()}}),
        &mut state,
    );
    assert!(
        state
            .command_note
            .as_deref()
            .is_some_and(|note| note.contains("Logged out: claude · Personal")),
        "{:?}",
        state.command_note
    );
    assert!(matches!(
        &ui.mode,
        Mode::Picker(picker) if picker.kind == PickerKind::Accounts
    ));
}

#[test]
fn account_refresh_retains_the_selected_identity() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    open_accounts(&mut ui, &mut state);
    ui.move_selection(-1);
    let mut refreshed = accounts();
    refreshed[1].status = AccountStatus::Error;
    ui.accounts_changed(&refreshed, &mut state);
    match &ui.mode {
        Mode::Picker(picker) => assert_eq!(picker.selected, 0, "{:?}", labels(&ui)),
        _ => panic!("expected account picker"),
    }
    assert!(labels(&ui)[0].contains("Personal · OAuth · error"));
}

#[test]
fn the_picker_shows_the_stored_order_and_move_keys_act_on_it() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    open_accounts(&mut ui, &mut state);
    let rows = labels(&ui);
    assert!(
        rows[0].contains("Personal") && rows[1].contains("Work"),
        "rows keep the server order inside a provider: {rows:?}"
    );

    ui.move_selection(-1);
    let action = ui.move_account(1).expect("a move action");
    assert!(matches!(
        &action.command,
        Command::MoveAccount { provider, account_id, delta }
            if provider == "claude" && account_id == "account-claude-personal" && *delta == 1
    ));
    assert!(matches!(action.pending, Pending::Accounts));
    assert!(
        ui.move_account(0).is_none(),
        "only up and down are accepted"
    );

    ui.track("move".into(), action.pending);
    let mut moved = accounts();
    moved.swap(1, 2);
    ui.receive(
        &json!({"id":"move","result":{"accounts":moved}}),
        &mut state,
    );
    let rows = labels(&ui);
    assert!(
        rows[0].contains("Work") && rows[1].contains("Personal"),
        "the refreshed list shows the saved order: {rows:?}"
    );
}

#[test]
fn empty_account_state_keeps_chat_and_notes_the_reason() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    let action = Action {
        command: Command::ListAccounts { provider: None },
        pending: Pending::Accounts,
    };
    ui.track("empty".into(), action.pending);
    ui.receive(&json!({"id":"empty","result":{"accounts":[]}}), &mut state);
    assert!(matches!(ui.mode, Mode::Chat));
    assert_eq!(
        state.notes.back().map(String::as_str),
        Some("No accounts available.")
    );
}

#[test]
fn account_errors_are_noted_and_keep_an_open_manager() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    open_accounts(&mut ui, &mut state);
    ui.move_selection(-1);
    let action = ui.logout_selected().unwrap();
    ui.track("logout-error".into(), action.pending);
    state.accounts = accounts();
    ui.receive(
        &json!({"id":"logout-error","error":{"message":"account is in use"}}),
        &mut state,
    );
    assert!(matches!(
        &ui.mode,
        Mode::Picker(picker) if picker.kind == PickerKind::Accounts && picker.selected == 0
    ));
    assert_eq!(
        state.notes.back().map(String::as_str),
        Some("account is in use")
    );
}

#[test]
fn a_finished_login_returns_the_manager_to_every_provider() {
    let mut state = ClientState::default();
    let mut ui = Interaction::default();
    let action = ui.submit("/accounts claude", &mut state).unwrap().unwrap();
    ui.track("accounts".into(), action.pending);
    let mut single = accounts();
    single.retain(|account| account.provider == "claude");
    ui.receive(
        &json!({"id":"accounts","result":{"accounts":single}}),
        &mut state,
    );
    assert_eq!(labels(&ui).len(), 3, "two claude rows and the add row");

    let action = ui.add_account().expect("the add row starts a login");
    assert!(matches!(action.command, Command::Login { .. }));
    let challenge_pending = action.pending;
    ui.track("challenge".into(), challenge_pending);
    state.accounts = single;
    ui.receive(
        &json!({"id":"challenge","result":{"provider":"claude","method":"api_key"}}),
        &mut state,
    );
    let action = ui
        .submit("claude-secret", &mut state)
        .unwrap()
        .expect("the key finishes the login");
    assert!(matches!(action.command, Command::LoginComplete { .. }));
    ui.track("complete".into(), action.pending);
    ui.receive(
        &json!({"id":"complete","result":{"message":"Signed in to Claude."}}),
        &mut state,
    );
    assert!(
        matches!(&ui.mode, Mode::Picker(picker) if picker.kind == PickerKind::Accounts),
        "the manager reopens after a login that started from it"
    );

    state.accounts = accounts();
    ui.accounts_changed(&accounts(), &mut state);
    let rows = labels(&ui);
    assert_eq!(rows.len(), 3, "one row per account: {rows:?}");
    assert!(rows.iter().any(|row| row.contains("codex")), "{rows:?}");
    assert!(
        !rows.iter().any(|row| row.contains("Add account")),
        "the full manager has no add row: {rows:?}"
    );
}
