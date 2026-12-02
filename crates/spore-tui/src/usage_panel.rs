//! All-account usage dashboard.
//!
//! Rows are derived only from sanitized [`UsageAccount`] metadata: no
//! endpoints, keys, tokens, or full account identifiers are retained. The
//! dashboard is drawn as a modal overlay over the conversation by the shared
//! picker path, so arrow/Page/Home/End/Esc and mouse-wheel routing stay in one
//! place.
use crate::{
    commands::Picker,
    components::ellipsize,
    sanitize,
    theme::{Theme, Token},
};
use ratatui::{Frame, text::Line, widgets::Paragraph};
use spore_protocol::{
    AccountKind, AccountQuota, AccountStatus, AccountSummary, LocalUsage, QuotaWindow, UsageAccount,
};

/// Longest row set retained from one response.
const MAX_ROWS: usize = 1024;
const RESET_HEADER: &str = "Reset";
const STATUS_HEADER: &str = "Status";
const EXPIRES_HEADER: &str = "Expires";
const DETAIL_INDENT: &str = "  ";

/// One sanitized dashboard row. The account id is deliberately absent; only
/// the display label or a short suffix survives parsing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageRow {
    pub provider: String,
    pub account: String,
    pub kind: AccountKind,
    pub active: bool,
    pub status: AccountStatus,
    pub cooldown_until: u64,
    pub expires_at: Option<u64>,
    pub last_used_at: Option<u64>,
    pub quota: spore_protocol::AccountQuota,
    pub quota_error: Option<String>,
    pub local: LocalUsage,
}

impl UsageRow {
    fn from_account(account: &UsageAccount) -> Self {
        Self {
            provider: safe_field(&account.provider, 64),
            account: usage_account_label(account),
            kind: account.kind,
            active: account.active,
            status: account.status,
            cooldown_until: account.cooldown_until,
            expires_at: account.expires_at,
            last_used_at: account.last_used_at,
            quota: account.quota,
            quota_error: account.quota_error.clone(),
            local: account.local,
        }
    }

    /// Soonest provider window reset, falling back to the cooldown deadline.
    /// Zero means the window/deadline is unknown and is ignored.
    pub fn reset_deadline(&self) -> u64 {
        [self.quota.five_hour, self.quota.weekly, self.quota.monthly]
            .into_iter()
            .flatten()
            .map(|window| window.resets_at)
            .filter(|resets_at| *resets_at > 0)
            .min()
            .unwrap_or(self.cooldown_until)
    }
}

/// Dashboard state carried by the usage picker. Selection lives on the picker
/// so the existing key and mouse routes work unchanged.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsagePanel {
    pub rows: Vec<UsageRow>,
    /// Row index whose local details are expanded. At most one row is open.
    pub expanded: Option<usize>,
}

impl UsagePanel {
    /// Build copes with malformed display strings but never invents metrics.
    pub fn from_accounts(accounts: &[UsageAccount]) -> Self {
        let mut rows: Vec<_> = accounts
            .iter()
            .take(MAX_ROWS)
            .map(UsageRow::from_account)
            .collect();
        // Stable provider grouping with the active account first. Errors and
        // quota warnings sort before healthy accounts inside a provider.
        rows.sort_by(|left, right| {
            left.provider
                .cmp(&right.provider)
                .then_with(|| right.active.cmp(&left.active))
                .then_with(|| status_rank(left.status).cmp(&status_rank(right.status)))
                .then_with(|| {
                    left.account
                        .to_lowercase()
                        .cmp(&right.account.to_lowercase())
                })
                .then_with(|| left.account.cmp(&right.account))
        });
        Self {
            rows,
            expanded: None,
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Toggle one row, replacing any other expanded row. Returns true when the
    /// requested row is now expanded.
    pub fn toggle_expanded(&mut self, index: usize) -> bool {
        if index >= self.rows.len() {
            self.expanded = None;
            return false;
        }
        if self.expanded == Some(index) {
            self.expanded = None;
            false
        } else {
            self.expanded = Some(index);
            true
        }
    }
}

fn status_rank(status: AccountStatus) -> u8 {
    match status {
        AccountStatus::Error => 0,
        AccountStatus::Quota => 1,
        AccountStatus::Ok => 2,
    }
}

fn safe_field(text: &str, limit: usize) -> String {
    let text: String = sanitize(text)
        .chars()
        .filter(|character| !character.is_control())
        .take(limit)
        .collect();
    let text = text.trim();
    if text.is_empty() {
        "unknown".into()
    } else {
        text.to_owned()
    }
}

fn display_label(label: Option<&str>, account_id: &str) -> String {
    if let Some(raw) = label {
        // Labels are display strings, not addresses: drop every control
        // character (including newlines) so one account can never break the
        // row grid, then fall back to the short suffix when nothing remains.
        let label: String = sanitize(raw)
            .chars()
            .filter(|character| !character.is_control())
            .take(80)
            .collect();
        let label = label.trim();
        if !label.is_empty() {
            return label.to_owned();
        }
    }
    let suffix: String = account_id
        .chars()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("account …{suffix}")
}

/// Display label for an account. Labels are non-secret by contract; when one
/// is absent only a short account-id suffix is shown, never the full identity.
pub fn account_label(account: &AccountSummary) -> String {
    display_label(account.label.as_deref(), &account.account_id)
}

/// Dashboard label for [`UsageAccount`], with the same short-suffix fallback.
pub fn usage_account_label(account: &UsageAccount) -> String {
    display_label(account.label.as_deref(), &account.account_id)
}

/// Quota windows of the active account, kept for the status line.
///
/// Usage is refreshed periodically and on demand. Provider and account identity
/// travel with the windows so another account cannot inherit cached values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveQuota {
    pub provider: String,
    pub account_id: String,
    pub quota: AccountQuota,
    /// Why this provider returned no windows, when known.
    pub error: Option<String>,
}

impl ActiveQuota {
    /// Active account of `provider`, when the fetch reported a window. A known
    /// `account_id` (the account the host says it would use) wins over the usage
    /// row's own active flag, because selection can yield to a sibling between
    /// fetches. Missing windows are not errors, but an empty quota adds nothing.
    pub fn from_accounts(
        accounts: &[UsageAccount],
        provider: &str,
        account_id: Option<&str>,
    ) -> Option<Self> {
        if provider.is_empty() {
            return None;
        }
        let account = match account_id {
            Some(id) => accounts
                .iter()
                .find(|account| account.provider == provider && account.account_id == id)?,
            None => accounts
                .iter()
                .find(|account| account.provider == provider && account.active)?,
        };
        let quota = account.quota;
        let has_windows = [quota.five_hour, quota.weekly, quota.monthly]
            .into_iter()
            .any(|window| window.is_some());
        if !has_windows && account.quota_error.is_none() {
            return None;
        }
        Some(Self {
            provider: provider.to_owned(),
            account_id: account.account_id.clone(),
            quota,
            error: account.quota_error.clone(),
        })
    }
}

impl crate::ClientState {
    /// Account the host says the next request would use, when the snapshot
    /// reports one. Selection can yield to a sibling, so this can change without
    /// any account command.
    pub fn active_account(&self) -> Option<&str> {
        self.snapshot["account"]
            .as_str()
            .filter(|id| !id.is_empty())
    }

    /// Keep the active account's last known windows, including when a provider
    /// returns account metadata but cannot fetch quota. Never borrow another
    /// account's cached values.
    pub fn remember_quota(&mut self, accounts: &[UsageAccount]) {
        let provider = self.snapshot["provider"].as_str().unwrap_or_default();
        let active = self.active_account().map(str::to_owned);
        let mut next = ActiveQuota::from_accounts(accounts, provider, active.as_deref());
        let resolved = next
            .as_ref()
            .map(|quota| quota.account_id.clone())
            .or_else(|| {
                accounts
                    .iter()
                    .find(|account| match active.as_deref() {
                        Some(id) => account.provider == provider && account.account_id == id,
                        None => account.provider == provider && account.active,
                    })
                    .map(|account| account.account_id.clone())
            });
        if let Some(previous) = self.quota.as_ref()
            && previous.provider == provider
            && resolved.as_deref() == Some(previous.account_id.as_str())
        {
            if let Some(next) = next.as_mut() {
                next.quota.five_hour = next.quota.five_hour.or(previous.quota.five_hour);
                next.quota.weekly = next.quota.weekly.or(previous.quota.weekly);
                next.quota.monthly = next.quota.monthly.or(previous.quota.monthly);
            } else {
                next = Some(previous.clone());
            }
        }
        self.quota = next;
    }
}

/// Percentage column. Missing quota is explicit rather than zero.
pub fn format_quota(remaining_percent: Option<u8>) -> String {
    remaining_percent
        .map(|percent| format!("{percent}%"))
        .unwrap_or_else(|| "-".into())
}

/// Cooldown semantics: zero is unknown, a past/equal deadline is ready, and a
/// future deadline is a compact countdown.
pub fn format_reset(cooldown_until: u64, now: u64) -> String {
    if cooldown_until == 0 {
        return "unknown".into();
    }
    if cooldown_until <= now {
        return "ready".into();
    }
    format!("in {}", duration(cooldown_until.saturating_sub(now)))
}

/// Age of the last request, for example `3h ago`. Zero or missing is `never`.
pub fn format_last_used(last_used_at: Option<u64>, now: u64) -> String {
    match last_used_at {
        None | Some(0) => "never".into(),
        Some(at) if now.saturating_sub(at) < 60 => "just now".into(),
        Some(at) => {
            let seconds = now.saturating_sub(at);
            if seconds >= 86_400 {
                format!("{} days ago", seconds / 86_400)
            } else if seconds >= 3_600 {
                format!("{} hours ago", seconds / 3_600)
            } else {
                format!("{} minutes ago", seconds / 60)
            }
        }
    }
}

/// Token expiry column. `None` stays unavailable; past values are expired.
pub fn format_expiry(expires_at: Option<u64>, now: u64) -> String {
    match expires_at {
        None => "—".into(),
        Some(expires_at) if expires_at <= now => "expired".into(),
        Some(expires_at) => format!("in {}", duration(expires_at.saturating_sub(now))),
    }
}

fn duration(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3_600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        let hours = seconds / 3_600;
        let minutes = (seconds % 3_600) / 60;
        if minutes == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {minutes}m")
        }
    } else {
        let days = seconds / 86_400;
        let hours = (seconds % 86_400) / 3_600;
        if hours == 0 {
            format!("{days}d")
        } else {
            format!("{days}d {hours}h")
        }
    }
}

/// Exact values below one thousand and compact one-decimal k/M above. This is
/// a display conversion only; the stored counters stay exact.
pub fn compact_tokens(tokens: u64) -> String {
    if tokens < 1_000 {
        tokens.to_string()
    } else if tokens < 1_000_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    }
}

fn window_reset(label: &str, window: Option<QuotaWindow>, now: u64) -> String {
    match window {
        None => format!("{label} -"),
        Some(window) if window.resets_at == 0 => format!("{label} unknown"),
        Some(window) if window.resets_at <= now => format!("{label} ready"),
        Some(window) => format!(
            "{label} resets in {}",
            duration(window.resets_at.saturating_sub(now))
        ),
    }
}

fn stats_line(label: &str, stats: spore_protocol::UsageStats) -> String {
    format!(
        "{label}: {} interactions · input {} · output {}",
        stats.interactions,
        compact_tokens(stats.input_tokens),
        compact_tokens(stats.output_tokens)
    )
}

/// Three indented detail lines for an expanded row. Lines are clipped to the
/// available cell width so a narrow terminal cannot overlap the footer.
pub fn detail_lines(row: &UsageRow, width: usize, now: u64, ascii: bool) -> Vec<String> {
    let width = width.max(1);
    let resets = [
        window_reset("5h", row.quota.five_hour, now),
        window_reset("7d", row.quota.weekly, now),
        window_reset("30d", row.quota.monthly, now),
    ]
    .join(" · ");
    let resets = format!(
        "last used {} · {resets}",
        format_last_used(row.last_used_at, now)
    );
    let resets = match &row.quota_error {
        Some(reason) => format!("quota unavailable: {reason} · {resets}"),
        None => resets,
    };
    [
        resets,
        stats_line("7d", row.local.seven_days),
        stats_line("30d", row.local.thirty_days),
    ]
    .into_iter()
    .map(|line| ellipsize(&format!("{DETAIL_INDENT}{line}"), width, ascii))
    .collect()
}

fn kind_label(kind: AccountKind) -> &'static str {
    match kind {
        AccountKind::OAuth => "OAuth",
        AccountKind::ApiKey => "API key",
    }
}

fn status_label(status: AccountStatus, quota_unavailable: bool) -> &'static str {
    if quota_unavailable {
        return "unavail";
    }
    match status {
        AccountStatus::Ok => "ok",
        AccountStatus::Quota => "quota",
        AccountStatus::Error => "error",
    }
}

fn status_token(status: AccountStatus) -> Token {
    match status {
        AccountStatus::Ok => Token::Emerald,
        AccountStatus::Quota => Token::Warning,
        AccountStatus::Error => Token::Error,
    }
}

#[derive(Clone, Copy)]
struct Columns {
    provider: Option<usize>,
    account: usize,
    kind: Option<usize>,
    five_hour: usize,
    weekly: usize,
    monthly: usize,
    reset: Option<usize>,
    status: Option<usize>,
    expires: Option<usize>,
}

impl Columns {
    /// Column widths for the modal interior. Expiry, status, reset, and type
    /// are dropped right-to-left as space shrinks. The three quota columns are
    /// retained longest; the final row/header ellipsis keeps sub-minimum
    /// terminals safe.
    fn new(width: usize) -> Self {
        let width = width.max(1);
        let (provider, kind, reset, status, expires, quota) = if width >= 88 {
            (Some(12), Some(7), Some(10), Some(7), Some(9), 5)
        } else if width >= 72 {
            (Some(12), Some(7), Some(10), Some(7), None, 5)
        } else if width >= 56 {
            (Some(10), Some(7), Some(10), None, None, 4)
        } else if width >= 46 {
            (None, Some(5), Some(8), None, None, 4)
        } else if width >= 30 {
            (None, Some(5), None, None, None, 4)
        } else {
            (None, None, None, None, None, 4)
        };
        let count = 1
            + usize::from(provider.is_some())
            + usize::from(kind.is_some())
            + 3
            + usize::from(reset.is_some())
            + usize::from(status.is_some())
            + usize::from(expires.is_some());
        // `compose` puts one space before every cell, including the first.
        let gaps = count;
        let fixed = 2
            + provider.unwrap_or(0)
            + kind.unwrap_or(0)
            + quota * 3
            + reset.unwrap_or(0)
            + status.unwrap_or(0)
            + expires.unwrap_or(0)
            + gaps;
        let account = width.saturating_sub(fixed).clamp(4, 28);
        Self {
            provider,
            account,
            kind,
            five_hour: quota,
            weekly: quota,
            monthly: quota,
            reset,
            status,
            expires,
        }
    }
}

fn header(cols: Columns, ascii: bool) -> String {
    let mut cells = Vec::new();
    if let Some(width) = cols.provider {
        cells.push(("Provider".to_string(), width));
    }
    cells.push(("Account".to_string(), cols.account));
    if let Some(width) = cols.kind {
        cells.push(("Type".to_string(), width));
    }
    cells.push(("5h".to_string(), cols.five_hour));
    cells.push(("7d".to_string(), cols.weekly));
    cells.push(("30d".to_string(), cols.monthly));
    if let Some(width) = cols.reset {
        cells.push((RESET_HEADER.to_string(), width));
    }
    if let Some(width) = cols.status {
        cells.push((STATUS_HEADER.to_string(), width));
    }
    if let Some(width) = cols.expires {
        cells.push((EXPIRES_HEADER.to_string(), width));
    }
    compose("  ", &cells, ascii)
}

fn compose(prefix: &str, cells: &[(String, usize)], ascii: bool) -> String {
    let mut text = prefix.to_string();
    for (cell, width) in cells {
        let width = *width;
        text.push(' ');
        let cell = ellipsize(cell, width, ascii);
        text.push_str(&format!("{cell:<width$}"));
    }
    text
}

/// One rendered row. Kept public so formatting is testable without a terminal.
pub fn row_line(row: &UsageRow, width: usize, selected: bool, now: u64, ascii: bool) -> String {
    let width = width.max(1);
    let cols = Columns::new(width);
    let selection = if selected {
        if ascii { ">" } else { "▸" }
    } else {
        " "
    };
    let active = if row.active {
        if ascii { "*" } else { "✓" }
    } else {
        " "
    };
    let mut cells = Vec::new();
    if let Some(width) = cols.provider {
        cells.push((row.provider.clone(), width));
    }
    cells.push((row.account.clone(), cols.account));
    if let Some(width) = cols.kind {
        cells.push((kind_label(row.kind).to_string(), width));
    }
    cells.push((
        format_quota(row.quota.five_hour.map(|window| window.remaining_percent)),
        cols.five_hour,
    ));
    cells.push((
        format_quota(row.quota.weekly.map(|window| window.remaining_percent)),
        cols.weekly,
    ));
    cells.push((
        format_quota(row.quota.monthly.map(|window| window.remaining_percent)),
        cols.monthly,
    ));
    if let Some(width) = cols.reset {
        cells.push((format_reset(row.reset_deadline(), now), width));
    }
    if let Some(width) = cols.status {
        cells.push((
            status_label(row.status, row.quota_error.is_some()).to_string(),
            width,
        ));
    }
    if let Some(width) = cols.expires {
        cells.push((format_expiry(row.expires_at, now), width));
    }
    let text = compose(&format!("{selection}{active}"), &cells, ascii);
    ellipsize(&text, width, ascii)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Draw the centered dashboard. The conversation remains visible outside the
/// panel because only the modal rectangle is cleared.
pub fn draw(frame: &mut Frame, picker: &Picker, theme: Theme) {
    draw_at(frame, picker, theme, unix_now());
}

fn draw_at(frame: &mut Frame, picker: &Picker, theme: Theme, now: u64) {
    let Some(panel) = picker.usage.as_ref() else {
        return;
    };
    let rect = crate::theme::panel_below(frame.area(), 16, crate::theme::MODAL_RESERVED_TOP);
    let inner = crate::components::panel(frame, rect, "Usage", theme, Token::Cyan);
    draw_panel_at(frame, panel, picker.selected, theme, inner, now, true);
}

pub(crate) fn draw_embedded(
    frame: &mut Frame,
    panel: &UsagePanel,
    selected: usize,
    theme: Theme,
    area: ratatui::layout::Rect,
) -> Vec<(usize, ratatui::layout::Rect)> {
    draw_panel_at(frame, panel, selected, theme, area, unix_now(), false)
}

fn draw_panel_at(
    frame: &mut Frame,
    panel: &UsagePanel,
    selected: usize,
    theme: Theme,
    inner: ratatui::layout::Rect,
    now: u64,
    modal: bool,
) -> Vec<(usize, ratatui::layout::Rect)> {
    if inner.width < 24 || inner.height < 4 {
        frame.render_widget(
            Paragraph::new("Resize terminal. Esc closes.").style(theme.style(Token::Muted)),
            inner,
        );
        return Vec::new();
    }
    let mut hits = Vec::new();
    let cols = Columns::new(usize::from(inner.width));
    let header = header(cols, theme.ascii);
    frame.render_widget(
        Paragraph::new(Line::styled(
            ellipsize(&header, usize::from(inner.width), theme.ascii),
            theme.style(Token::Muted),
        )),
        ratatui::layout::Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 1,
        },
    );
    let capacity = usize::from(inner.height.saturating_sub(2).max(1));
    let len = panel.rows.len();
    let selected = if len == 0 { 0 } else { selected.min(len - 1) };
    if len == 0 {
        frame.render_widget(
            Paragraph::new("No accounts signed in.").style(theme.style(Token::Muted)),
            ratatui::layout::Rect {
                x: inner.x,
                y: inner.y.saturating_add(1),
                width: inner.width,
                height: 1,
            },
        );
    } else {
        hits = draw_rows(frame, panel, selected, theme, inner, now, capacity);
    }
    let footer = match (theme.ascii, modal) {
        (true, true) => "arrows scroll | Space details | Esc close",
        (false, true) => "↑↓ scroll · Space details · Esc close",
        (true, false) => "arrows scroll | Space details | r refresh",
        (false, false) => "↑↓ scroll · Space details · r refresh",
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            ellipsize(footer, usize::from(inner.width), theme.ascii),
            theme.style(Token::Muted),
        )),
        ratatui::layout::Rect {
            x: inner.x,
            y: inner.bottom().saturating_sub(1),
            width: inner.width,
            height: 1,
        },
    );
    hits
}

fn first_visible_row(panel: &UsagePanel, selected: usize, capacity: usize) -> usize {
    let mut start = selected;
    let mut used = row_height(panel.expanded, selected);
    while start > 0 {
        let previous = row_height(panel.expanded, start - 1);
        if used.saturating_add(previous) > capacity {
            break;
        }
        start -= 1;
        used = used.saturating_add(previous);
    }
    start
}

/// Draw the account rows that fit in `capacity` lines and return their hit
/// rectangles. Expanded rows contribute three extra lines. Drawing starts at
/// the selected row and walks upward while its block still fits, then renders
/// forward so rows below the selection fill any remaining viewport space.
fn draw_rows(
    frame: &mut Frame,
    panel: &UsagePanel,
    selected: usize,
    theme: Theme,
    inner: ratatui::layout::Rect,
    now: u64,
    capacity: usize,
) -> Vec<(usize, ratatui::layout::Rect)> {
    let mut hits = Vec::new();
    let start = first_visible_row(panel, selected, capacity);
    let mut line = 0usize;
    for index in start..panel.rows.len() {
        if line >= capacity {
            break;
        }
        let row = &panel.rows[index];
        let is_selected = index == selected;
        let text = row_line(row, usize::from(inner.width), is_selected, now, theme.ascii);
        let style = if is_selected {
            theme.selected()
        } else {
            theme.style(status_token(row.status))
        };
        let rect = line_rect(inner, line);
        frame.render_widget(Paragraph::new(Line::styled(text, style)), rect);
        hits.push((index, rect));
        line += 1;
        if panel.expanded == Some(index) {
            for detail in detail_lines(row, usize::from(inner.width), now, theme.ascii) {
                if line >= capacity {
                    break;
                }
                frame.render_widget(
                    Paragraph::new(Line::styled(detail, theme.style(Token::Muted))),
                    line_rect(inner, line),
                );
                line += 1;
            }
        }
    }
    hits
}

/// The one-row rectangle `line` rows below the header.
fn line_rect(inner: ratatui::layout::Rect, line: usize) -> ratatui::layout::Rect {
    ratatui::layout::Rect {
        x: inner.x,
        y: inner.y.saturating_add(1).saturating_add(line as u16),
        width: inner.width,
        height: 1,
    }
}

fn row_height(expanded: Option<usize>, index: usize) -> usize {
    if expanded == Some(index) { 4 } else { 1 }
}
