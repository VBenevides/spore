//! Bounded footer rendering. Branch metadata is read directly from `.git`
//! files; line counts use a fixed, cached Git subprocess with a short timeout.
//! Unreadable, malformed, or oversized inputs fail closed and simply omit the
//! affected field.
use crate::{
    ClientState,
    commands::{Interaction, Mode, SendMode},
    sanitize,
    theme::{Theme, Token},
};
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use serde_json::Value;
use spore_protocol::{MAX_RUNNING_JOBS, MAX_RUNNING_SERVICES};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Read,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const SEPARATOR: &str = " · ";
const ASCII_SEPARATOR: &str = " | ";
const CONTEXT_CELLS: usize = 8;
const MAX_GIT_TEXT_BYTES: u64 = 4096;
const MAX_PACKED_REFS_BYTES: u64 = 256 * 1024;
const MAX_SCAN_ENTRIES: usize = 512;
const MAX_SCAN_DEPTH: usize = 8;
const MAX_CHANGES: usize = 99;
const MAX_BRANCH_BYTES: usize = 64;
const MAX_SESSION_CHARS: usize = 64;
const GIT_TIMEOUT: Duration = Duration::from_secs(2);
const GIT_CHANGES_TTL: Duration = Duration::from_millis(750);
/// How long the footer keeps its git result while nothing happens.
const GIT_IDLE_INTERVAL: Duration = Duration::from_secs(60);
const MAX_GIT_STDOUT: usize = 16 * 1024 * 1024;
const MAX_CHANGE_FILES: usize = 2048;
const MAX_CHANGE_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CHANGES_CACHE: usize = 64;

struct GitSnapshot {
    status: Option<GitStatus>,
    changes: Option<GitChanges>,
}
pub(crate) struct GitRefresh(crate::background::Latest<PathBuf, GitSnapshot>);
impl Default for GitRefresh {
    fn default() -> Self {
        Self(crate::background::Latest::new(|workspace: PathBuf| {
            let status = git_status_uncached(&workspace);
            let changes = status
                .as_ref()
                .and_then(|_| git_changes_uncached(&workspace));
            GitSnapshot { status, changes }
        }))
    }
}
impl ClientState {
    /// Poll a bounded footer worker. No subprocess or filesystem read runs here.
    pub fn refresh_footer_git(&self) -> bool {
        let mut worker = self.footer_git.borrow_mut();
        if let Some(workspace) = self.snapshot["workspace"].as_str() {
            worker
                .0
                .update(PathBuf::from(workspace), GIT_IDLE_INTERVAL, Instant::now())
        } else {
            worker.0.clear();
            worker.0.poll(Instant::now())
        }
    }
    /// An input or a turn event may have changed the repository.
    pub fn expire_footer_git(&self) {
        self.footer_git.borrow_mut().0.expire(GIT_CHANGES_TTL);
    }
    pub fn footer_git_deadline(&self) -> Option<Instant> {
        self.footer_git.borrow().0.deadline(Instant::now())
    }
}

fn separator(ascii: bool) -> &'static str {
    if ascii { ASCII_SEPARATOR } else { SEPARATOR }
}

fn clean(text: &str) -> String {
    sanitize(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// One styled footer fragment. Joining the texts in order produces the exact
/// plain row returned by `rows()`, so styled and unstyled rendering stay aligned.
#[derive(Clone)]
struct Piece {
    text: String,
    token: Token,
}

impl Piece {
    fn new(text: impl Into<String>, token: Token) -> Self {
        Self {
            text: text.into(),
            token,
        }
    }
}

fn piece_text(pieces: &[Piece]) -> String {
    pieces.iter().map(|piece| piece.text.as_str()).collect()
}

fn joined_text(pieces: &[Piece], separator: &str) -> String {
    pieces
        .iter()
        .map(|piece| piece.text.as_str())
        .collect::<Vec<_>>()
        .join(separator)
}

fn joined_pieces(pieces: &[Piece], separator: &str) -> Vec<Piece> {
    let mut out = Vec::with_capacity(pieces.len().saturating_mul(2));
    for (index, piece) in pieces.iter().enumerate() {
        if index > 0 {
            out.push(Piece::new(separator, Token::Muted));
        }
        out.push(piece.clone());
    }
    out
}

fn styled_line(pieces: Vec<Piece>, theme: Theme) -> Line<'static> {
    Line::from(
        pieces
            .into_iter()
            .map(|piece| Span::styled(piece.text, theme.style(piece.token)))
            .collect::<Vec<_>>(),
    )
}

/// Rendered row text plus the fragments used for styled output.
struct RenderedRow {
    text: String,
    pieces: Vec<Piece>,
}

impl RenderedRow {
    fn plain(text: String, token: Token) -> Self {
        let pieces = if text.is_empty() {
            Vec::new()
        } else {
            vec![Piece::new(text.clone(), token)]
        };
        Self { text, pieces }
    }
}

/// Fit one-line text into `width` columns without splitting wide characters.
/// Shortened text keeps an ASCII ellipsis so it stays terminal-safe.
fn fit(text: &str, width: usize) -> String {
    let text = clean(text);
    if text.width() <= width {
        return text;
    }
    if width < 3 {
        return ".".repeat(width);
    }
    let budget = width - 3;
    let mut result = String::new();
    let mut used = 0;
    for character in text.chars() {
        let character_width = character.width().unwrap_or(0);
        if used + character_width > budget {
            break;
        }
        used += character_width;
        result.push(character);
    }
    while result.ends_with(' ') {
        result.pop();
    }
    result.push_str("...");
    result
}

fn compact(value: u64) -> String {
    spore_protocol::timer::compact_tokens(value)
}

fn percent(value: f64) -> String {
    if value > 0.0 && value < 1.0 {
        "<1%".into()
    } else {
        format!("{value:.0}%")
    }
}

/// Canonical status segments for the model/metrics row. Location fields are
/// fixed on the first row and are not selectable segments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Segment {
    Mode,
    Provider,
    Model,
    Quota,
    CacheHit,
    Ctx,
    Cache,
    Tokens,
    Rate,
    Cost,
}
impl Segment {
    pub const ALL: [Self; 10] = [
        Self::Mode,
        Self::Provider,
        Self::Model,
        Self::Quota,
        Self::CacheHit,
        Self::Ctx,
        Self::Cache,
        Self::Tokens,
        Self::Rate,
        Self::Cost,
    ];

    pub fn parse(value: &str) -> Option<Self> {
        match spore_protocol::settings::canonical_status_segment(value)? {
            "mode" => Some(Self::Mode),
            "provider" => Some(Self::Provider),
            "model" => Some(Self::Model),
            "quota" => Some(Self::Quota),
            "cache_hit" => Some(Self::CacheHit),
            "ctx" => Some(Self::Ctx),
            "cache" => Some(Self::Cache),
            "tokens" => Some(Self::Tokens),
            "rate" => Some(Self::Rate),
            "cost" => Some(Self::Cost),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mode => "mode",
            Self::Provider => "provider",
            Self::Model => "model",
            Self::Quota => "quota",
            Self::CacheHit => "cache_hit",
            Self::Ctx => "ctx",
            Self::Cache => "cache",
            Self::Tokens => "tokens",
            Self::Rate => "rate",
            Self::Cost => "cost",
        }
    }

    fn is_left(self) -> bool {
        matches!(self, Self::Mode | Self::Provider | Self::Model)
    }
}

/// Normalize a custom segment list: keep known values, remove duplicates, and
/// reorder into the canonical stable order.
pub fn sanitize_segments<I>(segments: I) -> Vec<Segment>
where
    I: IntoIterator<Item = Segment>,
{
    let mut seen = [false; Segment::ALL.len()];
    for segment in segments {
        if let Some(index) = Segment::ALL
            .iter()
            .position(|candidate| *candidate == segment)
        {
            seen[index] = true;
        }
    }
    Segment::ALL
        .into_iter()
        .enumerate()
        .filter_map(|(index, segment)| seen[index].then_some(segment))
        .collect()
}

/// Parse and sanitize a bounded custom segment list.
pub fn sanitize_segment_names<I, S>(names: I) -> Vec<Segment>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    sanitize_segments(
        names
            .into_iter()
            .filter_map(|name| Segment::parse(name.as_ref())),
    )
}

/// Built-in status-line density.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusPreset {
    #[default]
    Compact,
    Full,
    Minimal,
    Custom,
}
impl StatusPreset {
    pub const ALL: [Self; 4] = [Self::Compact, Self::Full, Self::Minimal, Self::Custom];

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "compact" => Some(Self::Compact),
            "full" => Some(Self::Full),
            "minimal" => Some(Self::Minimal),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Full => "full",
            Self::Minimal => "minimal",
            Self::Custom => "custom",
        }
    }

    pub fn segments(self) -> &'static [Segment] {
        match self {
            Self::Compact => &COMPACT_SEGMENTS,
            Self::Full => &FULL_SEGMENTS,
            Self::Minimal => &MINIMAL_SEGMENTS,
            Self::Custom => &[],
        }
    }
}

pub const COMPACT_SEGMENTS: [Segment; 8] = [
    Segment::Mode,
    Segment::Model,
    Segment::Quota,
    Segment::CacheHit,
    Segment::Ctx,
    Segment::Tokens,
    Segment::Rate,
    Segment::Cost,
];
pub const FULL_SEGMENTS: [Segment; 10] = Segment::ALL;
pub const MINIMAL_SEGMENTS: [Segment; 2] = [Segment::Mode, Segment::Model];

/// Effective segments for a preset. A custom list is sanitized; an empty custom
/// list behaves like the minimal preset so the footer never disappears.
pub fn active_segments(preset: StatusPreset, custom: &[Segment]) -> Vec<Segment> {
    if preset == StatusPreset::Custom {
        let custom = sanitize_segments(custom.iter().copied());
        if custom.is_empty() {
            MINIMAL_SEGMENTS.to_vec()
        } else {
            custom
        }
    } else {
        preset.segments().to_vec()
    }
}

/// Tokens of the latest request's whole prompt. The live `Usage` event total is
/// preferred because the snapshot is not republished after ordinary turns.
fn context_used(state: &ClientState, snapshot: &Value) -> Option<u64> {
    if state.context_tokens > 0 {
        return Some(state.context_tokens);
    }
    snapshot["context_used"].as_u64()
}

fn context_percent(state: &ClientState, snapshot: &Value) -> Option<f64> {
    let limit = snapshot["context_limit"]
        .as_u64()
        .filter(|limit| *limit > 0);
    if let (Some(used), Some(limit)) = (context_used(state, snapshot), limit) {
        return Some(used as f64 * 100.0 / limit as f64);
    }
    snapshot["context_percent"]
        .as_f64()
        .filter(|value| value.is_finite() && *value >= 0.0)
}

/// Compact context meter body. Any positive usage fills at least one cell so a
/// narrow one- or two-cell meter still communicates forward progress.
pub fn context_bar(value: f64, cells: usize) -> String {
    let cells = cells.max(1);
    let ratio = if value.is_finite() {
        (value / 100.0).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let filled = if ratio <= 0.0 {
        0
    } else {
        ((ratio * cells as f64).ceil() as usize).clamp(1, cells)
    };
    format!("[{}{}]", "█".repeat(filled), "░".repeat(cells - filled))
}

/// Context fields in decreasing richness. The first variant that fits the
/// available right-hand budget is used, so the meter degrades before it drops.
fn context_fields(state: &ClientState, snapshot: &Value) -> Vec<String> {
    let Some(value) = context_percent(state, snapshot) else {
        return Vec::new();
    };
    let used = context_used(state, snapshot);
    let limit = snapshot["context_limit"]
        .as_u64()
        .filter(|limit| *limit > 0);
    let compact_hint = snapshot["compact_limit"]
        .as_u64()
        .filter(|limit| *limit > 0)
        .map(|limit| format!(" ({})", compact(limit)))
        .unwrap_or_default();
    let mut fields = Vec::new();
    let prefix = if snapshot["context_estimated"].as_bool().unwrap_or(false) {
        "ctx ~"
    } else {
        "ctx "
    };
    if let (Some(used), Some(limit)) = (used, limit) {
        fields.push(format!(
            "{prefix}{}/{}{} {} {}",
            compact(used),
            compact(limit),
            compact_hint,
            context_bar(value, CONTEXT_CELLS),
            percent(value)
        ));
        fields.push(format!(
            "{prefix}{}/{}{} {}",
            compact(used),
            compact(limit),
            compact_hint,
            percent(value)
        ));
    }
    fields.push(format!("{prefix}{}", percent(value)));
    fields
}

fn cost_field(snapshot: &Value) -> Option<String> {
    let cost = snapshot["cost_usd"]
        .as_f64()
        .filter(|value| value.is_finite() && *value >= 0.0)?;
    Some(if cost > 0.0 && cost < 0.01 {
        "<$0.01".into()
    } else {
        format!("${cost:.2}")
    })
}

/// Cache read/write counters as one bounded segment. Each side appears only
/// when its own count is non-zero; an all-zero report omits the segment.
pub fn cache_field(state: &ClientState) -> Option<String> {
    if state.cache_read_tokens == 0 && state.cache_write_tokens == 0 {
        return None;
    }
    let mut field = String::new();
    if state.cache_read_tokens != 0 {
        field.push_str(&format!("R{}", compact(state.cache_read_tokens)));
    }
    if state.cache_write_tokens != 0 {
        if !field.is_empty() {
            field.push(' ');
        }
        field.push_str(&format!("W{}", compact(state.cache_write_tokens)));
    }
    Some(field)
}

/// Cache hit rate in whole percent. The denominator is uncached input plus
/// cache reads and writes, matching the provider usage buckets. Returns `None`
/// when there is no cache data (or no denominator), so the footer never shows
/// a fabricated zero. The result is clamped to 0-100.
pub fn cache_hit_percent(read: u64, write: u64, input: u64) -> Option<u64> {
    if read == 0 && write == 0 {
        return None;
    }
    let total = input.saturating_add(read).saturating_add(write);
    if total == 0 {
        return None;
    }
    let percent = (read as f64 * 100.0 / total as f64).round() as u64;
    Some(percent.min(100))
}

/// Hit rate of the current route only. `None` means no data since the last
/// model change, shown as `-`.
fn route_cache_hit(state: &ClientState) -> Option<u64> {
    let (read, write, input) = state.cache_base;
    cache_hit_percent(
        state.cache_read_tokens.saturating_sub(read),
        state.cache_write_tokens.saturating_sub(write),
        state.input_tokens.saturating_sub(input),
    )
}

/// `-` appears only after a model change; without cache data otherwise the
/// field stays hidden rather than showing a made-up value.
fn cache_hit_field(state: &ClientState) -> Option<String> {
    match route_cache_hit(state) {
        Some(percent) => Some(format!("CH {percent}%")),
        None if state.cache_reset => Some("CH -%".into()),
        None => None,
    }
}

/// Red up to 70%, yellow above 70% up to 90%, green above 90%.
pub fn cache_hit_token(percent: Option<u64>) -> Token {
    match percent {
        None => Token::Muted,
        Some(percent) if percent <= 70 => Token::Error,
        Some(percent) if percent <= 90 => Token::Warning,
        Some(_) => Token::Emerald,
    }
}

/// Split the right-hand text so only the `CH` and quota fields carry a color.
fn right_pieces(state: &ClientState, right: String, ascii: bool) -> Vec<Piece> {
    let mut spans: Vec<(usize, usize, Token)> = Vec::new();
    if let Some(field) = cache_hit_field(state)
        && let Some(start) = right.find(&field)
    {
        spans.push((
            start,
            start + field.len(),
            cache_hit_token(route_cache_hit(state)),
        ));
    }
    let quota = quota_field(state, ascii);
    if let Some(field) = quota
        && let Some(start) = right.find(&field)
    {
        spans.push((start, start + field.len(), quota_color(state)));
    }
    spans.sort_by_key(|span| span.0);
    let mut pieces = Vec::new();
    let mut cursor = 0;
    for (start, end, token) in spans {
        if start < cursor || start > end || end > right.len() {
            continue;
        }
        if start > cursor {
            pieces.push(Piece::new(&right[cursor..start], Token::Muted));
        }
        pieces.push(Piece::new(&right[start..end], token));
        cursor = end;
    }
    if cursor < right.len() {
        pieces.push(Piece::new(&right[cursor..], Token::Muted));
    }
    pieces
}

fn tokens_field(state: &ClientState) -> Option<String> {
    if state.input_tokens == 0 && state.output_tokens == 0 {
        return None;
    }
    let cached = state
        .cache_read_tokens
        .saturating_add(state.cache_write_tokens);
    Some(format!(
        "↑{}/{} ↓{}",
        compact(state.input_tokens),
        compact(cached),
        compact(state.output_tokens)
    ))
}

fn rate_field(state: &ClientState, now: Instant) -> Option<String> {
    if !state.activity.started() {
        return None;
    }
    let elapsed = state.activity.elapsed(now).as_secs_f64();
    if elapsed <= 0.0 {
        return None;
    }
    let reported = state
        .output_tokens
        .saturating_sub(state.interaction_output_start);
    let estimated = state
        .entries
        .iter()
        .filter(|entry| entry.turn.is_some())
        .map(|entry| {
            entry
                .turn
                .as_ref()
                .and_then(|id| state.transcript.text(id))
                .unwrap_or(&entry.text)
                .len()
        })
        .sum::<usize>()
        .div_ceil(4) as u64;
    let tokens = reported.max(if reported == 0 { estimated } else { 0 });
    if tokens == 0 {
        return None;
    }
    Some(format!("{:.1} t/s", tokens as f64 / elapsed))
}

/// Live quota windows of the active account, shown as `5h 66% · 7d 40%`.
///
/// The numbers are the remaining percent of each provider window, the same
/// value the Usage dashboard reports. They exist only after a usage fetch and
/// only for the provider and account the host says the next request would use,
/// so a route change or a sibling-account yield cannot show stale numbers.
fn live_quota_field(state: &ClientState, ascii: bool) -> Option<String> {
    let live = state.quota.as_ref()?;
    if live.provider != state.snapshot["provider"].as_str().unwrap_or_default() {
        return None;
    }
    // Selection can yield to another account of the same provider without any
    // account command, so the host-reported account decides what is current.
    if let Some(active) = state.active_account()
        && active != live.account_id
    {
        return None;
    }
    let separator = separator(ascii);
    let parts: Vec<String> = [
        live.quota
            .five_hour
            .map(|window| format!("5h {}%", window.remaining_percent)),
        live.quota
            .weekly
            .map(|window| format!("7d {}%", window.remaining_percent)),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        return live
            .error
            .as_ref()
            .map(|reason| format!("quota unavailable: {reason}"));
    }
    Some(parts.join(separator))
}

/// Low remaining quota is urgent. Red at 5% and below, yellow up to 20%.
pub fn quota_token(percent: Option<u8>) -> Token {
    match percent {
        None => Token::Muted,
        Some(percent) if percent <= 5 => Token::Error,
        Some(percent) if percent <= 20 => Token::Warning,
        Some(_) => Token::Emerald,
    }
}

fn snapshot_quota_percent(snapshot: &Value) -> Option<u8> {
    let percent = snapshot["quota"]["remaining_percent"]
        .as_f64()
        .filter(|value| value.is_finite() && (0.0..=100.0).contains(value))?;
    Some(percent.round() as u8)
}

fn snapshot_quota_field(snapshot: &Value) -> Option<String> {
    let percent = snapshot_quota_percent(snapshot)?;
    Some(format!("quota {percent}%"))
}

/// Live 5h and 7d windows first, then the single summary the host reported.
/// Keep the last known values through failed refreshes and window resets.
fn quota_field(state: &ClientState, ascii: bool) -> Option<String> {
    live_quota_field(state, ascii).or_else(|| snapshot_quota_field(&state.snapshot))
}

fn quota_color(state: &ClientState) -> Token {
    if let Some(live) = &state.quota
        && live.provider == state.snapshot["provider"].as_str().unwrap_or_default()
        && state
            .active_account()
            .is_none_or(|active| active == live.account_id)
    {
        let percent = [live.quota.five_hour, live.quota.weekly]
            .into_iter()
            .flatten()
            .map(|window| window.remaining_percent)
            .min();
        if percent.is_some() {
            return quota_token(percent);
        }
    }
    quota_token(snapshot_quota_percent(&state.snapshot))
}

/// Quota rides with the model identity on the left when both segments are
/// selected, producing `provider/model · 5h 66% · 7d 40%`. Without a model group
/// it falls back to the right-hand metrics row.
fn quota_grouped(segments: &[Segment], quota: Option<&str>) -> bool {
    segments.contains(&Segment::Model) && segments.contains(&Segment::Quota) && quota.is_some()
}

fn workspace(snapshot: &Value) -> Option<String> {
    let raw = snapshot["workspace"]
        .as_str()
        .map(clean)
        .filter(|value| !value.is_empty())?;
    if let Ok(home) = std::env::var("HOME") {
        let home = clean(&home);
        let home = home.trim_end_matches('/');
        if !home.is_empty() {
            if raw == home {
                return Some("~".into());
            }
            if let Some(rest) = raw.strip_prefix(home)
                && (rest.starts_with('/') || rest.starts_with('\\'))
            {
                return Some(format!("~{rest}"));
            }
        }
    }
    Some(raw)
}

fn mode_field(snapshot: &Value) -> String {
    let mode = clean(snapshot["mode"].as_str().unwrap_or("ask")).to_uppercase();
    if mode.is_empty() { "ASK".into() } else { mode }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RouteRole {
    Primary,
    Secondary,
    Tertiary,
    Quaternary,
    Quinary,
    Senary,
    Septenary,
    Fallback,
}

impl RouteRole {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "primary" => Some(Self::Primary),
            "secondary" => Some(Self::Secondary),
            "tertiary" => Some(Self::Tertiary),
            "quaternary" => Some(Self::Quaternary),
            "quinary" => Some(Self::Quinary),
            "senary" => Some(Self::Senary),
            "septenary" => Some(Self::Septenary),
            "fallback" => Some(Self::Fallback),
            _ => None,
        }
    }

    fn badge(self, ascii: bool) -> &'static str {
        match (self, ascii) {
            (Self::Primary, false) => "🧠 primary",
            (Self::Primary, true) => "[P] primary",
            (Self::Secondary, false) => "⚡ secondary",
            (Self::Secondary, true) => "[S] secondary",
            (Self::Tertiary, false) => "⚡ tertiary",
            (Self::Tertiary, true) => "[T] tertiary",
            (Self::Quaternary, false) => "⚡ quaternary",
            (Self::Quaternary, true) => "[Q] quaternary",
            (Self::Quinary, false) => "⚡ quinary",
            (Self::Quinary, true) => "[5] quinary",
            (Self::Senary, false) => "⚡ senary",
            (Self::Senary, true) => "[6] senary",
            (Self::Septenary, false) => "⚡ septenary",
            (Self::Septenary, true) => "[7] septenary",
            (Self::Fallback, false) => "⚡ fallback",
            (Self::Fallback, true) => "[F] fallback",
        }
    }

    fn token(self) -> Token {
        match self {
            Self::Primary => Token::Emerald,
            Self::Secondary
            | Self::Tertiary
            | Self::Quaternary
            | Self::Quinary
            | Self::Senary
            | Self::Septenary
            | Self::Fallback => Token::Warning,
        }
    }
}

/// Only an explicit primary/fallback route gets a badge. A missing, custom, or
/// unknown role stays unbadged rather than claiming a fallback.
fn route_role(snapshot: &Value) -> Option<RouteRole> {
    snapshot
        .get("route_role")
        .and_then(Value::as_str)
        .and_then(RouteRole::parse)
}

fn provider_model_field(snapshot: &Value, segments: &[Segment]) -> Option<String> {
    let provider = segments.contains(&Segment::Provider);
    let model = segments.contains(&Segment::Model);
    if !provider && !model {
        return None;
    }
    let provider_name = snapshot["provider"]
        .as_str()
        .map(clean)
        .filter(|value| !value.is_empty());
    let model_name = snapshot["model"]
        .as_str()
        .map(clean)
        .filter(|value| !value.is_empty());
    if provider_name.is_none() && model_name.is_none() {
        return Some("no model selected".into());
    }
    let provider_name = provider_name.unwrap_or_else(|| "no provider".into());
    // The model segment carries the provider prefix so the compact and minimal
    // presets (which omit the separate provider segment) still identify the
    // route. Selecting provider alone renders only the provider.
    if model {
        let model_name = model_name.unwrap_or_else(|| "no model".into());
        Some(format!("{provider_name}/{model_name}"))
    } else {
        Some(provider_name)
    }
}

fn status_left_parts(
    state: &ClientState,
    segments: &[Segment],
    ascii: bool,
    quota: Option<&str>,
) -> Vec<Piece> {
    let snapshot = &state.snapshot;
    let mut parts = Vec::new();
    if let Some(identity) = provider_model_field(snapshot, segments) {
        if !parts.is_empty() {
            parts.push(Piece::new(separator(ascii), Token::Muted));
        }
        if let Some(role) = route_role(snapshot) {
            parts.push(Piece::new(role.badge(ascii), role.token()));
            parts.push(Piece::new(separator(ascii), Token::Muted));
        }
        parts.push(Piece::new(identity, Token::Muted));
        if segments.contains(&Segment::Model) {
            let level = snapshot["reasoning_effort"].as_str().or_else(|| {
                snapshot["reasoning_efforts"]
                    .as_array()
                    .filter(|levels| !levels.is_empty())
                    .map(|_| "default")
            });
            if let Some(level) = level {
                parts.push(Piece::new(" ", Token::Muted));
                parts.push(Piece::new(level, Token::Emerald));
            }
        }
        if quota_grouped(segments, quota)
            && let Some(quota) = quota
        {
            parts.push(Piece::new(separator(ascii), Token::Muted));
            parts.push(Piece::new(quota, quota_color(state)));
        }
    }
    parts
}

/// The highest-priority fields stay left, so dropping from the right preserves
/// warnings, provider/model, then the selected metrics. Mode lives on the
/// status row and never renders here.
fn status_right(
    state: &ClientState,
    snapshot: &Value,
    now: Instant,
    segments: &[Segment],
    budget: usize,
    ascii: bool,
    quota: Option<&str>,
) -> String {
    if budget == 0 {
        return String::new();
    }
    let separator = separator(ascii);
    let mut row = String::new();
    let mut used = 0;
    for segment in segments
        .iter()
        .copied()
        .filter(|segment| !segment.is_left())
    {
        let candidates = match segment {
            Segment::Quota if quota_grouped(segments, quota) => Vec::new(),
            Segment::Quota => quota.map(str::to_owned).into_iter().collect(),
            Segment::CacheHit => cache_hit_field(state).into_iter().collect(),
            Segment::Ctx => context_fields(state, snapshot),
            Segment::Cache => cache_field(state).into_iter().collect(),
            Segment::Cost => cost_field(snapshot).into_iter().collect(),
            Segment::Tokens => tokens_field(state).into_iter().collect(),
            Segment::Rate => rate_field(state, now).into_iter().collect(),
            Segment::Mode | Segment::Provider | Segment::Model => Vec::new(),
        };
        let separator_width = if row.is_empty() { 0 } else { separator.width() };
        let Some(field) = candidates
            .into_iter()
            .find(|field| used + separator_width + field.width() <= budget)
        else {
            // A missing value or a variant that cannot fit must not hide later
            // segments; continue with the next configured segment.
            continue;
        };
        if !row.is_empty() {
            row.push_str(separator);
        }
        row.push_str(&field);
        used += separator_width + field.width();
    }
    row
}

/// Align a left segment and an already-budgeted right segment. A single gap is
/// only inserted when both segments fit, so narrow terminals never wrap.
fn compose_row(left: &str, right: &str, width: usize) -> String {
    if right.is_empty() {
        return fit(left, width);
    }
    if left.is_empty() {
        return fit(right, width);
    }
    let left = fit(left, width);
    if left.width() + 1 + right.width() > width {
        return left;
    }
    let gap = width - left.width() - right.width();
    let mut row = left;
    row.push_str(&" ".repeat(gap));
    row.push_str(right);
    row
}

/// Whether the footer must surface a host-execution warning.
pub fn unsandboxed(state: &ClientState) -> bool {
    let snapshot = &state.snapshot;
    !snapshot["isolation"]["filesystem"]
        .as_bool()
        .unwrap_or(false)
        && snapshot["isolation"]["backend"].as_str().is_some()
}

/// Fixed location fields for the first footer row. Git branch metadata comes
/// from the bounded filesystem reader; line counts come from the cached Git
/// subprocess helper below.
struct LocationParts {
    unsandboxed: bool,
    workspace: Option<String>,
    branch: Option<String>,
    changes: Option<GitChanges>,
}
impl LocationParts {
    fn gather(state: &ClientState) -> Self {
        let snapshot = &state.snapshot;
        let workspace_path = snapshot["workspace"].as_str().map(Path::new);
        state.refresh_footer_git();
        let cached =
            workspace_path.and_then(|path| state.footer_git.borrow().0.value(&path.to_path_buf()));
        let status = cached.as_ref().and_then(|value| value.status.as_ref());
        let changes = cached.as_ref().and_then(|value| value.changes);
        let dirty = status.as_ref().is_some_and(|status| status.dirty)
            || changes.as_ref().is_some_and(|changes| changes.dirty);
        let branch =
            status.map(|status| format!("({}{})", status.branch, if dirty { "*" } else { "" }));
        Self {
            unsandboxed: unsandboxed(state),
            workspace: workspace(snapshot),
            branch,
            changes,
        }
    }

    fn left(&self) -> String {
        let mut pieces = Vec::new();
        if self.unsandboxed {
            pieces.push("UNSANDBOXED".to_owned());
        }
        if let Some(workspace) = &self.workspace {
            pieces.push(workspace.clone());
        }
        if let Some(branch) = &self.branch {
            pieces.push(branch.clone());
        }
        pieces.join(" ")
    }

    fn counts(&self) -> Option<String> {
        let changes = self.changes?;
        if changes.added == 0 && changes.removed == 0 {
            return None;
        }
        Some(format!("{}+ / {}-", changes.added, changes.removed))
    }
}

fn metric_render(state: &ClientState, width: usize, now: Instant, ascii: bool) -> RenderedRow {
    metric_render_with_preferences(state, &state.preferences, width, now, ascii)
}

fn metric_render_with_preferences(
    state: &ClientState,
    preferences: &crate::settings::Preferences,
    width: usize,
    now: Instant,
    ascii: bool,
) -> RenderedRow {
    let segments = active_segments(preferences.status_preset, &preferences.status_segments);
    let quota = quota_field(state, ascii);
    let left_parts = status_left_parts(state, &segments, ascii, quota.as_deref());
    let left = piece_text(&left_parts);
    let left_fit = fit(&left, width);
    let budget = width.saturating_sub(left_fit.width().saturating_add(1));
    let right = status_right(
        state,
        &state.snapshot,
        now,
        &segments,
        budget,
        ascii,
        quota.as_deref(),
    );
    if right.is_empty() {
        return if left_fit == left {
            RenderedRow {
                text: left_fit,
                pieces: left_parts,
            }
        } else {
            RenderedRow::plain(left_fit, Token::Muted)
        };
    }
    if left_fit.is_empty() {
        return RenderedRow {
            text: right.clone(),
            pieces: right_pieces(state, right, ascii),
        };
    }
    if left_fit.width() + 1 + right.width() > width {
        return RenderedRow::plain(left_fit, Token::Muted);
    }
    let gap = width - left_fit.width() - right.width();
    let mut text = left_fit.clone();
    text.push_str(&" ".repeat(gap));
    text.push_str(&right);
    let mut pieces = if left_fit == left {
        left_parts
    } else {
        vec![Piece::new(left_fit, Token::Muted)]
    };
    if gap > 0 {
        pieces.push(Piece::new(" ".repeat(gap), Token::Muted));
    }
    pieces.extend(right_pieces(state, right, ascii));
    RenderedRow { text, pieces }
}

fn metric_row(state: &ClientState, width: usize, now: Instant, ascii: bool) -> String {
    metric_render(state, width, now, ascii).text
}

fn location_row(state: &ClientState, width: usize) -> String {
    let parts = LocationParts::gather(state);
    compose_row(
        &parts.left(),
        parts.counts().as_deref().unwrap_or_default(),
        width,
    )
}

/// Mode always lives on the status row now. The helper remains so callers keep
/// the historical predicate while Mode is still accepted as a settings segment.
fn status_includes_mode(_state: &ClientState) -> bool {
    true
}

/// Forced host inspection owns the mode slot: the server advertises only
/// read-only tools and locks ACT, so an ACT/ASK badge would be misleading.
fn read_only_host(snapshot: &Value) -> bool {
    snapshot["read_only_host"].as_bool().unwrap_or(false)
}

/// Bounded, terminal-safe session identifier for the status row. Missing,
/// empty, or all-control values are omitted rather than rendered blank.
fn session_field(snapshot: &Value) -> Option<String> {
    let id = clean(snapshot.get("session")?.as_str()?);
    let id = id.chars().take(MAX_SESSION_CHARS).collect::<String>();
    let id = id.trim_end();
    (!id.is_empty()).then(|| id.to_owned())
}

fn mode_badge(snapshot: &Value, ascii: bool) -> Piece {
    if snapshot["yolo"].as_bool().unwrap_or(false) {
        let label = if ascii { "[YOLO]" } else { "🔥 YOLO" };
        return Piece::new(label.to_owned(), Token::Error);
    }
    if read_only_host(snapshot) {
        let label = if ascii {
            "[READ-ONLY]"
        } else {
            "🔒 READ-ONLY"
        };
        return Piece::new(label.to_owned(), Token::Warning);
    }
    let mode = mode_field(snapshot);
    let label = if ascii {
        format!("[{mode}]")
    } else if mode == "ACT" {
        format!("🔧 {mode}")
    } else {
        format!("❓ {mode}")
    };
    let token = if mode == "ACT" {
        Token::Emerald
    } else {
        Token::Warning
    };
    Piece::new(label, token)
}

fn policy_badge(snapshot: &Value, ascii: bool) -> Option<Piece> {
    let policy = snapshot["approval_policy"].as_str()?;
    let (label, token) = match (policy, ascii) {
        ("off", true) => ("[approval off]", Token::Warning),
        ("lax", true) => ("[approval lax]", Token::Emerald),
        ("strict", true) => ("[approval strict]", Token::Cyan),
        ("off", false) => ("🔓 approval off", Token::Warning),
        ("lax", false) => ("🛡 approval lax", Token::Emerald),
        ("strict", false) => ("🛡 approval strict", Token::Cyan),
        _ => return None,
    };
    Some(Piece::new(label, token))
}

fn status_badges(state: &ClientState, ascii: bool, now: Instant, glyph: bool) -> Vec<Piece> {
    let snapshot = &state.snapshot;
    let mut badges = Vec::new();
    if status_includes_mode(state) {
        badges.push(mode_badge(snapshot, ascii));
    }
    badges.extend(policy_badge(snapshot, ascii));
    if snapshot["adhd"].as_bool() == Some(true) {
        badges.push(Piece::new(
            if ascii { "[ADHD ON]" } else { "⚡ ADHD ON" },
            Token::Warning,
        ));
    }
    let sub_agents = snapshot["delegation"]["enabled"].as_bool().unwrap_or(false);
    let usage = if sub_agents {
        snapshot["delegation"]["max_subagents"].as_u64().map(|max| {
            let running = snapshot["delegation"]["agents"]
                .as_array()
                .map_or(0, |agents| {
                    agents
                        .iter()
                        .filter(|agent| agent["status"].as_str() == Some("running"))
                        .count()
                });
            format!("{running}/{max}")
        })
    } else {
        None
    };
    let (label, token) = match (sub_agents, ascii) {
        (true, false) => (
            match &usage {
                Some(usage) => format!("🤖 Sub-agents: ON ({usage})"),
                None => "🤖 Sub-agents: ON".to_string(),
            },
            Token::Emerald,
        ),
        (false, false) => ("🤖 Sub-agents: OFF".to_string(), Token::Muted),
        (true, true) => (
            match &usage {
                Some(usage) => format!("[SUB ON {usage}]"),
                None => "[SUB ON]".to_string(),
            },
            Token::Emerald,
        ),
        (false, true) => ("[SUB OFF]".to_string(), Token::Muted),
    };
    badges.push(Piece::new(label, token));
    badges.push(Piece::new(
        if ascii {
            format!(
                "[JOBS {}/{MAX_RUNNING_JOBS}]",
                state.running_jobs.min(MAX_RUNNING_JOBS)
            )
        } else {
            format!(
                "💼 Jobs ({}/{MAX_RUNNING_JOBS})",
                state.running_jobs.min(MAX_RUNNING_JOBS)
            )
        },
        Token::Cyan,
    ));
    badges.push(Piece::new(
        if ascii {
            format!(
                "[SERVICES {}/{MAX_RUNNING_SERVICES}]",
                state.running_services.min(MAX_RUNNING_SERVICES)
            )
        } else if !glyph {
            format!(
                "Services ({}/{MAX_RUNNING_SERVICES})",
                state.running_services.min(MAX_RUNNING_SERVICES)
            )
        } else {
            // The glyph column stays visible when no service runs, so the mark
            // reads as idle instead of missing.
            let mark = if state.running_services == 0 {
                crate::spinner::STOPPED
            } else {
                crate::spinner::glyph(now, false)
            };
            format!(
                "{mark} Services ({}/{MAX_RUNNING_SERVICES})",
                state.running_services.min(MAX_RUNNING_SERVICES)
            )
        },
        Token::Cyan,
    ));
    if let Some(session) = session_field(snapshot) {
        badges.push(Piece::new(
            if ascii {
                format!("[session {session}]")
            } else {
                format!("session {session}")
            },
            Token::Muted,
        ));
    }
    badges
}

/// Status badges degrade from the right: the session identifier drops before
/// sub-agents, sub-agents drop before ADHD, and ADHD drops before mode. A single
/// badge that cannot fit is omitted rather than truncated, so the row never
/// wraps or splits a label.
fn status_render(state: &ClientState, width: usize, ascii: bool, now: Instant) -> RenderedRow {
    // Emoji are double-width and can occupy the final terminal cell, which
    // makes the rendered row look one column too wide. Very narrow terminals
    // use the portable labels instead.
    let ascii = ascii || width < 40;
    let separator = separator(ascii);
    let mut badges = status_badges(state, ascii, now, true);
    // The glyph is the first thing dropped: a narrow footer keeps the count.
    if !ascii && joined_text(&badges, separator).width() > width {
        badges = status_badges(state, ascii, now, false);
    }
    loop {
        let text = joined_text(&badges, separator);
        if text.width() <= width {
            return RenderedRow {
                text,
                pieces: joined_pieces(&badges, separator),
            };
        }
        if badges.pop().is_none() {
            return RenderedRow::plain(String::new(), Token::Muted);
        }
    }
}

/// Number of data rows the footer owns, excluding the adaptive hint row.
pub fn data_rows(state: &ClientState) -> u16 {
    2 + u16::from(state.preferences.footer_details)
}

/// Height-aware row budget. On short terminals the status row is sacrificed
/// so the greeting, composer, and transcript keep usable space.
pub fn data_rows_at(state: &ClientState, terminal_height: u16) -> u16 {
    if terminal_height < 24 {
        1 + u16::from(state.preferences.footer_details)
    } else {
        data_rows(state)
    }
}

fn rows_with_ascii(state: &ClientState, width: usize, now: Instant, ascii: bool) -> Vec<String> {
    let mut out = vec![location_row(state, width)];
    if state.preferences.footer_details {
        out.push(metric_row(state, width, now, ascii));
    }
    out.push(status_render(state, width, ascii, now).text);
    out
}

pub fn rows(state: &ClientState, width: usize, now: Instant) -> Vec<String> {
    rows_with_ascii(
        state,
        width,
        now,
        Theme::current(state.preferences.colors).ascii,
    )
}

/// Portable rendering entry point for tests and ASCII-only terminals.
#[doc(hidden)]
pub fn rows_ascii(state: &ClientState, width: usize, now: Instant) -> Vec<String> {
    rows_with_ascii(state, width, now, true)
}

fn muted(theme: Theme) -> Style {
    theme.style(Token::Muted)
}

fn location_spans(parts: &LocationParts, theme: Theme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    if parts.unsandboxed {
        spans.push(Span::styled("UNSANDBOXED ", theme.style(Token::Warning)));
    }
    if let Some(workspace) = &parts.workspace {
        spans.push(Span::styled(workspace.clone(), muted(theme)));
    }
    if let Some(branch) = &parts.branch {
        if !spans.is_empty() {
            spans.push(Span::styled(" ", muted(theme)));
        }
        spans.push(Span::styled(branch.clone(), muted(theme)));
    }
    spans
}

fn count_spans(changes: GitChanges, theme: Theme) -> Vec<Span<'static>> {
    vec![
        Span::styled(format!("{}+", changes.added), theme.style(Token::Emerald)),
        Span::styled(" / ", muted(theme)),
        Span::styled(format!("{}-", changes.removed), theme.style(Token::Error)),
    ]
}

fn styled_location_row(state: &ClientState, width: usize, theme: Theme) -> Line<'static> {
    let parts = LocationParts::gather(state);
    let left = parts.left();
    let left_fit = fit(&left, width);
    if let (Some(changes), Some(counts)) = (parts.changes, parts.counts())
        && left_fit == left
        && !left_fit.is_empty()
        && left_fit.width() + 1 + counts.width() <= width
    {
        let mut spans = location_spans(&parts, theme);
        let gap = width - left_fit.width() - counts.width();
        spans.push(Span::styled(" ".repeat(gap), muted(theme)));
        spans.extend(count_spans(changes, theme));
        return Line::from(spans);
    }
    Line::from(Span::styled(
        left_fit,
        if parts.unsandboxed {
            theme.style(Token::Warning)
        } else {
            muted(theme)
        },
    ))
}

/// Styled footer rows for the renderer. Counts use pig-style green/red spans;
/// the route, mode, ADHD, and sub-agent badges carry their own accents. Narrow
/// widths keep the same drop order as `rows()`.
pub fn styled_rows(state: &ClientState, width: usize, now: Instant) -> Vec<Line<'static>> {
    styled_rows_with_preferences(
        state,
        &state.preferences,
        Theme::current(state.preferences.colors),
        width,
        now,
    )
}

/// The same footer renderer, with local draft preferences instead of saved ones.
pub fn preview_rows(
    state: &ClientState,
    preferences: &crate::settings::Preferences,
    width: usize,
    now: Instant,
) -> Vec<Line<'static>> {
    styled_rows_with_preferences(state, preferences, preferences.theme(), width, now)
}

fn styled_rows_with_preferences(
    state: &ClientState,
    preferences: &crate::settings::Preferences,
    theme: Theme,
    width: usize,
    now: Instant,
) -> Vec<Line<'static>> {
    let mut out = vec![styled_location_row(state, width, theme)];
    if preferences.footer_details {
        let row = metric_render_with_preferences(state, preferences, width, now, theme.ascii);
        out.push(styled_line(row.pieces, theme));
    }
    let status = status_render(state, width, theme.ascii, now);
    out.push(styled_line(status.pieces, theme));
    out
}

/// Adaptive one-line hint for the row below the footer. Only the settings
/// screen owns its own guidance; `/login` and `/model` also keep a settings
/// window alive, so their login and picker hints must remain visible.
fn question_hint(question: &crate::question::Form) -> String {
    if question.is_pending() {
        return "Waiting for answer confirmation".into();
    }
    if question.is_editing() {
        return ["Enter answer", "↑↓ back", "Esc back"].join(SEPARATOR);
    }
    let mut controls = vec!["↑↓ select"];
    if question.question.multiple {
        controls.push("Space toggle");
    }
    controls.push("Enter answer");
    if question.question.allow_custom {
        controls.push("Tab/Enter custom");
    }
    controls.push("Esc cancel");
    controls.join(SEPARATOR)
}

fn mode_hint(state: &ClientState, interaction: &Interaction) -> String {
    match &interaction.mode {
        Mode::Login { url: Some(_), .. } => "O open · X copy · Esc cancel".into(),
        Mode::Login { .. } => "Input hidden · Enter submit · Esc cancel".into(),
        Mode::Picker(_) => "↑↓ move · Enter select · Esc back".into(),
        Mode::ModelInput { .. } => "Enter save · Esc back".into(),
        Mode::Waiting(_) => "Esc cancel".into(),
        Mode::Chat if state.transcript_scroll > 0 => {
            "PgDn latest · typing resumes · Ctrl+O details".into()
        }
        Mode::Chat if state.busy => {
            let send = match interaction.send_mode() {
                SendMode::Steer => "send: steer",
                SendMode::Queue => "send: queue",
            };
            format!("Esc cancel · {send} · Alt+Enter steer · Ctrl+O details")
        }
        Mode::Chat if !state.ready && !state.status.is_empty() => clean(&state.status),
        Mode::Chat => "Enter send · Shift+Enter newline · / commands · Ctrl+O details".into(),
    }
}

pub fn hint(state: &ClientState, interaction: &Interaction, width: usize) -> String {
    let settings_owns_ui = interaction.settings.is_some() && matches!(interaction.mode, Mode::Chat);
    let hint = if settings_owns_ui {
        String::new()
    } else if let Some(question) = &state.question {
        question_hint(question)
    } else {
        mode_hint(state, interaction)
    };
    let hint = if matches!(interaction.mode, Mode::Chat)
        && !state.queued.is_empty()
        && hint.contains("Ctrl+O details")
    {
        hint.replace("Ctrl+O details", "Alt+Up edit queue · Ctrl+O details")
    } else {
        hint
    };
    fit(&hint, width)
}

/// Read at most `max` bytes from a regular non-symlink file.
fn read_bounded(path: &Path, max: u64) -> Option<String> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > max {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.by_ref().take(max + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > max {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn valid_ref(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && !value.contains("..")
        && !value.starts_with('/')
        && !value.contains('\\')
        && !value.chars().any(char::is_control)
}

fn resolve_git_dir(workspace: &Path) -> Option<PathBuf> {
    let dotgit = workspace.join(".git");
    let metadata = fs::symlink_metadata(&dotgit).ok()?;
    if metadata.file_type().is_symlink() {
        return None;
    }
    if metadata.is_dir() {
        return Some(dotgit);
    }
    if !metadata.is_file() {
        return None;
    }
    let text = read_bounded(&dotgit, MAX_GIT_TEXT_BYTES)?;
    let raw = text.lines().next()?.strip_prefix("gitdir:")?.trim();
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    let path = if path.is_absolute() {
        path
    } else {
        workspace.join(path)
    };
    let metadata = fs::symlink_metadata(&path).ok()?;
    (!metadata.file_type().is_symlink() && metadata.is_dir()).then_some(path)
}

fn common_git_dir(git_dir: &Path) -> Option<PathBuf> {
    let path = git_dir.join("commondir");
    if !path.exists() {
        return Some(git_dir.to_path_buf());
    }
    let text = read_bounded(&path, MAX_GIT_TEXT_BYTES)?;
    let raw = text.trim();
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    let path = if path.is_absolute() {
        path
    } else {
        git_dir.join(path)
    };
    let metadata = fs::symlink_metadata(&path).ok()?;
    (!metadata.file_type().is_symlink() && metadata.is_dir()).then_some(path)
}

fn packed_refs(common: &Path) -> Option<String> {
    read_bounded(&common.join("packed-refs"), MAX_PACKED_REFS_BYTES)
}

fn ref_exists(git_dir: &Path, common: &Path, reference: &str) -> bool {
    if !valid_ref(reference) {
        return false;
    }
    for root in [git_dir, common] {
        if let Some(text) = read_bounded(&root.join(reference), MAX_GIT_TEXT_BYTES)
            && !text.trim().is_empty()
        {
            return true;
        }
    }
    packed_refs(common).is_some_and(|text| {
        text.lines().any(|line| {
            !line.starts_with('#')
                && !line.starts_with('^')
                && line
                    .split_once(' ')
                    .is_some_and(|(_, reference_name)| reference_name == reference)
        })
    })
}

/// What the dirty scan does with one directory entry.
enum ScanEntry {
    Skip,
    Descend,
    Changed,
}

fn scan_entry(entry: &fs::DirEntry, depth: usize, index_time: std::time::SystemTime) -> ScanEntry {
    if matches!(
        entry.file_name().to_str(),
        Some(".git" | "target" | "node_modules" | ".agent-work")
    ) {
        return ScanEntry::Skip;
    }
    let Ok(file_type) = entry.file_type() else {
        return ScanEntry::Skip;
    };
    if file_type.is_dir() {
        return if depth < MAX_SCAN_DEPTH {
            ScanEntry::Descend
        } else {
            ScanEntry::Skip
        };
    }
    let newer = file_type.is_file()
        && entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| modified > index_time);
    if newer {
        ScanEntry::Changed
    } else {
        ScanEntry::Skip
    }
}

fn scan_directory(
    entries: fs::ReadDir,
    depth: usize,
    index_time: std::time::SystemTime,
    stack: &mut Vec<(PathBuf, usize)>,
    visited: &mut usize,
    changes: &mut usize,
) {
    for entry in entries {
        *visited += 1;
        if *visited > MAX_SCAN_ENTRIES || *changes >= MAX_CHANGES {
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        match scan_entry(&entry, depth, index_time) {
            ScanEntry::Skip => {}
            ScanEntry::Descend => stack.push((entry.path(), depth + 1)),
            ScanEntry::Changed => *changes += 1,
        }
    }
}

fn dirty_scan(workspace: &Path, git_dir: &Path) -> Option<(usize, bool)> {
    let index = git_dir.join("index");
    let metadata = fs::symlink_metadata(&index).ok()?;
    if !metadata.file_type().is_file() {
        return None;
    }
    let index_time = metadata.modified().ok()?;
    let mut stack = vec![(workspace.to_path_buf(), 0usize)];
    let mut visited = 0usize;
    let mut changes = 0usize;
    while let Some((directory, depth)) = stack.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) if depth == 0 => return None,
            Err(_) => continue,
        };
        scan_directory(
            entries,
            depth,
            index_time,
            &mut stack,
            &mut visited,
            &mut changes,
        );
        if visited > MAX_SCAN_ENTRIES || changes >= MAX_CHANGES {
            break;
        }
    }
    Some((changes, changes > 0))
}

/// Bounded line-change summary for the first footer row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GitChanges {
    pub added: u64,
    pub removed: u64,
    pub dirty: bool,
}

type ChangesCache = Mutex<HashMap<PathBuf, (Instant, GitChanges)>>;

fn changes_cache() -> &'static ChangesCache {
    static CACHE: OnceLock<ChangesCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Parse `git diff --numstat` output. Binary entries (`-\t-`) contribute zero;
/// malformed output fails closed so the footer omits counts rather than showing
/// a partial total.
pub fn parse_numstat(bytes: &[u8]) -> Option<(u64, u64)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut added = 0u64;
    let mut removed = 0u64;
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let mut fields = line.splitn(3, '\t');
        let added_field = fields.next()?;
        let removed_field = fields.next()?;
        fields.next()?;
        let field = |value: &str| -> Option<u64> {
            if value == "-" {
                Some(0)
            } else {
                value.parse::<u64>().ok()
            }
        };
        added = added.saturating_add(field(added_field)?);
        removed = removed.saturating_add(field(removed_field)?);
    }
    Some((added, removed))
}

fn run_git(workspace: &Path, arguments: &[&str]) -> Option<Vec<u8>> {
    let mut child = Command::new("git")
        .args(["-c", "core.fsmonitor=false"])
        .args(arguments)
        .current_dir(workspace)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let stdout = stdout;
        let mut bytes = Vec::new();
        stdout
            .take(MAX_GIT_STDOUT as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()
            .map(|_| bytes)
    });
    let deadline = Instant::now() + GIT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let Some(status) = status else {
        let _ = child.kill();
        let _ = child.wait();
        // A child of git can keep the pipe open. The reader ends with it.
        return None;
    };
    let bytes = reader.join().ok()??;
    if !status.success() || bytes.len() > MAX_GIT_STDOUT {
        return None;
    }
    Some(bytes)
}

fn nul_paths(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for raw in bytes.split(|byte| *byte == 0) {
        if raw.is_empty() {
            continue;
        }
        if paths.len() >= MAX_CHANGE_FILES {
            return None;
        }
        let text = std::str::from_utf8(raw).ok()?;
        let path = Path::new(text);
        if path.is_absolute()
            || path.components().any(|component| {
                matches!(
                    component,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return None;
        }
        paths.push(path.to_path_buf());
    }
    Some(paths)
}

fn count_file_lines(path: &Path, max: u64) -> Option<u64> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > max {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.by_ref().take(max + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > max {
        return None;
    }
    if bytes.contains(&0) {
        return Some(0);
    }
    if bytes.is_empty() {
        return Some(0);
    }
    let newlines = bytes.iter().filter(|byte| **byte == b'\n').count() as u64;
    Some(newlines + u64::from(!bytes.ends_with(b"\n")))
}

fn count_paths(workspace: &Path, paths: &[PathBuf]) -> Option<u64> {
    let mut total = 0u64;
    for path in paths {
        total = total.saturating_add(count_file_lines(
            &workspace.join(path),
            MAX_CHANGE_FILE_BYTES,
        )?);
    }
    Some(total)
}

fn untracked_additions(workspace: &Path) -> Option<u64> {
    let bytes = run_git(
        workspace,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?;
    let paths = nul_paths(&bytes)?;
    count_paths(workspace, &paths)
}

fn tracked_additions(workspace: &Path) -> Option<u64> {
    let bytes = run_git(workspace, &["ls-files", "-z"])?;
    let paths = nul_paths(&bytes)?;
    count_paths(workspace, &paths)
}

/// Uncached tracked-plus-untracked line counts. Tracked changes use
/// `git diff --numstat HEAD --`; binary files contribute zero. An unborn HEAD
/// falls back to counting tracked and untracked files as additions. Missing Git,
/// timeouts, oversized output, or nonzero exits return `None`, so counts are
/// omitted while the filesystem branch reader keeps working.
pub fn git_changes_uncached(workspace: &Path) -> Option<GitChanges> {
    let (added, removed) = match run_git(
        workspace,
        &[
            "diff",
            "--numstat",
            "--no-ext-diff",
            "--no-textconv",
            "HEAD",
            "--",
        ],
    ) {
        Some(bytes) => parse_numstat(&bytes)?,
        None => {
            let status = git_status(workspace)?;
            if !status.unborn {
                return None;
            }
            (tracked_additions(workspace)?, 0)
        }
    };
    let added = added.saturating_add(untracked_additions(workspace)?);
    Some(GitChanges {
        added,
        removed,
        dirty: added > 0 || removed > 0,
    })
}

/// Cached change counts with a 750 ms per-workspace TTL so footer redraws do not
/// spawn Git every frame. The timestamp is injectable for cache tests.
#[doc(hidden)]
pub fn git_changes_at(workspace: &Path, now: Instant) -> Option<GitChanges> {
    let key = workspace.to_path_buf();
    if let Ok(cache) = changes_cache().lock()
        && let Some((stamp, changes)) = cache.get(&key)
        && now.saturating_duration_since(*stamp) < GIT_CHANGES_TTL
    {
        return Some(*changes);
    }
    let changes = git_changes_uncached(workspace)?;
    if let Ok(mut cache) = changes_cache().lock() {
        if cache.len() >= MAX_CHANGES_CACHE {
            cache.retain(|_, (stamp, _)| now.saturating_duration_since(*stamp) < GIT_CHANGES_TTL);
            if cache.len() >= MAX_CHANGES_CACHE {
                cache.clear();
            }
        }
        cache.insert(key, (now, changes));
    }
    Some(changes)
}

pub fn git_changes(workspace: &Path) -> Option<GitChanges> {
    git_changes_at(workspace, Instant::now())
}

static STATUS_CACHE: OnceLock<Mutex<std::collections::HashMap<PathBuf, (Instant, GitStatus)>>> =
    OnceLock::new();

fn status_cache() -> &'static Mutex<std::collections::HashMap<PathBuf, (Instant, GitStatus)>> {
    STATUS_CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// Cached branch/dirty metadata. `dirty_scan` walks the workspace, so doing it
/// on every scroll frame made the footer dominate redraw time.
#[doc(hidden)]
pub fn git_status_at(workspace: &Path, now: Instant) -> Option<GitStatus> {
    let key = workspace.to_path_buf();
    if let Ok(cache) = status_cache().lock()
        && let Some((stamp, status)) = cache.get(&key)
        && now.saturating_duration_since(*stamp) < GIT_CHANGES_TTL
    {
        return Some(status.clone());
    }
    let status = git_status_uncached(workspace)?;
    if let Ok(mut cache) = status_cache().lock() {
        if cache.len() >= 32 {
            cache.retain(|_, (stamp, _)| now.saturating_duration_since(*stamp) < GIT_CHANGES_TTL);
            if cache.len() >= 32 {
                cache.clear();
            }
        }
        cache.insert(key, (now, status.clone()));
    }
    Some(status)
}

pub fn git_status(workspace: &Path) -> Option<GitStatus> {
    git_status_at(workspace, Instant::now())
}

/// Bounded Git metadata read directly from `.git` files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitStatus {
    pub branch: String,
    pub detached: bool,
    pub unborn: bool,
    pub dirty: bool,
    pub changes: usize,
}
impl GitStatus {
    pub fn display(&self) -> String {
        let mut text = format!("git {}", self.branch);
        if self.unborn {
            text.push_str(" (unborn)");
        }
        if self.dirty {
            text.push('*');
            if self.changes > 0 {
                text.push_str(&format!(" +{}", self.changes.min(MAX_CHANGES)));
            }
        }
        text
    }
}

/// Read Git branch, detached/unborn state, and a conservative dirty count.
/// There is no subprocess, no index write, and no network. Malformed files fail
/// closed. Dirty detection compares working-tree mtimes with the index mtime;
/// it may miss edits with preserved timestamps but never guesses a branch.
pub fn git_status_uncached(workspace: &Path) -> Option<GitStatus> {
    let git_dir = resolve_git_dir(workspace)?;
    let common = common_git_dir(&git_dir)?;
    let head = read_bounded(&git_dir.join("HEAD"), MAX_GIT_TEXT_BYTES)?;
    let head = head.trim();
    let (branch, detached, unborn) = if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        if !valid_ref(reference) {
            return None;
        }
        let branch = reference.strip_prefix("refs/heads/")?;
        if branch.is_empty()
            || branch.len() > MAX_BRANCH_BYTES
            || branch.chars().any(char::is_control)
        {
            return None;
        }
        (
            branch.to_owned(),
            false,
            !ref_exists(&git_dir, &common, reference),
        )
    } else if (head.len() == 40 || head.len() == 64)
        && head.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        (head[..7].to_ascii_lowercase(), true, false)
    } else {
        return None;
    };
    let (changes, dirty) = dirty_scan(workspace, &git_dir).unwrap_or((0, false));
    Some(GitStatus {
        branch,
        detached,
        unborn,
        dirty,
        changes,
    })
}
