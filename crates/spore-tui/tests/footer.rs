use serde_json::json;
use spore_tui::{
    ClientState,
    commands::{Interaction, Mode},
    footer::{self, COMPACT_SEGMENTS, FULL_SEGMENTS, MINIMAL_SEGMENTS, Segment, StatusPreset},
    theme::{ColorMode, Theme, Token},
};
use std::{
    fs::{self, FileTimes, OpenOptions},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant, SystemTime},
};
use tempfile::{TempDir, tempdir};
use unicode_width::UnicodeWidthStr;

const SEPARATOR: &str = " · ";

fn metrics_state() -> ClientState {
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({
        "isolation": {"backend": "none", "filesystem": false},
        "mode": "act",
        "provider": "codex",
        "model": "gpt-5",
        "workspace": "/work/project",
        "context_used": 15000,
        "context_limit": 128000,
        "context_percent": 11.71875,
        "cost_usd": 0.0123,
        "quota": {"remaining_percent": 25.0}
    });
    state.input_tokens = 970;
    state.output_tokens = 109;
    state.cache_read_tokens = 15000;
    state.cache_write_tokens = 2000;
    state
}

fn with_rate(mut state: ClientState) -> (ClientState, Instant) {
    let start = Instant::now();
    state.activity.start(start);
    state.activity.finish(start + Duration::from_secs(10));
    (state, start + Duration::from_secs(10))
}

#[test]
fn context_bar_handles_zero_twelve_full_and_narrow_widths() {
    assert_eq!(footer::context_bar(0.0, 8), "[░░░░░░░░]");
    assert_eq!(footer::context_bar(12.0, 8), "[█░░░░░░░]");
    assert_eq!(footer::context_bar(100.0, 8), "[████████]");
    assert_eq!(footer::context_bar(150.0, 8), "[████████]");
    assert_eq!(footer::context_bar(-5.0, 8), "[░░░░░░░░]");
    assert_eq!(footer::context_bar(f64::NAN, 8), "[░░░░░░░░]");
    assert_eq!(footer::context_bar(0.0, 1), "[░]");
    assert_eq!(footer::context_bar(1.0, 1), "[█]");
    assert_eq!(footer::context_bar(12.0, 2), "[█░]");
    assert_eq!(footer::context_bar(12.0, 0), "[█]");
}

#[test]
fn cache_counters_and_hit_rate_are_truthful_and_bounded() {
    assert_eq!(
        footer::cache_hit_percent(15000, 2000, 970),
        Some(83),
        "15000 / (970 + 15000 + 2000) rounds to 83%"
    );
    assert_eq!(footer::cache_hit_percent(100, 0, 0), Some(100));
    assert_eq!(footer::cache_hit_percent(1, 0, 2), Some(33));
    assert_eq!(footer::cache_hit_percent(0, 50, 50), Some(0));
    assert_eq!(footer::cache_hit_percent(0, 0, 970), None);
    assert_eq!(footer::cache_hit_percent(0, 0, 0), None);

    let mut state = metrics_state();
    state.preferences.status_preset = StatusPreset::Full;
    let row = footer::rows(&state, 400, Instant::now())[1].clone();
    assert!(row.contains("CH 83%"), "{row}");
    assert!(row.contains("R15k W2k"), "{row}");

    state.cache_read_tokens = 15000;
    state.cache_write_tokens = 0;
    state.input_tokens = 0;
    let read_only = footer::rows(&state, 400, Instant::now())[1].clone();
    assert!(read_only.contains("CH 100%"), "{read_only}");
    assert!(read_only.contains("R15k"), "{read_only}");
    assert!(!read_only.contains("W0"), "{read_only}");

    state.cache_read_tokens = 0;
    state.cache_write_tokens = 50;
    state.input_tokens = 100;
    let write_only = footer::rows(&state, 400, Instant::now())[1].clone();
    assert!(write_only.contains("CH 0%"), "{write_only}");
    assert!(write_only.contains("W50"), "{write_only}");
    assert!(!write_only.contains("R0"), "{write_only}");

    state.cache_read_tokens = 0;
    state.cache_write_tokens = 0;
    let no_cache = footer::rows(&state, 400, Instant::now());
    let text = no_cache.join("\n");
    assert!(!text.contains("CH "), "{text}");
    assert!(!text.contains("R0"), "{text}");
    assert!(!text.contains("W0"), "{text}");
}

#[test]
fn unselected_footer_says_no_model_selected() {
    let mut state = metrics_state();
    state.snapshot["provider"] = serde_json::Value::Null;
    state.snapshot["model"] = serde_json::Value::Null;
    state.snapshot["route_role"] = json!("none");
    let row = footer::rows(&state, 200, Instant::now())[1].clone();
    assert!(row.contains("no model selected"), "{row}");
    assert!(!row.contains("unknown provider"), "{row}");
    assert!(!row.contains("unknown model"), "{row}");

    state.snapshot["provider"] = json!("codex");
    let row = footer::rows(&state, 200, Instant::now())[1].clone();
    assert!(row.contains("codex/no model"), "{row}");
    assert!(!row.contains("unknown"), "{row}");
}

#[test]
fn context_meter_follows_live_prompt_size_against_the_model_window() {
    let (mut state, now) = with_rate(metrics_state());
    // Stale snapshot: window known, no measured usage yet.
    state.snapshot["context_used"] = json!(null);
    state.snapshot["context_percent"] = json!(null);
    state.snapshot["context_limit"] = json!(500_000);
    state.context_tokens = 250_000;
    let row = &footer::rows(&state, 200, now)[1];
    assert!(row.contains("ctx 250k/500k [████░░░░] 50%"), "{row}");
}

#[test]
fn tokens_field_splits_uncached_and_cached_input() {
    let mut state = metrics_state();
    state.input_tokens = 12_000_000;
    state.cache_read_tokens = 1_200_000_000;
    state.cache_write_tokens = 0;
    let row = footer::rows(&state, 300, Instant::now())[1].clone();
    assert!(row.contains("↑12M/1.2B ↓109"), "{row}");

    state.cache_write_tokens = 3_000;
    let row = footer::rows(&state, 300, Instant::now())[1].clone();
    assert!(row.contains("↑12M/1.2B ↓109"), "{row}");
}

#[test]
fn quota_color_marks_low_remaining_percentages() {
    assert_eq!(footer::quota_token(Some(4)), Token::Error);
    assert_eq!(footer::quota_token(Some(5)), Token::Error);
    assert_eq!(footer::quota_token(Some(6)), Token::Warning);
    assert_eq!(footer::quota_token(Some(20)), Token::Warning);
    assert_eq!(footer::quota_token(Some(21)), Token::Emerald);
    assert_eq!(footer::quota_token(None), Token::Muted);
}

#[test]
fn wide_status_row_shows_warning_model_quota_cache_context_cost_tokens_rate() {
    let (state, now) = with_rate(metrics_state());
    let rows = footer::rows(&state, 200, now);
    let location = &rows[0];
    assert!(
        location.starts_with("UNSANDBOXED /work/project"),
        "{location}"
    );
    let row = &rows[1];
    assert!(row.starts_with("codex/gpt-5 · quota 25%"), "{row}");
    assert!(!row.contains("ACT"), "{row}");
    assert!(row.contains("CH 83%"), "{row}");
    assert!(row.contains("ctx 15k/128k [█░░░░░░░] 12%"), "{row}");
    assert!(row.contains("$0.01"), "{row}");
    assert!(row.contains("↑970/17k ↓109"), "{row}");
    assert!(row.contains("10.9 t/s"), "{row}");
    assert_eq!(row.matches("quota").count(), 1, "{row}");
    assert!(!row.ends_with(SEPARATOR), "{row}");
}
#[test]
fn model_quota_grouping_keeps_quota_next_to_the_route() {
    let mut state = metrics_state();
    let grouped = footer::rows(&state, 200, Instant::now())[1].clone();
    assert!(
        grouped.contains("codex/gpt-5 · quota 25%"),
        "model and quota share one left group: {grouped}"
    );
    assert_eq!(grouped.matches("quota").count(), 1, "{grouped}");

    state.preferences.status_preset = StatusPreset::Custom;
    state.preferences.status_segments = vec![Segment::Mode, Segment::Quota];
    let without_model = footer::rows(&state, 200, Instant::now())[1].clone();
    assert!(!without_model.contains("ACT"), "{without_model}");
    assert!(!without_model.contains("codex"), "{without_model}");
    assert!(
        without_model.contains("quota 25%"),
        "quota falls back to the right row without a model group: {without_model}"
    );

    state.preferences.status_segments = vec![Segment::Mode, Segment::Model];
    let without_quota = footer::rows(&state, 200, Instant::now())[1].clone();
    assert!(without_quota.contains("codex/gpt-5"), "{without_quota}");
    assert!(!without_quota.contains("quota"), "{without_quota}");

    state.preferences.status_segments = vec![Segment::Mode, Segment::Provider];
    let provider_only = footer::rows(&state, 200, Instant::now())[1].clone();
    assert!(provider_only.contains("codex"), "{provider_only}");
    assert!(!provider_only.contains("gpt-5"), "{provider_only}");
}

#[test]
fn status_row_drops_rightmost_fields_first_at_narrow_widths() {
    let (root, workspace) = git_repo();
    let _ = &root;
    let (state, now) = with_rate(state_at(&workspace));
    for width in [
        0, 1, 2, 5, 12, 20, 25, 40, 50, 60, 75, 80, 90, 100, 120, 130, 140, 160, 200,
    ] {
        for row in footer::rows(&state, width, now) {
            assert!(row.width() <= width, "width {width}: {row}");
        }
    }
    let rows = footer::rows(&state, 200, now);
    assert!(rows[0].contains("(main)"), "{}", rows[0]);
    assert!(rows[1].contains("$0.01"), "{}", rows[1]);
    assert!(rows[1].contains("↑970/17k ↓109"), "{}", rows[1]);

    let narrow = footer::rows(&state, 60, now)[1].clone();
    assert!(!narrow.contains("$0.01"), "{narrow}");
    assert!(!narrow.contains('↑'), "{narrow}");
    assert!(!narrow.contains("t/s"), "{narrow}");
    assert!(narrow.contains("CH 83%"), "{narrow}");

    let meter = footer::rows(&state, 80, now)[1].clone();
    assert!(meter.contains("CH 83%"), "{meter}");
    assert!(meter.contains("ctx 15k/128k"), "{meter}");
    assert!(meter.contains("12%"), "{meter}");
    assert!(!meter.contains("t/s"), "{meter}");

    let percent_only = footer::rows(&state, 44, now)[1].clone();
    assert!(percent_only.contains("CH 83%"), "{percent_only}");
    assert!(percent_only.contains("ctx 12%"), "{percent_only}");
    assert!(!percent_only.contains("128k"), "{percent_only}");

    let left_only = footer::rows(&state, 35, now)[1].clone();
    assert!(!left_only.contains("ctx"), "{left_only}");
    assert!(left_only.contains("codex/gpt-5"), "{left_only}");
}
#[test]
fn location_row_is_workspace_and_git_only() {
    let (_root, workspace) = git_repo();
    let state = state_at(&workspace);
    let rows = footer::rows(&state, 120, Instant::now());
    assert_eq!(rows.len(), 3);
    assert!(rows[0].contains("(main)"), "{}", rows[0]);
    assert!(
        rows[0].contains(&display_workspace(&workspace)),
        "{}",
        rows[0]
    );
    assert!(!rows[0].contains("session"), "{}", rows[0]);
    assert!(!rows.join(" ").contains("spore 0.1.0"));
    let mut state = state;
    state.preferences.footer_details = false;
    let rows = footer::rows(&state, 120, Instant::now());
    assert_eq!(rows.len(), 2, "location plus the status row");
    assert!(rows[0].contains(&display_workspace(&workspace)));
    assert!(rows[1].contains("🔧 ACT"), "{}", rows[1]);
    for width in [0, 5, 20, 40, 80] {
        for row in footer::rows(&state, width, Instant::now()) {
            assert!(row.width() <= width);
        }
    }
}
#[test]
fn git_numstat_parsing_handles_binary_and_malformed_output() {
    assert_eq!(
        footer::parse_numstat(b"12\t3\tsrc/a.rs\n-\t-\timage.png\n"),
        Some((12, 3))
    );
    assert_eq!(footer::parse_numstat(b""), Some((0, 0)));
    assert_eq!(footer::parse_numstat(b"not-numstat"), None);
    assert_eq!(footer::parse_numstat(b"1\t2\t\n"), Some((1, 2)));
}

#[test]
fn git_changes_counts_tracked_untracked_and_binary_files() {
    let Some((_root, workspace)) = real_git_repo() else {
        return;
    };
    let clean = footer::git_changes_uncached(&workspace).unwrap();
    assert_eq!((clean.added, clean.removed), (0, 0), "{clean:?}");
    assert!(!clean.dirty);

    modify_tracked(&workspace);
    write(workspace.join("new.txt"), "one\ntwo\n");
    write(
        workspace.join("ignored.log"),
        "ignored one\nignored two\nignored three\n",
    );
    let changes = footer::git_changes_uncached(&workspace).unwrap();
    assert_eq!(
        (changes.added, changes.removed),
        (14, 3),
        "12 tracked additions + 2 untracked; ignored file excluded"
    );
    assert!(changes.dirty);

    write(workspace.join("new.txt"), "");
    fs::write(workspace.join("binary.bin"), [0, 1, 2, 3, 4]).unwrap();
    let binary = footer::git_changes_uncached(&workspace).unwrap();
    assert_eq!(
        (binary.added, binary.removed),
        (12, 3),
        "binary numstat and untracked binary contribute zero"
    );
}

#[test]
fn git_changes_cache_holds_for_the_ttl_then_refreshes() {
    let Some((_root, workspace)) = real_git_repo() else {
        return;
    };
    let now = Instant::now();
    let clean = footer::git_changes_at(&workspace, now).unwrap();
    assert_eq!((clean.added, clean.removed), (0, 0));
    modify_tracked(&workspace);
    let cached = footer::git_changes_at(&workspace, now).unwrap();
    assert_eq!(
        (cached.added, cached.removed),
        (0, 0),
        "same-instant render reuses the cached counts"
    );
    let refreshed = footer::git_changes_at(&workspace, now + Duration::from_millis(800)).unwrap();
    assert_eq!((refreshed.added, refreshed.removed), (12, 3));
}

#[test]
fn unavailable_git_omits_counts_without_losing_the_branch() {
    let root = tempdir().unwrap();
    assert_eq!(footer::git_changes_uncached(root.path()), None);
    let mut state = ClientState::default();
    state.snapshot = json!({"workspace": root.path()});
    let rows = footer::rows(&state, 120, Instant::now());
    assert!(!rows[0].contains("+ / "), "{}", rows[0]);
    assert!(!rows[0].contains("session"), "{}", rows[0]);
}

#[test]
fn row_one_renders_branch_dirty_marker_counts_and_pig_colors() {
    let Some((_root, workspace)) = real_git_repo() else {
        return;
    };
    modify_tracked(&workspace);
    set_modified(
        &workspace.join(".git/index"),
        SystemTime::UNIX_EPOCH + Duration::from_secs(1),
    );
    let mut state = state_at(&workspace);
    state.snapshot["isolation"] = json!({"backend": "bwrap", "filesystem": true});
    let rows = footer::rows(&state, 120, Instant::now());
    assert!(rows[0].contains("(main*)"), "{}", rows[0]);
    assert!(rows[0].contains("12+ / 3-"), "{}", rows[0]);
    assert!(
        rows[0].contains(&display_workspace(&workspace)),
        "{}",
        rows[0]
    );
    assert!(!rows[0].contains("session"), "{}", rows[0]);
    assert!(!rows.join(" ").contains("spore 0.1.0"));

    let styled = footer::styled_rows(&state, 120, Instant::now());
    assert_eq!(styled.len(), 3);
    let theme = Theme::current(state.preferences.colors);
    let span = |text: &str| {
        styled[0]
            .spans
            .iter()
            .find(|span| span.content.as_ref() == text)
            .unwrap_or_else(|| panic!("{text} span missing from {:?}", styled[0].spans))
    };
    assert_eq!(span("12+").style.fg, Some(theme.color(Token::Emerald)));
    assert_eq!(span("3-").style.fg, Some(theme.color(Token::Error)));
    assert_eq!(span(" / ").style.fg, Some(theme.color(Token::Muted)));
    assert!(
        styled[1].spans.iter().all(|span| {
            let token = if span.content.starts_with("CH ") {
                Token::Warning
            } else if span.content.starts_with("quota ") {
                Token::Emerald
            } else {
                Token::Muted
            };
            span.style.fg == Some(theme.color(token))
        }),
        "the metrics row stays muted except cache hit and quota"
    );
}

#[test]
fn narrow_row_one_drops_counts_before_path_and_branch() {
    let Some((_root, workspace)) = real_git_repo() else {
        return;
    };
    modify_tracked(&workspace);
    set_modified(
        &workspace.join(".git/index"),
        SystemTime::UNIX_EPOCH + Duration::from_secs(1),
    );
    let state = state_at(&workspace);
    // Leave room for the workspace and branch but not for the change counts.
    let width = display_workspace(&workspace).len() + 16;
    let narrow = footer::rows(&state, width, Instant::now())[0].clone();
    assert!(!narrow.contains("+ / "), "{narrow}");
    assert!(narrow.contains("(main*)"), "{narrow}");
    assert!(narrow.contains(&display_workspace(&workspace)), "{narrow}");
}

#[test]
fn zero_change_counts_are_omitted() {
    let Some((_root, workspace)) = real_git_repo() else {
        return;
    };
    let state = state_at(&workspace);
    let row = footer::rows(&state, 120, Instant::now())[0].clone();
    assert!(row.contains("(main)"), "{row}");
    assert!(!row.contains("0+ / 0-"), "{row}");
    assert!(!row.contains("+ / "), "{row}");
}

#[test]
fn isolated_and_unknown_metrics_do_not_render_warnings_or_placeholders() {
    let mut state = ClientState::default();
    state.snapshot = json!({
        "isolation": {"backend": "bwrap", "filesystem": true},
        "mode": "plan",
        "provider": "codex",
        "model": "long-model-界",
        "workspace": "/work/project",
        "quota": null
    });
    let rows = footer::rows(&state, 200, Instant::now());
    let primary = &rows[1];
    assert!(primary.contains("codex/long-model-界"), "{primary}");
    assert!(!primary.contains("ACT"), "{primary}");
    assert!(!primary.contains("UNSANDBOXED"), "{primary}");
    assert!(!primary.contains("ctx"), "{primary}");
    assert!(!primary.contains('$'), "{primary}");
    assert!(!primary.contains("quota"), "{primary}");
    assert!(!primary.contains("t/s"), "{primary}");
    assert!(!primary.contains('↑'), "{primary}");
    assert!(!primary.contains("CH "), "{primary}");
}

#[test]
fn footer_never_renders_secret_material_from_the_snapshot() {
    let mut state = metrics_state();
    state.snapshot["api_key"] = json!("sk-live-secret-value");
    state.snapshot["endpoint"] = json!("https://secret.example.test/v1");
    state.snapshot["auth"] = json!({"token": "Bearer top-secret"});
    state.snapshot["usage"] = json!({
        "input_tokens": 970,
        "output_tokens": 109,
        "cache_read_tokens": 15000,
        "cache_write_tokens": 2000
    });
    state.preferences.status_preset = StatusPreset::Full;
    let rows = footer::rows(&state, 500, Instant::now());
    let text = rows.join("\n");
    assert!(!text.contains("sk-live"), "{text}");
    assert!(!text.contains("Bearer"), "{text}");
    assert!(!text.contains("secret.example"), "{text}");
    assert!(text.contains("CH 83%"), "{text}");
    assert!(text.contains("R15k W2k"), "{text}");
}

#[test]
fn footer_sanitizes_control_characters_and_never_wraps() {
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({
        "isolation": {"backend": "none", "filesystem": false},
        "mode": "act\nPLAN",
        "provider": "provider\u{1b}[31m",
        "model": "model\nINJECT",
        "workspace": "/work/\u{1b}[31mproject",
        "session": "session\nname"
    });
    for width in [20, 40, 80, 120] {
        let rows = footer::rows(&state, width, Instant::now());
        for row in &rows {
            assert!(row.width() <= width);
            assert!(!row.contains('\n'));
            assert!(!row.contains('\u{1b}'));
        }
    }
}

#[test]
fn hint_selection_is_adaptive_and_settings_owns_its_own_guidance() {
    let mut state = ClientState::default();
    state.ready = true;
    let idle = Interaction::default();
    assert_eq!(
        footer::hint(&state, &idle, 120),
        "Enter send · Shift+Enter newline · / commands · Ctrl+O details"
    );

    state.busy = true;
    assert_eq!(
        footer::hint(&state, &idle, 120),
        "Esc cancel · send: steer · Alt+Enter steer · Ctrl+O details"
    );
    let mut queue = Interaction::default();
    queue.submit("/send-queue always", &mut state).unwrap();
    assert_eq!(
        footer::hint(&state, &queue, 120),
        "Esc cancel · send: queue · Alt+Enter steer · Ctrl+O details"
    );
    state.busy = false;

    let mut picker = Interaction::default();
    picker.submit("/login", &mut state).unwrap();
    assert!(matches!(picker.mode, Mode::Picker(_)));
    assert_eq!(
        footer::hint(&state, &picker, 120),
        "↑↓ move · Enter select · Esc back"
    );

    let mut login = Interaction::default();
    login.mode = Mode::Login {
        provider: "codex".into(),
        url: Some("https://example.test/device".into()),
        automatic: false,
        user_code: None,
        expires_in: None,
    };
    login.settings = Some(spore_tui::settings::Window::default());
    assert_eq!(
        footer::hint(&state, &login, 120),
        "O open · X copy · Esc cancel"
    );

    let mut settings = Interaction::default();
    settings.settings = Some(spore_tui::settings::Window::default());
    assert_eq!(footer::hint(&state, &settings, 120), "");

    let narrow = footer::hint(&state, &idle, 20);
    assert!(narrow.width() <= 20);
    assert!(narrow.ends_with("..."));
    assert_eq!(footer::hint(&state, &idle, 0), "");
}

#[test]
fn queued_messages_add_the_recall_hint() {
    let mut state = ClientState::default();
    state.ready = true;
    state.queued.push_back("follow-up".into());
    let ui = Interaction::default();
    assert_eq!(
        footer::hint(&state, &ui, 160),
        "Enter send · Shift+Enter newline · / commands · Alt+Up edit queue · Ctrl+O details"
    );

    state.busy = true;
    assert_eq!(
        footer::hint(&state, &ui, 160),
        "Esc cancel · send: steer · Alt+Enter steer · Alt+Up edit queue · Ctrl+O details"
    );
    let narrow = footer::hint(&state, &ui, 20);
    assert!(narrow.width() <= 20, "{narrow}");

    state.busy = false;
    state.transcript_scroll = 2;
    assert!(
        footer::hint(&state, &ui, 160).contains("Alt+Up edit queue"),
        "scrolled chat keeps the queue recall hint"
    );
}

#[test]
fn scrolled_history_and_unready_hints_stay_concise() {
    let mut state = ClientState::default();
    state.ready = true;
    state.transcript_scroll = 2;
    let ui = Interaction::default();
    let hint = footer::hint(&state, &ui, 120);
    assert!(hint.starts_with("PgDn latest"));
    assert!(hint.contains("Ctrl+O details"));

    state.transcript_scroll = 0;
    state.ready = false;
    state.status = "Connecting to server".into();
    assert_eq!(footer::hint(&state, &ui, 120), "Connecting to server");

    state.status.clear();
    assert_eq!(
        footer::hint(&state, &ui, 120),
        "Enter send · Shift+Enter newline · / commands · Ctrl+O details"
    );
}

fn write(path: impl AsRef<Path>, text: &str) {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn set_modified(path: &Path, time: SystemTime) {
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_times(FileTimes::new().set_modified(time)).unwrap();
}

fn git_repo() -> (TempDir, PathBuf) {
    let root = tempdir().unwrap();
    let workspace = root.path().to_path_buf();
    write(workspace.join(".git/HEAD"), "ref: refs/heads/main\n");
    write(
        workspace.join(".git/refs/heads/main"),
        "0123456789abcdef0123456789abcdef01234567\n",
    );
    (root, workspace)
}

fn run_git(workspace: &Path, arguments: &[&str]) -> bool {
    Command::new("git")
        .args(arguments)
        .current_dir(workspace)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Real repository for change-count tests. Returns `None` when Git is absent.
fn real_git_repo() -> Option<(TempDir, PathBuf)> {
    if !git_available() {
        return None;
    }
    let root = tempdir().ok()?;
    let workspace = root.path().to_path_buf();
    if !run_git(&workspace, &["init", "-q"])
        || !run_git(&workspace, &["symbolic-ref", "HEAD", "refs/heads/main"])
    {
        return None;
    }
    write(workspace.join(".gitignore"), "ignored.log\n");
    write(workspace.join("tracked.txt"), &baseline_text());
    fs::write(workspace.join("binary.bin"), [0, 1, 2, 3]).ok()?;
    if !run_git(&workspace, &["add", "-A"])
        || !run_git(
            &workspace,
            &[
                "-c",
                "user.name=Spore Test",
                "-c",
                "user.email=spore@example.test",
                "commit",
                "-qm",
                "base",
            ],
        )
    {
        return None;
    }
    Some((root, workspace))
}

fn baseline_text() -> String {
    (1..=15).map(|line| format!("line {line}\n")).collect()
}

fn changed_text() -> String {
    (4..=15)
        .map(|line| format!("line {line}\n"))
        .chain((1..=12).map(|line| format!("new {line}\n")))
        .collect()
}

fn modify_tracked(workspace: &Path) {
    write(workspace.join("tracked.txt"), &changed_text());
}

fn display_workspace(workspace: &std::path::Path) -> String {
    let raw = workspace.to_str().unwrap();
    if let Ok(home) = std::env::var("HOME") {
        let home = home.trim_end_matches('/');
        if !home.is_empty() {
            if raw == home {
                return "~".into();
            }
            if let Some(rest) = raw.strip_prefix(home)
                && (rest.starts_with('/') || rest.starts_with('\\'))
            {
                return format!("~{rest}");
            }
        }
    }
    raw.into()
}

fn state_at(workspace: &Path) -> ClientState {
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({
        "isolation": {"backend": "bwrap", "filesystem": true},
        "mode": "act",
        "provider": "codex",
        "model": "gpt-5",
        "workspace": workspace,
        "session": "acorn-blue-coral-dawn-elm",
        "context_used": 15000,
        "context_limit": 128000,
        "context_percent": 11.71875,
        "cost_usd": 0.0123,
        "quota": {"remaining_percent": 25.0}
    });
    state.input_tokens = 970;
    state.output_tokens = 109;
    state.cache_read_tokens = 15000;
    state.cache_write_tokens = 2000;
    // Wait for the worker outside rendering, not on the production key path.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !state.refresh_footer_git() {
        assert!(Instant::now() < deadline, "footer worker did not finish");
        std::thread::yield_now();
    }
    state
}

#[test]
fn presets_have_stable_bounded_segment_lists() {
    assert_eq!(
        COMPACT_SEGMENTS,
        [
            Segment::Mode,
            Segment::Model,
            Segment::Quota,
            Segment::CacheHit,
            Segment::Ctx,
            Segment::Tokens,
            Segment::Rate,
            Segment::Cost,
        ]
    );
    assert_eq!(FULL_SEGMENTS, Segment::ALL);
    assert_eq!(MINIMAL_SEGMENTS, [Segment::Mode, Segment::Model]);
    assert_eq!(
        footer::active_segments(StatusPreset::Compact, &[]),
        COMPACT_SEGMENTS
    );
    assert_eq!(
        footer::active_segments(StatusPreset::Full, &[]),
        FULL_SEGMENTS
    );
    assert_eq!(
        footer::active_segments(StatusPreset::Minimal, &[]),
        MINIMAL_SEGMENTS
    );
    let custom = footer::active_segments(
        StatusPreset::Custom,
        &[
            Segment::CacheHit,
            Segment::Mode,
            Segment::Quota,
            Segment::Model,
            Segment::CacheHit,
        ],
    );
    assert_eq!(
        custom,
        vec![
            Segment::Mode,
            Segment::Model,
            Segment::Quota,
            Segment::CacheHit,
        ],
        "custom lists are deduplicated into canonical order"
    );
    assert_eq!(
        footer::active_segments(StatusPreset::Custom, &[]),
        MINIMAL_SEGMENTS,
        "an empty custom list keeps a minimal visible footer"
    );
    assert_eq!(
        footer::sanitize_segment_names(["context", "cache-hit", "cache", "mode", "bogus", "mode",]),
        vec![
            Segment::Mode,
            Segment::CacheHit,
            Segment::Ctx,
            Segment::Cache,
        ],
        "aliases canonicalize, duplicates collapse, unknowns are rejected"
    );
    for name in ["context", "cache-hit", "cachehit", "cache-read", "tps"] {
        assert!(
            Segment::parse(name).is_some(),
            "{name} is a documented alias"
        );
    }
    assert_eq!(Segment::parse("bogus"), None);
}

#[test]
fn full_preset_renders_all_segments_in_canonical_order() {
    let (_root, workspace) = git_repo();
    let mut state = state_at(&workspace);
    state.preferences.status_preset = StatusPreset::Full;
    let (state, now) = with_rate(state);
    let rows = footer::rows(&state, 500, now);
    assert!(rows[0].contains("(main)"), "{}", rows[0]);
    assert!(
        rows[0].contains(&display_workspace(&workspace)),
        "{}",
        rows[0]
    );
    let row = rows[1].clone();
    let ordered = [
        "codex/gpt-5",
        "quota 25%",
        "CH 83%",
        "ctx 15k/128k",
        "R15k W2k",
        "↑970/17k ↓109",
        "10.9 t/s",
        "$0.01",
    ];
    let mut cursor = 0;
    for field in ordered {
        let offset = row[cursor..]
            .find(field)
            .unwrap_or_else(|| panic!("{field} missing from {row}"));
        cursor += offset + field.len();
    }
    assert!(!row.contains("spore "), "{row}");
    assert!(!row.contains("session "), "{row}");
}
#[test]
fn minimal_and_custom_presets_hide_unselected_metrics() {
    let (_root, workspace) = git_repo();
    let mut state = state_at(&workspace);
    state.preferences.status_preset = StatusPreset::Minimal;
    let rows = footer::rows(&state, 200, Instant::now());
    let minimal = rows[1].clone();
    assert!(!minimal.contains("ACT"), "{minimal}");
    assert!(minimal.contains("codex/gpt-5"), "{minimal}");
    assert!(
        rows[2].contains("🔧 ACT"),
        "mode always lives on the status row: {}",
        rows[2]
    );
    assert!(rows[0].contains("(main)"), "{}", rows[0]);
    assert!(!minimal.contains("quota"), "{minimal}");
    assert!(!minimal.contains("CH "), "{minimal}");
    assert!(!minimal.contains("ctx"), "{minimal}");
    assert!(!minimal.contains('$'), "{minimal}");

    state.preferences.status_preset = StatusPreset::Custom;
    state.preferences.status_segments = vec![Segment::Model, Segment::Mode];
    let custom = footer::rows(&state, 200, Instant::now())[1].clone();
    assert!(!custom.contains("ACT"), "{custom}");
    assert!(custom.contains("codex/gpt-5"), "{custom}");
    assert!(!custom.contains("ctx"), "{custom}");
    assert!(!custom.contains("quota"), "{custom}");
    assert!(custom.starts_with("codex/gpt-5"), "{custom}");

    state.preferences.status_segments = vec![Segment::Mode];
    let no_model = footer::rows(&state, 200, Instant::now())[1].clone();
    assert!(!no_model.contains("codex"), "{no_model}");
    assert!(!no_model.contains("gpt-5"), "{no_model}");
}
#[test]
fn full_and_custom_status_rows_stay_bounded_at_narrow_widths() {
    let (_root, workspace) = git_repo();
    let mut state = state_at(&workspace);
    write(workspace.join("VERSION"), "9.8.7\n");
    for preset in [
        StatusPreset::Compact,
        StatusPreset::Full,
        StatusPreset::Minimal,
    ] {
        state.preferences.status_preset = preset;
        for width in [0, 1, 2, 5, 12, 20, 25, 40, 60, 80, 120, 200] {
            let rows = footer::rows(&state, width, Instant::now());
            assert!(!rows.is_empty());
            for row in rows {
                assert!(
                    row.width() <= width,
                    "{} at width {width}: {row}",
                    preset.as_str()
                );
            }
        }
    }
}

#[test]
fn git_status_reports_branch_detached_unborn_packed_refs_and_dirty() {
    let (_root, workspace) = git_repo();
    let mut tick = Instant::now();
    let mut status = |workspace: &Path| {
        tick += Duration::from_secs(1);
        footer::git_status_at(workspace, tick).unwrap()
    };
    let first = status(&workspace);
    assert_eq!(first.branch, "main");
    assert!(!first.detached);
    assert!(!first.unborn);
    assert!(!first.dirty);

    write(workspace.join("tracked.txt"), "changed\n");
    fs::write(workspace.join(".git/index"), b"index").unwrap();
    set_modified(
        &workspace.join(".git/index"),
        SystemTime::UNIX_EPOCH + Duration::from_secs(1),
    );
    let dirty = status(&workspace);
    assert!(dirty.dirty);
    assert_eq!(dirty.changes, 1);
    assert!(dirty.display().contains("git main* +1"));

    write(
        workspace.join(".git/HEAD"),
        "0123456789abcdef0123456789abcdef01234567\n",
    );
    let detached = status(&workspace);
    assert!(detached.detached);
    assert_eq!(detached.branch, "0123456");
    assert!(detached.display().contains("git 0123456"));

    write(workspace.join(".git/HEAD"), "ref: refs/heads/unborn\n");
    let unborn = status(&workspace);
    assert!(unborn.unborn);
    assert_eq!(unborn.branch, "unborn");
    assert!(unborn.display().contains("git unborn (unborn)"));

    write(workspace.join(".git/HEAD"), "ref: refs/heads/packed\n");
    fs::remove_file(workspace.join(".git/refs/heads/main")).ok();
    write(
        workspace.join(".git/packed-refs"),
        "# pack-refs with: peeled fully-peeled sorted\n0123456789abcdef0123456789abcdef01234567 refs/heads/packed\n",
    );
    let packed = status(&workspace);
    assert_eq!(packed.branch, "packed");
    assert!(!packed.unborn);
}

#[test]
fn status_row_shows_mode_adhd_and_sub_agents_with_deduplication() {
    let mut state = metrics_state();
    state.preferences.footer_details = false;
    let rows = footer::rows(&state, 120, Instant::now());
    assert_eq!(rows.len(), 2);
    assert!(rows[1].contains("🔧 ACT"), "{}", rows[1]);
    assert!(!rows[1].contains("ADHD"), "{}", rows[1]);
    assert!(rows[1].contains("🤖 Sub-agents: OFF"), "{}", rows[1]);

    state.snapshot["adhd"] = json!(true);
    state.snapshot["delegation"] = json!({"enabled": true});
    let rows = footer::rows(&state, 120, Instant::now());
    assert!(rows[1].contains("🔧 ACT"), "{}", rows[1]);
    assert!(rows[1].contains("⚡ ADHD ON"), "{}", rows[1]);
    assert!(rows[1].contains("🤖 Sub-agents: ON"), "{}", rows[1]);

    state.snapshot["delegation"] = json!({
        "enabled": true,
        "max_subagents": 2,
        "agents": [{"status": "running"}, {"status": "completed"}, {"status": "running"}]
    });
    let rows = footer::rows(&state, 120, Instant::now());
    assert!(rows[1].contains("🤖 Sub-agents: ON (2/2)"), "{}", rows[1]);

    // Mode now always lives on the status row, even when footer details are on.
    state.preferences.footer_details = true;
    let rows = footer::rows(&state, 120, Instant::now());
    assert_eq!(rows.len(), 3);
    assert!(!rows[1].contains("ACT"), "{}", rows[1]);
    assert!(rows[2].contains("🔧 ACT"), "{}", rows[2]);
    assert!(rows[2].contains("⚡ ADHD ON"), "{}", rows[2]);
    assert!(rows[2].contains("Sub-agents: ON (2/2)"), "{}", rows[2]);
}

#[test]
fn status_row_uses_wrench_mode_badge_and_question_mark_for_ask() {
    let mut state = metrics_state();
    state.snapshot["adhd"] = json!(true);
    let rows = footer::rows(&state, 120, Instant::now());
    let status = &rows[2];
    assert!(status.contains("🔧 ACT"), "{status}");
    assert!(status.contains("⚡ ADHD ON"), "{status}");
    assert!(status.contains("Sub-agents"), "{status}");
    assert!(!status.contains("⚙ ACT"), "{status}");
    assert_eq!(
        status,
        "🔧 ACT · ⚡ ADHD ON · 🤖 Sub-agents: OFF · 💼 Jobs (0/10) · ○ Services (0/5)"
    );

    state.snapshot["mode"] = json!("ask");
    let ask = footer::rows(&state, 120, Instant::now())[2].clone();
    assert!(ask.contains("❓ ASK"), "{ask}");
    assert!(!ask.contains("🔧"), "{ask}");

    let act_ascii = footer::rows_ascii(&metrics_state(), 120, Instant::now())[2].clone();
    assert!(act_ascii.contains("[ACT]"), "{act_ascii}");
    let ask_ascii = footer::rows_ascii(&state, 120, Instant::now())[2].clone();
    assert!(ask_ascii.contains("[ASK]"), "{ask_ascii}");
}

#[test]
fn session_identifier_follows_sub_agents() {
    let session = "acorn-blue-coral-dawn-elm";
    let mut state = metrics_state();
    state.snapshot["session"] = json!(session);

    let status = footer::rows(&state, 160, Instant::now())[2].clone();
    let sub_agents = status
        .find("🤖 Sub-agents: OFF")
        .unwrap_or_else(|| panic!("sub-agents badge missing from {status}"));
    let identifier = status
        .find(&format!("session {session}"))
        .unwrap_or_else(|| panic!("session badge missing from {status}"));
    assert!(sub_agents < identifier, "{status}");
    assert!(status.ends_with(&format!("session {session}")), "{status}");

    let ascii = footer::rows_ascii(&state, 160, Instant::now())[2].clone();
    let sub_agents = ascii
        .find("[SUB OFF]")
        .unwrap_or_else(|| panic!("ASCII sub-agents badge missing from {ascii}"));
    let identifier = ascii
        .find(&format!("[session {session}]"))
        .unwrap_or_else(|| panic!("ASCII session badge missing from {ascii}"));
    assert!(sub_agents < identifier, "{ascii}");
    assert!(ascii.ends_with(&format!("[session {session}]")), "{ascii}");
}

#[test]
fn status_row_counts_running_jobs_in_the_current_session() {
    let session = "acorn-blue-coral-dawn-elm";
    let mut state = metrics_state();
    state.snapshot["session"] = json!(session);
    let idle = footer::rows(&state, 160, Instant::now())
        .pop()
        .expect("status row");
    assert!(idle.contains("💼 Jobs (0/10)"), "{idle}");

    state.running_jobs = 3;
    let status = footer::rows(&state, 160, Instant::now())
        .pop()
        .expect("status row");
    let sub_agents = status
        .find("🤖 Sub-agents: OFF")
        .unwrap_or_else(|| panic!("sub-agents badge missing from {status}"));
    let jobs = status
        .find("💼 Jobs (3/10)")
        .unwrap_or_else(|| panic!("jobs badge missing from {status}"));
    let identifier = status
        .find(&format!("session {session}"))
        .unwrap_or_else(|| panic!("session badge missing from {status}"));
    assert!(sub_agents < jobs && jobs < identifier, "{status}");

    let ascii = footer::rows_ascii(&state, 160, Instant::now())
        .pop()
        .expect("ASCII status row");
    assert!(ascii.contains("[JOBS 3/10]"), "{ascii}");

    let mut widths = Vec::new();
    for count in 0..=10 {
        state.running_jobs = count;
        let row = footer::rows(&state, 160, Instant::now())
            .pop()
            .expect("status row");
        let start = row.find("💼 Jobs (").expect("jobs badge");
        let end = row[start..].find(')').expect("jobs badge end") + start + 1;
        widths.push(UnicodeWidthStr::width(&row[start..end]));
    }
    assert!(
        widths[..10].windows(2).all(|pair| pair[0] == pair[1]),
        "the label width must stay fixed from 0 through 9: {widths:?}"
    );
    assert_eq!(widths[10], widths[0] + 1, "10 adds one character");
}

#[test]
fn status_row_counts_running_services() {
    let mut state = metrics_state();
    state.running_services = 2;
    let status = footer::rows(&state, 160, Instant::now())
        .pop()
        .expect("status row");
    assert!(status.contains("Services (2/5)"), "{status}");

    state.running_services = 5;
    let ascii = footer::rows_ascii(&state, 160, Instant::now())
        .pop()
        .expect("ASCII status row");
    assert!(ascii.contains("[SERVICES 5/5]"), "{ascii}");

    state.running_services = 9;
    let capped = footer::rows(&state, 160, Instant::now())
        .pop()
        .expect("status row");
    assert!(capped.contains("Services (5/5)"), "{capped}");
}

#[test]
fn session_identifier_is_absent_when_missing_empty_or_all_control() {
    let mut state = metrics_state();
    let rows = footer::rows(&state, 160, Instant::now());
    assert!(!rows.join(" ").contains("session "), "{rows:?}");

    for session in ["", "   ", "\n\t", "\u{1b}\u{7}"] {
        state.snapshot["session"] = json!(session);
        let rows = footer::rows(&state, 160, Instant::now());
        assert!(
            !rows.join(" ").contains("session "),
            "session {session:?} must not render a badge: {rows:?}"
        );
    }
}

#[test]
fn session_identifier_drops_before_sub_agents_at_narrow_widths() {
    let mut state = metrics_state();
    state.snapshot["session"] = json!("acorn-blue-coral-dawn-elm");

    let narrow = footer::rows(&state, 50, Instant::now())[2].clone();
    assert!(narrow.contains("🤖 Sub-agents: OFF"), "{narrow}");
    assert!(!narrow.contains("session"), "{narrow}");

    let wide = footer::rows(&state, 160, Instant::now())[2].clone();
    assert!(wide.contains("session acorn-blue-coral-dawn-elm"), "{wide}");
}

#[test]
fn read_only_host_status_badge_replaces_act_and_ask() {
    let mut state = metrics_state();
    state.snapshot["read_only_host"] = json!(true);
    for mode in ["act", "ask"] {
        state.snapshot["mode"] = json!(mode);
        let status = footer::rows(&state, 160, Instant::now())[2].clone();
        assert!(status.contains("🔒 READ-ONLY"), "{mode}: {status}");
        assert!(!status.contains("ACT"), "{mode}: {status}");
        assert!(!status.contains("ASK"), "{mode}: {status}");
        assert!(
            !status.contains("🔧") && !status.contains("❓"),
            "{mode}: {status}"
        );
    }
    let ascii = footer::rows_ascii(&state, 160, Instant::now())[2].clone();
    assert!(ascii.contains("[READ-ONLY]"), "{ascii}");
    assert!(!ascii.contains("[ACT]"), "{ascii}");
    assert!(!ascii.contains("[ASK]"), "{ascii}");

    let theme = Theme::current(state.preferences.colors);
    let styled = footer::styled_rows(&state, 160, Instant::now());
    assert!(
        styled[2].spans.iter().any(|span| {
            span.content.contains("READ-ONLY") && span.style.fg == theme.style(Token::Warning).fg
        }),
        "read-only badge uses the warning style: {:?}",
        styled[2].spans
    );

    state.snapshot["read_only_host"] = json!(false);
    state.snapshot["mode"] = json!("act");
    let normal = footer::rows(&state, 160, Instant::now())[2].clone();
    assert!(!normal.contains("READ-ONLY"), "{normal}");
    assert!(normal.contains("🔧 ACT"), "{normal}");

    state
        .snapshot
        .as_object_mut()
        .unwrap()
        .remove("read_only_host");
    let absent = footer::rows(&state, 160, Instant::now())[2].clone();
    assert!(!absent.contains("READ-ONLY"), "{absent}");
    assert!(absent.contains("🔧 ACT"), "{absent}");
}

#[test]
fn approval_policy_badges_are_compact_and_absent_by_default() {
    let mut state = metrics_state();
    state.preferences.footer_details = false;
    let baseline = footer::rows_ascii(&state, 160, Instant::now())[1].clone();
    assert_eq!(baseline, "[ACT] | [SUB OFF] | [JOBS 0/10] | [SERVICES 0/5]");

    for (policy, expected) in [
        ("off", "[approval off]"),
        ("lax", "[approval lax]"),
        ("strict", "[approval strict]"),
    ] {
        state.snapshot["approval_policy"] = json!(policy);
        let row = footer::rows_ascii(&state, 160, Instant::now())[1].clone();
        assert!(row.contains(expected), "{policy}: {row}");
        assert!(row.starts_with("[ACT] | "), "{policy}: {row}");
        assert!(row.contains("[SUB OFF]"), "{policy}: {row}");
        assert!(
            row.ends_with(" | [JOBS 0/10] | [SERVICES 0/5]"),
            "{policy}: {row}"
        );
    }

    state.snapshot["approval_policy"] = json!("off");
    let off = footer::rows(&state, 160, Instant::now())[1].clone();
    assert!(off.contains("🔓 approval off"), "{off}");
    state.snapshot["approval_policy"] = json!("lax");
    let lax = footer::rows(&state, 160, Instant::now())[1].clone();
    assert!(lax.contains("🛡 approval lax"), "{lax}");
    state.snapshot["approval_policy"] = json!("strict");
    let strict = footer::rows(&state, 160, Instant::now())[1].clone();
    assert!(strict.contains("🛡 approval strict"), "{strict}");

    let theme = Theme::current(state.preferences.colors);
    for (policy, text, token) in [
        ("off", "approval off", Token::Warning),
        ("lax", "approval lax", Token::Emerald),
        ("strict", "approval strict", Token::Cyan),
    ] {
        state.snapshot["approval_policy"] = json!(policy);
        let styled = footer::styled_rows(&state, 160, Instant::now());
        assert!(
            styled[1].spans.iter().any(|span| {
                span.content.contains(text) && span.style.fg == theme.style(token).fg
            }),
            "{policy}: {:?}",
            styled[1].spans
        );
    }

    state.snapshot["approval_policy"] = json!("unknown");
    let unknown = footer::rows_ascii(&state, 160, Instant::now())[1].clone();
    assert_eq!(unknown, "[ACT] | [SUB OFF] | [JOBS 0/10] | [SERVICES 0/5]");
    state
        .snapshot
        .as_object_mut()
        .unwrap()
        .remove("approval_policy");
    let absent = footer::rows_ascii(&state, 160, Instant::now())[1].clone();
    assert_eq!(absent, "[ACT] | [SUB OFF] | [JOBS 0/10] | [SERVICES 0/5]");

    for permission in ["guarded", "strict", "permissive", "yolo"] {
        state.snapshot["permission_mode"] = json!(permission);
        let row = footer::rows(&state, 160, Instant::now())[1].clone();
        assert!(!row.contains(permission), "{permission}: {row}");
    }
    assert_eq!(
        footer::rows_ascii(&state, 160, Instant::now())[1],
        "[ACT] | [SUB OFF] | [JOBS 0/10] | [SERVICES 0/5]"
    );
}

#[test]
fn route_role_badges_primary_fallback_and_custom() {
    let mut state = metrics_state();
    state.snapshot["route_role"] = json!("primary");
    let row = footer::rows(&state, 160, Instant::now())[1].clone();
    assert!(row.contains("🧠 primary"), "{row}");
    assert!(row.contains("codex/gpt-5"), "{row}");

    state.snapshot["route_role"] = json!("fallback");
    let row = footer::rows(&state, 160, Instant::now())[1].clone();
    assert!(row.contains("⚡ fallback"), "{row}");

    state.snapshot["route_role"] = json!("custom");
    let row = footer::rows(&state, 160, Instant::now())[1].clone();
    assert!(
        !row.contains("primary") && !row.contains("fallback"),
        "{row}"
    );

    state.snapshot.as_object_mut().unwrap().remove("route_role");
    let row = footer::rows(&state, 160, Instant::now())[1].clone();
    assert!(
        !row.contains("primary") && !row.contains("fallback"),
        "{row}"
    );

    state.snapshot["route_role"] = json!("primary");
    let ascii = footer::rows_ascii(&state, 160, Instant::now())[1].clone();
    assert!(ascii.contains("[P] primary"), "{ascii}");
    state.snapshot["route_role"] = json!("fallback");
    let ascii = footer::rows_ascii(&state, 160, Instant::now())[1].clone();
    assert!(ascii.contains("[F] fallback"), "{ascii}");
}

#[test]
fn footer_data_rows_and_badge_colors_are_stable() {
    let mut state = metrics_state();
    state.snapshot["route_role"] = json!("primary");
    state.snapshot["adhd"] = json!(true);
    state.snapshot["delegation"] = json!({"enabled": true});
    assert_eq!(footer::data_rows(&state), 3);
    assert_eq!(footer::data_rows_at(&state, 24), 3);
    assert_eq!(footer::data_rows_at(&state, 23), 2);
    state.preferences.footer_details = false;
    assert_eq!(footer::data_rows(&state), 2);
    assert_eq!(footer::data_rows_at(&state, 23), 1);
    assert_eq!(footer::data_rows_at(&state, 24), 2);

    state.preferences.footer_details = true;
    let styled = footer::styled_rows(&state, 160, Instant::now());
    assert_eq!(styled.len(), 3);
    let theme = Theme::current(state.preferences.colors);
    let has = |line: &ratatui::text::Line, text: &str, token: Token| {
        line.spans
            .iter()
            .any(|span| span.content.contains(text) && span.style.fg == theme.style(token).fg)
    };
    assert!(has(&styled[1], "primary", Token::Emerald));
    assert!(has(&styled[2], "🔧 ACT", Token::Emerald));
    assert!(has(&styled[2], "ADHD ON", Token::Warning));
    assert!(has(&styled[2], "Sub-agents: ON", Token::Emerald));
}

#[test]
fn status_and_route_badges_degrade_safely_at_narrow_widths() {
    let mut state = metrics_state();
    state.snapshot["route_role"] = json!("fallback");
    state.snapshot["adhd"] = json!(true);
    state.snapshot["delegation"] = json!({"enabled": true});
    for width in [0, 10, 20, 30, 40, 60, 80, 100] {
        for row in footer::rows(&state, width, Instant::now()) {
            assert!(row.width() <= width, "width {width}: {row:?}");
        }
        for row in footer::rows_ascii(&state, width, Instant::now()) {
            assert!(row.width() <= width, "ascii width {width}: {row:?}");
        }
    }
    let narrow = footer::rows(&state, 20, Instant::now())[2].clone();
    assert!(!narrow.contains("Sub-agents"), "{narrow}");
}

#[test]
fn context_field_shows_the_effective_compaction_limit() {
    let (mut state, now) = with_rate(metrics_state());
    state.snapshot["compact_limit"] = json!(102_000);
    let rows = footer::rows(&state, 200, now);
    let row = &rows[1];
    assert!(row.contains("ctx 15k/128k (102k) [█░░░░░░░] 12%"), "{row}");
    state.snapshot["compact_limit"] = json!(1_000_000);
    let rows = footer::rows(&state, 200, now);
    assert!(rows[1].contains("ctx 15k/128k (1M)"), "{}", rows[1]);
}

fn quota_span(state: &ClientState, percent: u8) -> Option<(String, Option<ratatui::style::Color>)> {
    let lines = footer::styled_rows(state, 400, Instant::now());
    let needle = format!("quota {percent}%");
    lines[1]
        .spans
        .iter()
        .find(|span| span.content.as_ref() == needle)
        .map(|span| (span.content.to_string(), span.style.fg))
}

#[test]
fn snapshot_quota_color_tracks_the_remaining_percentage() {
    let mut state = metrics_state();
    state.preferences.status_preset = StatusPreset::Full;
    let theme = Theme::current(state.preferences.colors);
    for (percent, token) in [
        (25, Token::Emerald),
        (20, Token::Warning),
        (5, Token::Error),
    ] {
        state.snapshot["quota"]["remaining_percent"] = json!(percent);
        let (text, color) = quota_span(&state, percent).unwrap();
        assert_eq!(text, format!("quota {percent}%"));
        if theme.mode != ColorMode::None {
            assert_eq!(color, Some(theme.color(token)), "{percent}%");
        }
    }
}

#[test]
fn live_quota_color_uses_the_lowest_remaining_window() {
    let mut state = metrics_state();
    state.quota = Some(spore_tui::usage_panel::ActiveQuota {
        error: None,
        provider: "codex".into(),
        account_id: "codex-main".into(),
        quota: spore_protocol::AccountQuota {
            five_hour: Some(spore_protocol::QuotaWindow {
                remaining_percent: 4,
                resets_at: 0,
            }),
            weekly: Some(spore_protocol::QuotaWindow {
                remaining_percent: 18,
                resets_at: 0,
            }),
            monthly: None,
        },
    });
    let theme = Theme::current(state.preferences.colors);
    let field = "5h 4% · 7d 18%";
    let grouped = footer::styled_rows(&state, 400, Instant::now());
    let spans = &grouped[1].spans;
    let span = spans
        .iter()
        .find(|span| span.content.as_ref() == field)
        .unwrap_or_else(|| panic!("quota span missing from {spans:?}"));
    if theme.mode != ColorMode::None {
        assert_eq!(span.style.fg, Some(theme.color(Token::Error)));
    }

    state.preferences.status_preset = StatusPreset::Custom;
    state.preferences.status_segments = vec![Segment::Mode, Segment::Quota];
    let right_rows = footer::styled_rows(&state, 400, Instant::now());
    let right = &right_rows[1].spans;
    let span = right
        .iter()
        .find(|span| span.content.as_ref() == field)
        .unwrap_or_else(|| panic!("quota span missing from {right:?}"));
    if theme.mode != ColorMode::None {
        assert_eq!(span.style.fg, Some(theme.color(Token::Error)));
    }
}

#[test]
fn live_quota_windows_sit_next_to_the_route() {
    let mut state = metrics_state();
    state.quota = Some(spore_tui::usage_panel::ActiveQuota {
        error: None,
        provider: "codex".into(),
        account_id: "codex-main".into(),
        quota: spore_protocol::AccountQuota {
            five_hour: Some(spore_protocol::QuotaWindow {
                remaining_percent: 66,
                resets_at: 0,
            }),
            weekly: Some(spore_protocol::QuotaWindow {
                remaining_percent: 40,
                resets_at: 0,
            }),
            monthly: None,
        },
    });
    let now = Instant::now();
    let row = footer::rows(&state, 200, now)[1].clone();
    assert!(row.starts_with("codex/gpt-5 · 5h 66% · 7d 40%"), "{row}");
    assert!(
        !row.contains("quota 25%"),
        "live windows replace the single summary: {row}"
    );

    // Another route must not borrow the stored windows.
    state.snapshot["provider"] = json!("anthropic");
    let other = footer::rows(&state, 200, now)[1].clone();
    assert!(other.starts_with("anthropic/gpt-5 · quota 25%"), "{other}");

    // One window is enough.
    state.snapshot["provider"] = json!("codex");
    if let Some(live) = state.quota.as_mut() {
        live.quota.five_hour = None;
    }
    let weekly = footer::rows(&state, 200, now)[1].clone();
    assert!(weekly.contains("· 7d 40%"), "{weekly}");
    assert!(!weekly.contains("5h "), "{weekly}");

    // Without a model group the windows fall back to the right-hand row.
    state.preferences.status_preset = StatusPreset::Custom;
    state.preferences.status_segments = vec![Segment::Mode, Segment::Quota];
    let right = footer::rows(&state, 200, now)[1].clone();
    assert!(right.contains("7d 40%"), "{right}");
    assert!(!right.contains("codex/gpt-5"), "{right}");
}

#[test]
fn quota_windows_keep_last_known_values_past_their_reset() {
    let mut state = metrics_state();
    state.quota = Some(spore_tui::usage_panel::ActiveQuota {
        error: None,
        provider: "codex".into(),
        account_id: "codex-main".into(),
        quota: spore_protocol::AccountQuota {
            // A reset does not erase the last known percentage.
            five_hour: Some(spore_protocol::QuotaWindow {
                remaining_percent: 0,
                resets_at: 1,
            }),
            weekly: Some(spore_protocol::QuotaWindow {
                remaining_percent: 40,
                resets_at: u64::MAX,
            }),
            monthly: None,
        },
    });
    let now = Instant::now();
    let row = footer::rows(&state, 200, now)[1].clone();
    assert!(row.contains("5h 0%"), "{row}");
    assert!(row.contains("7d 40%"), "{row}");

    // Keep both windows even when both reset times have passed.
    if let Some(live) = state.quota.as_mut() {
        live.quota.weekly = Some(spore_protocol::QuotaWindow {
            remaining_percent: 40,
            resets_at: 1,
        });
    }
    let stale = footer::rows(&state, 200, now)[1].clone();
    assert!(!stale.contains("quota 25%"), "{stale}");
    assert!(stale.contains("5h 0% · 7d 40%"), "{stale}");
}

#[test]
fn quota_hides_when_selection_moved_to_another_account() {
    let mut state = metrics_state();
    state.snapshot["account"] = json!("codex-main");
    state.quota = Some(spore_tui::usage_panel::ActiveQuota {
        error: None,
        provider: "codex".into(),
        account_id: "codex-main".into(),
        quota: spore_protocol::AccountQuota {
            five_hour: Some(spore_protocol::QuotaWindow {
                remaining_percent: 66,
                resets_at: 0,
            }),
            weekly: None,
            monthly: None,
        },
    });
    let now = Instant::now();
    let row = footer::rows(&state, 200, now)[1].clone();
    assert!(row.contains("5h 66%"), "{row}");
    // Selection yielded to a sibling account of the same provider without any
    // account command, so the cached windows no longer describe the next request.
    state.snapshot["account"] = json!("codex-backup");
    let moved = footer::rows(&state, 200, now)[1].clone();
    assert!(!moved.contains("5h 66%"), "{moved}");
    assert!(!moved.contains("7d "), "{moved}");
}

fn usage(sequence: u64, input: u64, read: u64) -> spore_protocol::Event {
    spore_protocol::Event {
        sequence,
        turn_id: Some("main".into()),
        kind: spore_protocol::EventKind::Usage {
            input_tokens: input,
            output_tokens: 1,
            cache_read_tokens: read,
            cache_write_tokens: 0,
        },
    }
}

fn ch_row(state: &ClientState) -> String {
    footer::rows(state, 400, Instant::now())[1].clone()
}

#[test]
fn cache_hit_restarts_when_the_model_changes_and_updates_on_new_usage() {
    let mut state = metrics_state();
    state.preferences.status_preset = StatusPreset::Full;
    state.track_cache_route();
    assert!(ch_row(&state).contains("CH 83%"));
    state.snapshot["model"] = json!("gpt-6");
    state.track_cache_route();
    let reset = ch_row(&state);
    assert!(reset.contains("CH -%"), "{reset}");
    state.apply(usage(1, 100, 0)).unwrap();
    assert!(ch_row(&state).contains("CH -%"), "no cache data yet");
    state.apply(usage(2, 10, 90)).unwrap();
    let updated = ch_row(&state);
    assert!(
        updated.contains("CH 45%"),
        "(90) / (100 + 100) rounds to 45%: {updated}"
    );
    // A second model change restarts the rate again.
    state.snapshot["provider"] = json!("claude");
    state.track_cache_route();
    assert!(ch_row(&state).contains("CH -%"));
}

#[test]
fn cache_hit_color_follows_the_thresholds() {
    for (percent, token) in [
        (None, Token::Muted),
        (Some(0), Token::Error),
        (Some(70), Token::Error),
        (Some(71), Token::Warning),
        (Some(90), Token::Warning),
        (Some(91), Token::Emerald),
        (Some(100), Token::Emerald),
    ] {
        assert_eq!(footer::cache_hit_token(percent), token, "{percent:?}");
    }
    let mut state = metrics_state();
    let theme = Theme::current(state.preferences.colors);
    state.preferences.status_preset = StatusPreset::Full;
    state.cache_read_tokens = 95;
    state.cache_write_tokens = 0;
    state.input_tokens = 5;
    let line = &footer::styled_rows(&state, 400, Instant::now())[1];
    let span = line
        .spans
        .iter()
        .find(|span| span.content.contains("CH 95%"))
        .unwrap();
    assert_eq!(span.style.fg, theme.style(Token::Emerald).fg);
    assert_eq!(span.content.as_ref(), "CH 95%");
}

#[test]
fn footer_names_an_unavailable_quota_instead_of_hiding_it() {
    let mut state = metrics_state();
    state.quota = Some(spore_tui::usage_panel::ActiveQuota {
        error: Some("rate limited".into()),
        provider: "codex".into(),
        account_id: "codex-main".into(),
        quota: spore_protocol::AccountQuota::default(),
    });
    let rows = footer::rows(&state, 200, Instant::now());
    assert!(
        rows.iter()
            .any(|row| row.contains("quota unavailable: rate limited")),
        "{rows:?}"
    );
}

#[test]
fn a_yolo_session_shows_the_yolo_badge() {
    let mut state = metrics_state();
    state.snapshot["yolo"] = json!(true);
    let rows = footer::rows(&state, 120, Instant::now());
    assert!(rows[2].contains("🔥 YOLO"), "{}", rows[2]);
    let ascii = footer::rows_ascii(&state, 120, Instant::now());
    assert!(ascii[2].contains("[YOLO]"), "{}", ascii[2]);
    state.snapshot["yolo"] = json!(false);
    let normal = footer::rows(&state, 120, Instant::now());
    assert!(
        normal[2].contains("🔧 ACT") || normal[2].contains("❓ ASK"),
        "E9: the mode badge returns: {}",
        normal[2]
    );
}

#[test]
fn a_running_service_shows_a_moving_glyph() {
    let mut state = metrics_state();
    state.running_services = 1;
    let start = spore_tui::spinner::origin();
    let first = footer::rows(&state, 160, start).pop().expect("status row");
    assert!(
        spore_tui::spinner::GLYPHS
            .iter()
            .any(|glyph| first.contains(*glyph)),
        "{first}"
    );
    assert!(first.contains("Services (1/5)"), "{first}");
    // E4: a redraw at the same clock value shows the same frame.
    let again = footer::rows(&state, 160, start).pop().expect("status row");
    assert_eq!(first, again);
    let next = footer::rows(&state, 160, start + spore_tui::spinner::PHASE)
        .pop()
        .expect("status row");
    assert_ne!(first, next, "the glyph advanced with the clock");
    // E1: the last stop freezes the column at the static mark.
    state.running_services = 0;
    let stopped = footer::rows(&state, 160, start).pop().expect("status row");
    assert!(
        !spore_tui::spinner::GLYPHS
            .iter()
            .any(|glyph| stopped.contains(*glyph)),
        "{stopped}"
    );
    assert!(
        stopped.contains(&format!("{} Services (0/5)", spore_tui::spinner::STOPPED)),
        "{stopped}"
    );
}

#[test]
fn a_narrow_footer_keeps_the_service_count_without_the_glyph() {
    let mut state = metrics_state();
    state.running_services = 1;
    let now = spore_tui::spinner::origin();
    let mut counted = Vec::new();
    let mut with_glyph = Vec::new();
    for width in 20..=160 {
        let row = footer::rows(&state, width, now).pop().expect("status row");
        if !row.contains("Services (1/5)") {
            continue;
        }
        let glyph = spore_tui::spinner::GLYPHS
            .iter()
            .any(|glyph| row.contains(&format!("{glyph} Services")));
        if glyph {
            with_glyph.push(width);
        } else {
            counted.push(width);
        }
    }
    assert!(
        !counted.is_empty(),
        "some width keeps the count and drops the glyph"
    );
    assert!(
        !with_glyph.is_empty(),
        "a wide row shows the glyph above the count"
    );
    assert!(
        counted
            .iter()
            .all(|width| with_glyph.iter().all(|wide| width < wide)),
        "the glyph drops before the count: counted={counted:?} with_glyph={with_glyph:?}"
    );
    let ascii = footer::rows_ascii(&state, 60, now)
        .pop()
        .expect("status row");
    assert!(ascii.contains("[SERVICES 1/5]"), "{ascii}");
}

#[test]
fn an_idle_footer_waits_and_a_tool_end_reads_git_again_soon() {
    let workspace = tempfile::tempdir().unwrap();
    let mut state = state_at(workspace.path());
    let wait = |state: &ClientState| {
        state
            .footer_git_deadline()
            .expect("a footer deadline")
            .saturating_duration_since(Instant::now())
    };
    assert!(wait(&state) > Duration::from_secs(30));
    state
        .apply(spore_protocol::Event {
            turn_id: None,
            sequence: 1,
            kind: spore_protocol::EventKind::ToolFinished {
                id: "tool".into(),
                is_error: false,
                output: String::new(),
            },
        })
        .unwrap();
    assert!(wait(&state) <= Duration::from_millis(750));
}
