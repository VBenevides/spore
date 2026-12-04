//! `/api-proxy status` overlay.
//!
//! The server owns the listener and reports its state as JSON. This panel turns
//! that report into a scannable status card and shows which endpoint family the
//! listener serves, plus a copy-pastable health check. The proxy key itself is
//! never printed; only the command that reads it.

use crate::{
    sanitize,
    theme::{Theme, Token},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};
use serde_json::Value;
use spore_protocol::api_proxy::{Compatibility, Family, family_of, route_family};

/// Field labels share one gutter so values line up.
const LABEL_WIDTH: usize = 21;
/// Below this the panel is more useful as a resize hint than as wrapped text.
const MIN_WIDTH: u16 = 32;
const MIN_HEIGHT: u16 = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Settings {
    port: u64,
    provider_model: String,
    compatibility: String,
    max_body_bytes: u64,
}

impl Settings {
    fn from_value(value: &Value) -> Self {
        let fallback = Self::default();
        Self {
            port: value
                .get("port")
                .and_then(Value::as_u64)
                .unwrap_or(fallback.port),
            provider_model: inline_field(value, "provider_model")
                .unwrap_or(fallback.provider_model),
            compatibility: inline_field(value, "compatibility").unwrap_or(fallback.compatibility),
            max_body_bytes: value
                .get("max_body_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(fallback.max_body_bytes),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            port: 9001,
            provider_model: "current".into(),
            compatibility: "auto".into(),
            max_body_bytes: 16 * 1024 * 1024,
        }
    }
}

struct StatusView {
    enabled: bool,
    host: String,
    port: u64,
    saved: Settings,
    active: Option<Settings>,
    key_file: Option<String>,
}

impl StatusView {
    fn from_value(status: &Value) -> Self {
        let saved = status
            .get("configuration")
            .filter(|value| value.is_object())
            .map(Settings::from_value)
            .unwrap_or_default();
        let enabled = status
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let active = enabled
            .then(|| {
                status
                    .get("active_configuration")
                    .filter(|value| value.is_object())
                    .map(Settings::from_value)
            })
            .flatten();
        let host = status
            .get("host")
            .and_then(Value::as_str)
            .map(inline)
            .filter(|host| !host.is_empty())
            .unwrap_or_else(|| "127.0.0.1".into());
        let port = status
            .get("port")
            .and_then(Value::as_u64)
            .unwrap_or(saved.port);
        let key_file = status
            .get("key_file")
            .and_then(Value::as_str)
            .map(inline)
            .filter(|path| !path.is_empty());
        Self {
            enabled,
            host,
            port,
            saved,
            active,
            key_file,
        }
    }

    /// The values the running listener actually uses. While stopped the saved
    /// configuration is what the next enable will serve.
    fn served(&self) -> &Settings {
        self.active.as_ref().unwrap_or(&self.saved)
    }
}

fn inline(value: &str) -> String {
    sanitize(value)
        .chars()
        .map(|character| match character {
            '\n' | '\t' => ' ',
            other => other,
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn inline_field(value: &Value, field: &str) -> Option<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(inline)
        .filter(|text| !text.is_empty())
}

fn address(host: &str, port: u64) -> String {
    let host = if host.contains(':') && !(host.starts_with('[') && host.ends_with(']')) {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    format!("http://{host}:{port}")
}

pub(crate) fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let rounded = (value * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 {
        format!("{rounded:.0} {}", UNITS[unit])
    } else {
        format!("{rounded:.1} {}", UNITS[unit])
    }
}

fn compact(settings: &Settings) -> String {
    format!(
        "{} · {} · {} · {}",
        settings.compatibility,
        settings.provider_model,
        settings.port,
        human_bytes(settings.max_body_bytes)
    )
}

fn label(text: &'static str, theme: Theme) -> Span<'static> {
    Span::styled(format!("{text:<21}"), theme.style(Token::Muted))
}

fn field(text: &'static str, value: String, token: Token, theme: Theme) -> Line<'static> {
    Line::from(vec![
        label(text, theme),
        Span::styled(value, theme.style(token)),
    ])
}

fn section(title: &'static str, theme: Theme) -> Line<'static> {
    Line::styled(title, theme.style(Token::Cyan).add_modifier(Modifier::BOLD))
}

fn compatibility_line(settings: &Settings, theme: Theme) -> Line<'static> {
    let parsed = Compatibility::parse(&settings.compatibility);
    let mut line = vec![
        label("Compatibility", theme),
        Span::styled(
            settings.compatibility.clone(),
            theme.style(if parsed.is_some() {
                Token::Text
            } else {
                Token::Warning
            }),
        ),
    ];
    if parsed == Some(Compatibility::Auto) {
        line.push(Span::styled(
            " (follows the session route)",
            theme.style(Token::Muted),
        ));
    }
    Line::from(line)
}

/// Endpoint families the listener serves, plus a note when the choice is
/// resolved per request and no session route can be shown yet.
fn endpoint_families(
    view: &StatusView,
    provider: Option<&str>,
) -> (bool, bool, Option<&'static str>) {
    let settings = view.served();
    match Compatibility::parse(&settings.compatibility) {
        Some(Compatibility::Openai) => (true, false, None),
        Some(Compatibility::Anthropic) => (false, true, None),
        Some(Compatibility::Both) => (true, true, None),
        Some(Compatibility::Auto) if settings.provider_model != "current" => {
            let family = route_family(&settings.provider_model);
            (family == Family::Openai, family == Family::Anthropic, None)
        }
        Some(Compatibility::Auto) => match provider.map(inline).filter(|name| !name.is_empty()) {
            Some(provider) => {
                let family = family_of(&provider);
                (family == Family::Openai, family == Family::Anthropic, None)
            }
            None => (
                true,
                true,
                Some(
                    "The session route decides which family is served until a provider is selected.",
                ),
            ),
        },
        None => (
            true,
            true,
            Some("Unknown compatibility; endpoint availability is uncertain."),
        ),
    }
}

fn endpoint_line(method: &'static str, path: &'static str, theme: Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{method:<5}"), theme.style(Token::Muted)),
        Span::styled(path, theme.style(Token::Text)),
    ])
}

fn test_commands(view: &StatusView) -> (String, String) {
    let address = address(&view.host, view.port);
    let key = view
        .key_file
        .as_deref()
        .unwrap_or("<state>/auth/api-proxy.key");
    (
        format!("KEY=$(cat \"{key}\")"),
        format!("curl -sS -H \"Authorization: Bearer $KEY\" {address}/v1/models"),
    )
}

/// The two ready-to-run health-check commands shown in the Test section.
///
/// The value is complete and untruncated: callers can copy it into a shell
/// without printing the key or reconstructing the listener address.
pub fn test_text(status: &serde_json::Value) -> String {
    let view = StatusView::from_value(status);
    let (key, curl) = test_commands(&view);
    format!("{key}\n{curl}")
}

/// Build the scrollable body. Kept separate from the frame so the same content
/// can be checked without a terminal and so width-dependent truncation stays
/// explicit.
pub(crate) fn lines(
    status: &Value,
    provider: Option<&str>,
    width: usize,
    theme: Theme,
) -> Vec<Line<'static>> {
    if let Some(error) = status["error"].as_str() {
        return vec![Line::styled(inline(error), theme.style(Token::Warning))];
    }
    let view = StatusView::from_value(status);
    let width = width.max(1);
    let served = view.served();
    let address = address(&view.host, view.port);
    let (state, state_token) = if view.enabled {
        ("running", Token::Emerald)
    } else {
        ("stopped", Token::Disabled)
    };
    let route = if served.provider_model == "current" {
        match provider.map(inline).filter(|name| !name.is_empty()) {
            Some(provider) => format!("current (session: {provider})"),
            None => "current".into(),
        }
    } else {
        served.provider_model.clone()
    };
    let key_file = match view.key_file.as_deref() {
        Some(path) => crate::components::ellipsize(
            path,
            width.saturating_sub(LABEL_WIDTH).max(1),
            theme.ascii,
        ),
        None => "not reported".into(),
    };

    let mut lines = vec![
        Line::from(vec![
            label("Listener", theme),
            Span::styled(state, theme.style(state_token)),
            Span::styled(" · ", theme.style(Token::Muted)),
            Span::styled(address.clone(), theme.style(Token::Text)),
        ]),
        field("Route", route, Token::Text, theme),
        field(
            "Reasoning",
            inline_field(
                &status[if view.enabled {
                    "active_configuration"
                } else {
                    "configuration"
                }],
                "reasoning_level",
            )
            .unwrap_or_else(|| "default".into()),
            Token::Text,
            theme,
        ),
        compatibility_line(served, theme),
        field(
            "Body limit",
            human_bytes(served.max_body_bytes),
            Token::Text,
            theme,
        ),
        field(
            "Key file",
            key_file,
            if view.key_file.is_some() {
                Token::Text
            } else {
                Token::Disabled
            },
            theme,
        ),
        match view.active.as_ref() {
            Some(active) => field("Active configuration", compact(active), Token::Text, theme),
            None => field(
                "Active configuration",
                "none (listener stopped)".into(),
                Token::Disabled,
                theme,
            ),
        },
        field(
            "Saved configuration",
            compact(&view.saved),
            Token::Text,
            theme,
        ),
    ];
    if view
        .active
        .as_ref()
        .is_some_and(|active| active != &view.saved)
    {
        lines.push(Line::styled(
            "Saved changes apply after /api-proxy disable then enable.",
            theme.style(Token::Warning),
        ));
    }

    lines.push(Line::default());
    lines.push(section("Endpoints", theme));
    let (openai, anthropic, note) = endpoint_families(&view, provider);
    lines.push(endpoint_line("GET", "/v1/models", theme));
    if openai {
        lines.push(endpoint_line("POST", "/v1/chat/completions", theme));
        lines.push(endpoint_line("POST", "/v1/responses", theme));
    }
    if anthropic {
        lines.push(endpoint_line("POST", "/v1/messages", theme));
        lines.push(endpoint_line("POST", "/v1/messages/count_tokens", theme));
    }
    if let Some(note) = note {
        lines.push(Line::styled(note, theme.style(Token::Muted)));
    }

    lines.push(Line::default());
    lines.push(section("Test", theme));
    if !view.enabled {
        lines.push(Line::styled(
            "Start with /api-proxy enable first.",
            theme.style(Token::Warning),
        ));
    }
    let (key_command, curl) = test_commands(&view);
    lines.push(Line::styled(key_command, theme.style(Token::Text)));
    lines.push(Line::styled(curl, theme.style(Token::Text)));
    lines.push(Line::styled(
        "GET /v1/models checks the listener and route without a completion.",
        theme.style(Token::Muted),
    ));
    lines
}

pub fn logs_hit(area: Rect, column: u16, row: u16) -> bool {
    let rect = panel_rect(area);
    column > rect.x
        && column < rect.x + 7
        && row == rect.bottom().saturating_sub(3)
        && rect.width >= MIN_WIDTH + 2
        && rect.height >= MIN_HEIGHT + 2
}

fn panel_rect(area: Rect) -> Rect {
    let width = crate::theme::modal_width(area.width);
    let height = area.height.saturating_sub(2).min(26);
    Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    )
}

/// Metadata only. Never render request bodies or raw provider errors.
///
/// Every row fits the given width. A long error continues on indented lines.
pub fn log_lines(status: &Value, width: usize, theme: Theme) -> Vec<Line<'static>> {
    let width = width.max(MIN_WIDTH as usize);
    let show_model = width >= 72;
    let model_width = width.saturating_sub(55).clamp(10, 30);
    let call_width = if show_model {
        26
    } else {
        width.saturating_sub(27).max(10)
    };
    let header = if show_model {
        format!(
            "{:<8}  {:>9}  {:<call_width$}  {:<model_width$}  {:>4}",
            "UTC time", "Response", "Call", "Model", "HTTP"
        )
    } else {
        format!(
            "{:<8}  {:>9}  {:<call_width$}  {:>4}",
            "UTC time", "Response", "Call", "HTTP"
        )
    };
    let mut rows = vec![
        section("Last 30 calls (newest first)", theme),
        Line::from(header),
    ];
    if let Some(error) = status
        .get("error")
        .or_else(|| status.get("log_error"))
        .and_then(Value::as_str)
    {
        rows.extend(wrapped(&inline(error), width, 4, theme));
    }
    let logs = status["logs"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if logs.is_empty() {
        rows.push(Line::from("No calls recorded."));
    }
    for entry in logs.iter().rev().take(30) {
        let time = entry["time"].as_u64().unwrap_or(0) % 86400;
        let call = crate::components::ellipsize(
            &inline_field(entry, "call").unwrap_or_default(),
            call_width,
            theme.ascii,
        );
        let duration = entry["duration_ms"]
            .as_u64()
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".into());
        let code = entry["status"]
            .as_u64()
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".into());
        let row = if show_model {
            format!(
                "{:02}:{:02}:{:02}  {:>9}  {:<call_width$}  {:<model_width$}  {:>4}",
                time / 3600,
                time / 60 % 60,
                time % 60,
                duration,
                call,
                crate::components::ellipsize(
                    &inline_field(entry, "model").unwrap_or_default(),
                    model_width,
                    theme.ascii,
                ),
                code
            )
        } else {
            format!(
                "{:02}:{:02}:{:02}  {:>9}  {:<call_width$}  {:>4}",
                time / 3600,
                time / 60 % 60,
                time % 60,
                duration,
                call,
                code
            )
        };
        rows.push(Line::from(row));
        if let Some(error) = entry["error"].as_str().map(inline) {
            rows.extend(wrapped(&error, width, 4, theme));
        }
    }
    rows
}

/// Split long text into indented lines that fit the width.
fn wrapped(text: &str, width: usize, indent: usize, theme: Theme) -> Vec<Line<'static>> {
    let available = width.saturating_sub(indent).max(1);
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let extra = usize::from(!current.is_empty());
        if !current.is_empty() && current.chars().count() + extra + word.chars().count() > available
        {
            lines.push(Line::styled(
                format!("{}{}", " ".repeat(indent), current),
                theme.style(Token::Warning),
            ));
            current = String::new();
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.is_empty() {
        lines.push(Line::styled(
            format!("{}{}", " ".repeat(indent), current),
            theme.style(Token::Warning),
        ));
    }
    lines
}

/// Centered status overlay driven by `state.proxy_status` and
/// `state.proxy_scroll`.
pub fn draw(frame: &mut Frame, status: &Value, provider: Option<&str>, scroll: u16, theme: Theme) {
    let rect = panel_rect(frame.area());
    let logs = status["view"] == "logs";
    let title = if logs {
        "API proxy logs"
    } else {
        "API proxy status"
    };
    let inner = crate::components::panel(frame, rect, title, theme, Token::Cyan);
    if inner.width < MIN_WIDTH || inner.height < MIN_HEIGHT {
        frame.render_widget(
            Paragraph::new("Resize terminal. Esc closes.")
                .wrap(Wrap { trim: false })
                .style(theme.style(Token::Muted)),
            inner,
        );
        return;
    }
    let areas = Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).split(inner);
    frame.render_widget(
        Paragraph::new(if logs {
            log_lines(status, usize::from(areas[0].width), theme)
        } else {
            lines(status, provider, usize::from(areas[0].width), theme)
        })
        .wrap(Wrap { trim: false })
        .scroll((scroll, 0))
        .style(theme.surface()),
        areas[0],
    );
    let width = usize::from(areas[1].width);
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled(
                crate::components::ellipsize("L Logs · S Status · Esc close", width, theme.ascii),
                theme.style(Token::Muted),
            ),
            Line::styled(
                crate::components::ellipsize(
                    "Drag to select · Ctrl+C/Y copy · c copy test commands · Up/Down scroll",
                    width,
                    theme.ascii,
                ),
                theme.style(Token::Muted),
            ),
        ]),
        areas[1],
    );
}

#[cfg(test)]
mod tests {
    use super::test_text;
    use serde_json::json;

    #[test]
    fn test_text_uses_the_configured_key_path_and_listener_port() {
        let text = test_text(&json!({
            "host": "127.0.0.1",
            "port": 9123,
            "key_file": "/home/user/.spore/auth/api-proxy.key",
        }));
        let expected = "KEY=$(cat \"/home/user/.spore/auth/api-proxy.key\")\n\
                        curl -sS -H \"Authorization: Bearer $KEY\" \
                        http://127.0.0.1:9123/v1/models";
        assert_eq!(text, expected);
        assert!(!text.ends_with('\n'));
    }

    #[test]
    fn test_text_falls_back_to_the_state_key_path_and_default_host() {
        let text = test_text(&json!({"port": 9001}));
        assert!(text.contains("KEY=$(cat \"<state>/auth/api-proxy.key\")"));
        assert!(text.contains("http://127.0.0.1:9001/v1/models"));
        assert_eq!(text.lines().count(), 2);
    }
}
