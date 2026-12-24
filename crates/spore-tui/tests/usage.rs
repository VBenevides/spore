use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_protocol::{
    AccountKind, AccountQuota, AccountStatus, AccountSummary, Command, LocalUsage, QuotaWindow,
    UsageAccount, UsageStats,
};
use spore_tui::{
    ClientState, Editor,
    commands::{Interaction, Mode, Pending, PickerKind},
    usage_panel::{
        ActiveQuota, UsagePanel, UsageRow, account_label, compact_tokens, detail_lines,
        format_expiry, format_quota, format_reset, row_line,
    },
};
use unicode_width::UnicodeWidthStr;

const NOW: u64 = 1_000_000;

fn account(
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

fn usage_account(
    provider: &str,
    id: &str,
    label: Option<&str>,
    kind: AccountKind,
    active: bool,
    status: AccountStatus,
) -> UsageAccount {
    UsageAccount {
        provider: provider.into(),
        account_id: id.into(),
        label: label.map(Into::into),
        kind,
        active,
        status,
        cooldown_until: 0,
        expires_at: None,
        last_used_at: None,
        quota: AccountQuota::default(),
        quota_error: None,
        local: LocalUsage::default(),
    }
}

fn window(remaining_percent: u8, resets_at: u64) -> Option<QuotaWindow> {
    Some(QuotaWindow {
        remaining_percent,
        resets_at,
    })
}

fn sample_accounts() -> Vec<UsageAccount> {
    let mut work = usage_account(
        "claude",
        "claude-work-secret-id",
        Some("Work"),
        AccountKind::OAuth,
        true,
        AccountStatus::Quota,
    );
    work.cooldown_until = NOW + 4_200;
    work.expires_at = Some(NOW + 86_400);
    work.quota = AccountQuota {
        five_hour: window(80, NOW + 4_200),
        weekly: window(75, NOW + 2 * 86_400),
        monthly: window(50, NOW + 10 * 86_400),
    };
    work.local = LocalUsage {
        seven_days: UsageStats {
            interactions: 12,
            input_tokens: 345_700,
            output_tokens: 12_300,
        },
        thirty_days: UsageStats {
            interactions: 54,
            input_tokens: 1_200_000,
            output_tokens: 89_000,
        },
    };
    let mut main = usage_account(
        "codex",
        "codex-main-secret-id",
        Some("Main"),
        AccountKind::OAuth,
        false,
        AccountStatus::Quota,
    );
    main.quota = AccountQuota {
        five_hour: window(75, NOW + 1_800),
        weekly: window(20, NOW + 3 * 86_400),
        monthly: None,
    };
    vec![
        work,
        main,
        usage_account(
            "claude",
            "claude-personal-secret-id",
            Some("Personal"),
            AccountKind::ApiKey,
            false,
            AccountStatus::Ok,
        ),
    ]
}

fn open_usage(accounts: Vec<UsageAccount>) -> Interaction {
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    ui.track("usage".into(), Pending::Usage);
    ui.receive(
        &json!({"id":"usage","result":{"accounts":accounts}}),
        &mut state,
    );
    assert!(matches!(&ui.mode, Mode::Picker(picker) if picker.kind == PickerKind::Usage));
    ui
}

fn selected(ui: &Interaction) -> usize {
    match &ui.mode {
        Mode::Picker(picker) => picker.selected,
        _ => panic!("expected a picker"),
    }
}

fn expanded(ui: &Interaction) -> Option<usize> {
    match &ui.mode {
        Mode::Picker(picker) => picker.usage.as_ref().and_then(|panel| panel.expanded),
        _ => panic!("expected a picker"),
    }
}

fn marker_state(marker: &str) -> ClientState {
    let mut state = ClientState::default();
    state.preferences.colors = false;
    state.accept_snapshot(json!({
        "session":"usage-session",
        "workspace":"/workspace",
        "page_count":2,
        "messages":[{"role":"user","text":marker}]
    }));
    state.ready = true;
    state
}

fn render(ui: &Interaction, state: &ClientState, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            spore_tui::ui::draw_interactive(frame, state, &Editor::default(), 0, ui);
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

fn sample_row() -> UsageRow {
    UsageRow {
        provider: "opencode-go".into(),
        account: "Work".into(),
        kind: AccountKind::OAuth,
        active: true,
        status: AccountStatus::Quota,
        cooldown_until: 0,
        expires_at: Some(NOW + 86_400),
        last_used_at: Some(NOW - 3 * 86_400),
        quota_error: None,
        quota: AccountQuota {
            five_hour: window(75, NOW + 4_200),
            weekly: window(20, NOW + 2 * 86_400),
            monthly: None,
        },
        local: LocalUsage {
            seven_days: UsageStats {
                interactions: 12,
                input_tokens: 345_700,
                output_tokens: 12_300,
            },
            thirty_days: UsageStats {
                interactions: 54,
                input_tokens: 1_200_000,
                output_tokens: 89_000,
            },
        },
    }
}

#[test]
fn from_accounts_keeps_every_provider_and_orders_active_then_status_then_label() {
    let input = vec![
        usage_account(
            "codex",
            "codex-z",
            Some("zeta"),
            AccountKind::OAuth,
            false,
            AccountStatus::Ok,
        ),
        usage_account(
            "claude",
            "claude-z",
            Some("zeta"),
            AccountKind::OAuth,
            false,
            AccountStatus::Ok,
        ),
        usage_account(
            "claude",
            "claude-b",
            Some("Beta"),
            AccountKind::ApiKey,
            false,
            AccountStatus::Ok,
        ),
        usage_account(
            "claude",
            "claude-q",
            Some("alpha"),
            AccountKind::OAuth,
            false,
            AccountStatus::Quota,
        ),
        usage_account(
            "claude",
            "claude-e",
            Some("error"),
            AccountKind::OAuth,
            false,
            AccountStatus::Error,
        ),
        usage_account(
            "claude",
            "claude-active",
            Some("active"),
            AccountKind::OAuth,
            true,
            AccountStatus::Ok,
        ),
        usage_account(
            "claude",
            "claude-a",
            Some("alpha"),
            AccountKind::OAuth,
            false,
            AccountStatus::Ok,
        ),
    ];
    let panel = UsagePanel::from_accounts(&input);
    assert_eq!(panel.len(), input.len());
    assert!(!panel.is_empty());
    assert_eq!(panel.expanded, None);
    assert_eq!(
        panel
            .rows
            .iter()
            .map(|row| row.provider.as_str())
            .collect::<Vec<_>>(),
        [
            "claude", "claude", "claude", "claude", "claude", "claude", "codex"
        ]
    );
    assert_eq!(
        panel
            .rows
            .iter()
            .map(|row| row.account.as_str())
            .collect::<Vec<_>>(),
        ["active", "error", "alpha", "alpha", "Beta", "zeta", "zeta"]
    );
    assert!(panel.rows[0].active);
    assert_eq!(panel.rows[1].status, AccountStatus::Error);
    assert_eq!(panel.rows[2].status, AccountStatus::Quota);
    assert_eq!(panel.rows[3].status, AccountStatus::Ok);
    assert!(UsagePanel::from_accounts(&[]).is_empty());
}

#[test]
fn quota_reset_and_expiry_formatting_match_the_dashboard_contract() {
    assert_eq!(format_quota(Some(0)), "0%");
    assert_eq!(format_quota(Some(25)), "25%");
    assert_eq!(format_quota(None), "-");

    assert_eq!(format_reset(0, NOW), "unknown");
    assert_eq!(format_reset(NOW - 1, NOW), "ready");
    assert_eq!(format_reset(NOW, NOW), "ready");
    assert_eq!(format_reset(NOW + 4_200, NOW), "in 1h 10m");
    assert_eq!(format_reset(NOW + 42, NOW), "in 42s");
    assert_eq!(format_reset(NOW + 300, NOW), "in 5m");
    assert_eq!(format_reset(NOW + 3_600, NOW), "in 1h");
    assert_eq!(format_reset(NOW + 2 * 86_400 + 3 * 3_600, NOW), "in 2d 3h");

    assert_eq!(format_expiry(None, NOW), "—");
    assert_eq!(format_expiry(Some(NOW - 1), NOW), "expired");
    assert_eq!(format_expiry(Some(NOW), NOW), "expired");
    assert_eq!(format_expiry(Some(NOW + 4_200), NOW), "in 1h 10m");
    assert_eq!(format_expiry(Some(NOW + 86_400), NOW), "in 1d");
}

#[test]
fn quota_cells_show_remaining_values_for_all_three_windows() {
    let row = sample_row();
    let line = row_line(&row, 100, false, NOW, true);
    assert!(line.contains("75%"), "missing 5h remaining: {line:?}");
    assert!(line.contains("20%"), "missing 7d remaining: {line:?}");
    assert!(!line.contains("25%"), "remaining was inverted: {line:?}");
    assert!(
        !line.contains("80%"),
        "another window was inverted: {line:?}"
    );
    assert_eq!(format_quota(None), "-");
    assert!(
        line.split_whitespace().any(|cell| cell == "-"),
        "missing 30d window should render '-': {line:?}"
    );
    for width in [40, 60, 80, 100] {
        let line = row_line(&row, width, false, NOW, true);
        assert!(line.contains("75%"));
        assert!(line.contains("20%"));
        assert!(line.contains(" - "));
    }
}

#[test]
fn reset_uses_the_soonest_nonzero_window_then_cooldown_fallback() {
    let mut row = sample_row();
    row.quota = AccountQuota {
        five_hour: window(50, NOW + 3_600),
        weekly: window(50, NOW + 600),
        monthly: window(50, NOW + 900),
    };
    assert_eq!(row.reset_deadline(), NOW + 600);
    assert_eq!(format_reset(row.reset_deadline(), NOW), "in 10m");

    row.quota.monthly = window(50, 0);
    assert_eq!(row.reset_deadline(), NOW + 600);

    row.quota = AccountQuota {
        five_hour: window(50, NOW - 10),
        weekly: window(50, NOW - 5),
        monthly: None,
    };
    assert_eq!(format_reset(row.reset_deadline(), NOW), "ready");

    row.quota = AccountQuota::default();
    row.cooldown_until = 0;
    assert_eq!(row.reset_deadline(), 0);
    assert_eq!(format_reset(row.reset_deadline(), NOW), "unknown");

    row.cooldown_until = NOW + 300;
    assert_eq!(row.reset_deadline(), NOW + 300);
    assert_eq!(format_reset(row.reset_deadline(), NOW), "in 5m");
}

#[test]
fn space_toggles_one_expanded_row_at_a_time() {
    let mut ui = open_usage(sample_accounts());
    assert_eq!(selected(&ui), 0);
    assert_eq!(expanded(&ui), None);

    assert!(ui.toggle_usage_detail());
    assert_eq!(expanded(&ui), Some(0));
    assert!(ui.toggle_usage_detail());
    assert_eq!(expanded(&ui), None, "Space again collapses the row");

    assert!(ui.toggle_usage_detail());
    ui.move_selection(1);
    assert_eq!(selected(&ui), 1);
    assert!(ui.toggle_usage_detail());
    assert_eq!(expanded(&ui), Some(1), "only one row stays expanded");
    assert!(ui.toggle_usage_detail());
    assert_eq!(expanded(&ui), None);
}

#[test]
fn expanded_details_show_resets_and_compact_local_usage() {
    let row = sample_row();
    let lines = detail_lines(&row, 96, NOW, false);
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines[0],
        "  last used 3 days ago · 5h resets in 1h 10m · 7d resets in 2d · 30d -"
    );
    assert_eq!(
        lines[1],
        "  7d: 12 interactions · input 345.7k · output 12.3k"
    );
    assert_eq!(
        lines[2],
        "  30d: 54 interactions · input 1.2M · output 89.0k"
    );

    assert_eq!(compact_tokens(0), "0");
    assert_eq!(compact_tokens(999), "999");
    assert_eq!(compact_tokens(1_000), "1.0k");
    assert_eq!(compact_tokens(345_700), "345.7k");
    assert_eq!(compact_tokens(1_000_000), "1.0M");
    assert_eq!(compact_tokens(1_200_000), "1.2M");

    let mut unknown = sample_row();
    unknown.quota = AccountQuota::default();
    let lines = detail_lines(&unknown, 96, NOW, true);
    assert!(lines[0].contains("5h -"), "{:?}", lines[0]);
    assert!(lines[0].contains("7d -"), "{:?}", lines[0]);
    assert!(lines[0].contains("30d -"), "{:?}", lines[0]);
}

#[test]
fn account_label_is_single_line_sanitized_truncated_and_never_the_full_id() {
    let mut labelled = account(
        "codex",
        "account-codex-super-secret-full-id",
        Some("  Work\u{1b}[31m  "),
        AccountKind::OAuth,
        true,
        AccountStatus::Ok,
    );
    assert_eq!(account_label(&labelled), "Work[31m");

    labelled.label = Some("Line\nBreak".into());
    let label = account_label(&labelled);
    assert!(
        !label.contains('\n'),
        "label must stay on one row: {label:?}"
    );
    assert!(label.contains("LineBreak"));

    labelled.label = Some("x".repeat(120));
    assert_eq!(account_label(&labelled).chars().count(), 80);

    let mut unlabelled = account(
        "claude",
        "account-claude-personal",
        None,
        AccountKind::OAuth,
        false,
        AccountStatus::Ok,
    );
    unlabelled.label = Some("   ".into());
    let label = account_label(&unlabelled);
    assert_eq!(label, "account …rsonal");
    assert!(!label.contains("account-claude-personal"));
}

#[test]
fn dashboard_rows_never_expose_endpoints_keys_tokens_or_full_ids() {
    let endpoint = "https://api.example.test/v1";
    let key = "sk-live-very-secret";
    let token = "access_token_very_secret";
    let full_id = format!("account-{endpoint}-{key}-{token}-7K9Q2M");
    let mut summary = usage_account(
        "codex",
        &full_id,
        Some("Main"),
        AccountKind::OAuth,
        true,
        AccountStatus::Quota,
    );
    summary.quota = AccountQuota {
        five_hour: window(42, NOW + 4_200),
        weekly: window(20, NOW + 86_400),
        monthly: None,
    };
    summary.cooldown_until = NOW + 4_200;
    summary.expires_at = Some(NOW + 86_400);
    let panel = UsagePanel::from_accounts(std::slice::from_ref(&summary));
    let rendered = [
        panel.rows[0].account.clone(),
        row_line(&panel.rows[0], 100, true, NOW, false),
        detail_lines(&panel.rows[0], 100, NOW, false).join("\n"),
        format!("{:?}", panel.rows[0]),
        format!("{panel:?}"),
    ]
    .join("\n");
    for secret in [
        endpoint,
        key,
        token,
        full_id.as_str(),
        "very-secret",
        "access_token",
    ] {
        assert!(
            !rendered.contains(secret),
            "{secret} leaked into the usage dashboard"
        );
    }
    assert!(rendered.contains("Main"));
}

#[test]
fn row_lines_fit_narrow_widths_and_keep_type_and_quota_values() {
    let row = sample_row();
    for width in [40, 60, 80, 100] {
        let line = row_line(&row, width, false, NOW, true);
        assert!(
            line.width() <= width,
            "{line:?} exceeds width {width} ({})",
            line.width()
        );
        assert!(line.contains("OAuth"), "missing type at {width}: {line}");
        assert!(line.contains("75%"), "missing 5h at {width}: {line}");
        assert!(line.contains("20%"), "missing 7d at {width}: {line}");
    }
    for width in [1, 10] {
        let line = row_line(&row, width, true, NOW, false);
        assert!(line.width() <= width);
    }
}

#[test]
fn usage_picker_visibility_selection_and_search_are_read_only() {
    let mut ui = open_usage(sample_accounts());
    {
        let Mode::Picker(picker) = &ui.mode else {
            panic!("expected usage picker");
        };
        assert_eq!(picker.visible(), vec![0, 1, 2]);
        assert_eq!(picker.selected, 0);
    }
    ui.move_selection(-1);
    assert_eq!(selected(&ui), 0, "usage selection must not wrap upward");
    ui.move_selection(1);
    assert_eq!(selected(&ui), 1);
    ui.move_selection(isize::MAX);
    assert_eq!(selected(&ui), 2);
    ui.move_selection(1);
    assert_eq!(selected(&ui), 2, "usage selection must not wrap downward");
    ui.move_selection(-1);
    assert_eq!(selected(&ui), 1);

    ui.picker_text('/');
    ui.picker_text('w');
    ui.picker_backspace();
    let Mode::Picker(picker) = &ui.mode else {
        panic!("expected usage picker");
    };
    assert!(!picker.searching);
    assert!(picker.filter.is_empty());
    assert_eq!(picker.selected, 1);
    assert_eq!(picker.visible(), vec![0, 1, 2]);

    let mut empty = open_usage(Vec::new());
    assert!(matches!(
        &empty.mode,
        Mode::Picker(picker) if picker.visible().is_empty()
    ));
    empty.move_selection(1);
    assert_eq!(selected(&empty), 0);
    empty.move_selection(-1);
    assert_eq!(selected(&empty), 0);
}

#[test]
fn usage_overlay_renders_columns_and_keeps_the_conversation_visible() {
    let ui = open_usage(sample_accounts());
    let state = marker_state("conversation marker visible");
    for width in [120, 100, 80, 60, 40] {
        for height in [28, 32] {
            let text = render(&ui, &state, width, height);
            assert!(text.contains("Usage"), "missing title at {width}x{height}");
            for header in ["Account", "Type", "5h", "7d", "30d"] {
                assert!(
                    text.contains(header),
                    "missing {header} at {width}x{height}"
                );
            }
            assert!(
                text.contains("Space details"),
                "missing details hint at {width}x{height}"
            );
            assert!(
                text.contains("Esc close"),
                "missing close hint at {width}x{height}"
            );
            assert!(
                text.contains('✓') || text.contains('*'),
                "missing active marker at {width}x{height}"
            );
            assert!(
                text.contains("Work") && text.contains("Main"),
                "missing account rows at {width}x{height}"
            );
            assert!(
                text.contains("75%") && text.contains("20%"),
                "missing quota cells at {width}x{height}"
            );
            assert!(
                text.contains("conversation marker visible"),
                "conversation hidden behind the overlay at {width}x{height}"
            );
            if width >= 80 {
                assert!(
                    text.contains("Provider") && text.contains("Reset"),
                    "missing wide columns at {width}x{height}"
                );
            }
            if width >= 110 {
                assert!(
                    text.contains("Expires"),
                    "missing expiry on wide terminal at {width}x{height}"
                );
            } else {
                assert!(
                    !text.contains("Expires"),
                    "expiry is a wide-terminal column at {width}x{height}"
                );
            }
        }
    }
}

#[test]
fn expanded_rows_stay_within_the_viewport_and_do_not_overlap() {
    let mut ui = open_usage(sample_accounts());
    let state = marker_state("conversation marker visible");
    assert!(ui.toggle_usage_detail());
    for width in [120, 100, 80, 60, 40] {
        for height in [28, 32] {
            let text = render(&ui, &state, width, height);
            assert!(text.contains("conversation marker visible"));
            assert!(text.contains("Esc close"));
            if width >= 80 {
                assert!(
                    text.contains("7d:"),
                    "missing 7d details at {width}x{height}"
                );
                assert!(
                    text.contains("30d:"),
                    "missing 30d details at {width}x{height}"
                );
            }
        }
    }
}

#[test]
fn empty_usage_overlay_shows_the_empty_state_and_close_hint() {
    let ui = open_usage(Vec::new());
    let state = marker_state("conversation marker visible");
    let text = render(&ui, &state, 100, 24);
    assert!(text.contains("Usage"));
    assert!(text.contains("No accounts signed in."));
    assert!(text.contains("Esc close"));
    assert!(text.contains("conversation marker visible"));
}

#[test]
fn active_quota_keeps_the_windows_of_the_provider_on_screen() {
    let accounts = sample_accounts();
    let live = ActiveQuota::from_accounts(&accounts, "claude", None).expect("active windows");
    assert_eq!(live.provider, "claude");
    assert_eq!(
        live.quota.five_hour.map(|window| window.remaining_percent),
        Some(80)
    );
    assert_eq!(
        live.quota.weekly.map(|window| window.remaining_percent),
        Some(75)
    );
    // Only the active account of that provider counts, so a stored account that
    // is not in use never reaches the status line.
    assert!(ActiveQuota::from_accounts(&accounts, "codex", None).is_none());
    // No provider on screen, or no reported window, adds nothing.
    assert!(ActiveQuota::from_accounts(&accounts, "", None).is_none());
    let empty = vec![usage_account(
        "claude",
        "claude-empty",
        None,
        AccountKind::OAuth,
        true,
        AccountStatus::Ok,
    )];
    assert!(ActiveQuota::from_accounts(&empty, "claude", None).is_none());
}

#[test]
fn remember_quota_follows_the_provider_in_the_snapshot() {
    let mut state = ClientState::default();
    state.snapshot = json!({"provider": "claude", "model": "sonnet"});
    state.remember_quota(&sample_accounts());
    let live = state.quota.as_ref().expect("windows kept for the route");
    assert_eq!(live.provider, "claude");
    assert_eq!(
        live.quota.monthly.map(|window| window.remaining_percent),
        Some(50)
    );
    // Another route clears the windows instead of showing the old provider.
    state.snapshot = json!({"provider": "codex", "model": "gpt-5"});
    state.remember_quota(&sample_accounts());
    assert!(state.quota.is_none());
}

#[test]
fn quota_refresh_asks_once_per_route_and_keeps_the_last_windows() {
    let mut ui = Interaction::default();
    let mut state = marker_state("conversation marker");
    state.snapshot["provider"] = json!("claude");
    let action = ui
        .quota_refresh(&state)
        .expect("a route asks for its windows once");
    assert!(matches!(action.command, Command::Usage));
    assert!(matches!(action.pending, Pending::QuotaRefresh));
    // In flight, and then the same route stays quiet.
    assert!(ui.quota_refresh(&state).is_none());
    ui.track("quota".into(), Pending::QuotaRefresh);
    ui.receive(
        &json!({"id":"quota","result":{"accounts":sample_accounts()}}),
        &mut state,
    );
    assert_eq!(
        state.quota.as_ref().map(|live| live.provider.as_str()),
        Some("claude")
    );
    assert!(ui.quota_refresh(&state).is_none());
    // A failed refresh keeps the windows instead of wiping them.
    state.snapshot["provider"] = json!("codex");
    assert!(ui.quota_refresh(&state).is_some());
    ui.track("quota".into(), Pending::QuotaRefresh);
    ui.receive(
        &json!({"id":"quota","error":{"message":"no usage"}}),
        &mut state,
    );
    assert_eq!(
        state.quota.as_ref().map(|live| live.provider.as_str()),
        Some("claude")
    );
}

#[test]
fn background_quota_refresh_does_not_replace_interactive_requests_or_modes() {
    let mut ui = Interaction::default();
    let mut state = marker_state("conversation marker");
    state.snapshot["provider"] = json!("claude");
    ui.track("interactive".into(), Pending::State);
    ui.mode = Mode::Waiting("interactive request".into());
    assert!(ui.quota_refresh(&state).is_some());
    ui.track("quota".into(), Pending::QuotaRefresh);
    assert!(matches!(&ui.mode, Mode::Waiting(text) if text == "interactive request"));
    ui.receive(
        &json!({"id":"quota","result":{"accounts":sample_accounts()}}),
        &mut state,
    );
    assert!(state.quota.is_some());
    assert!(matches!(&ui.mode, Mode::Waiting(text) if text == "interactive request"));
    // The interactive response still has its own pending id.
    ui.receive(&json!({"id":"interactive","result":{}}), &mut state);
    assert!(matches!(ui.mode, Mode::Chat));

    let previous = state.quota.clone();
    ui.track("malformed".into(), Pending::QuotaRefresh);
    ui.receive(
        &json!({"id":"malformed","result":{"accounts":"invalid"}}),
        &mut state,
    );
    assert_eq!(state.quota, previous);
}

#[test]
fn failed_quota_fetch_keeps_only_the_same_accounts_last_known_windows() {
    let mut state = marker_state("conversation marker");
    state.snapshot["provider"] = json!("claude");
    let mut accounts = sample_accounts();
    state.remember_quota(&accounts);
    let previous = state.quota.clone();

    // Providers can return account metadata even when fetching quota fails.
    accounts[0].quota = AccountQuota::default();
    state.remember_quota(&accounts);
    assert_eq!(state.quota, previous);

    // A partial result updates known windows without erasing the others.
    accounts[0].quota.five_hour = window(42, NOW + 300);
    state.remember_quota(&accounts);
    let live = state.quota.as_ref().unwrap();
    assert_eq!(live.quota.five_hour, window(42, NOW + 300));
    assert_eq!(live.quota.weekly, previous.as_ref().unwrap().quota.weekly);

    // A different account must not inherit those cached percentages.
    accounts[0].account_id = "another-account".into();
    accounts[0].quota = AccountQuota::default();
    state.remember_quota(&accounts);
    assert!(state.quota.is_none());
}

#[test]
fn cached_quota_follows_route_changes_without_another_fetch() {
    let mut state = marker_state("conversation marker");
    state.snapshot["provider"] = json!("claude");
    state.remember_quota(&sample_accounts());
    let claude = state.quota.clone();
    assert!(claude.is_some());
    let mut snapshot = state.snapshot.clone();
    snapshot["provider"] = json!("codex");
    state.accept_snapshot(snapshot.clone());
    assert_ne!(state.quota, claude);
    snapshot["provider"] = json!("claude");
    state.accept_snapshot(snapshot);
    assert_eq!(state.quota, claude);
}

#[test]
fn account_change_asks_for_fresh_quota_even_on_the_same_route() {
    let mut ui = Interaction::default();
    let mut state = marker_state("conversation marker");
    state.snapshot["provider"] = json!("claude");
    state.snapshot["account"] = json!("claude-work-secret-id");
    assert!(ui.quota_refresh(&state).is_some());
    ui.track("quota".into(), Pending::QuotaRefresh);
    ui.receive(
        &json!({"id":"quota","result":{"accounts":sample_accounts()}}),
        &mut state,
    );
    assert_eq!(
        state.quota.as_ref().map(|live| live.account_id.as_str()),
        Some("claude-work-secret-id")
    );
    // Same route, same minute: nothing to do.
    assert!(ui.quota_refresh(&state).is_none());
    // The host yields to the sibling account, so its windows must be fetched.
    state.snapshot["account"] = json!("claude-personal-secret-id");
    assert!(ui.quota_refresh(&state).is_some());
}

#[test]
fn an_unavailable_provider_quota_is_visible_in_usage_and_the_footer() {
    let mut account = usage_account(
        "claude",
        "claude-main",
        Some("Claude"),
        AccountKind::OAuth,
        true,
        AccountStatus::Ok,
    );
    account.quota_error = Some("rate limited".into());
    let panel = UsagePanel::from_accounts(std::slice::from_ref(&account));
    let detail = detail_lines(&panel.rows[0], 96, NOW, false).join("\n");
    assert!(
        detail.contains("quota unavailable: rate limited"),
        "{detail}"
    );
    let live = ActiveQuota::from_accounts(std::slice::from_ref(&account), "claude", None)
        .expect("an unavailable quota still produces a footer state");
    assert_eq!(live.error.as_deref(), Some("rate limited"));
    // A provider with no windows and no error stays silent.
    let empty = usage_account(
        "claude",
        "claude-empty",
        None,
        AccountKind::OAuth,
        true,
        AccountStatus::Ok,
    );
    assert!(ActiveQuota::from_accounts(std::slice::from_ref(&empty), "claude", None).is_none());
}
