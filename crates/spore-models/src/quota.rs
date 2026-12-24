//! Bounded provider quota-window requests for stored accounts.
//!
//! Parsing is deliberately small: a provider can only fill the three public
//! windows, and every failure maps to a fixed label with no provider text.

use crate::{
    auth::{Credential, now},
    http::Kind,
};
use reqwest::{Client, RequestBuilder, Url};
use serde_json::Value;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const CODEX_USAGE: &str = "https://chatgpt.com/backend-api/wham/usage";
const CLAUDE_PROFILE: &str = "https://api.anthropic.com/api/oauth/profile";
const CLAUDE_USAGE: &str = "https://api.anthropic.com/api/oauth/usage";
const OPENCODE_GO_USAGE: &str = "https://opencode.ai/inference/go/v1/usage";
/// Command Code reports its 5-hour and weekly windows next to its credit balance.
const COMMANDCODE_CREDITS: &str = "https://api.commandcode.ai/v1/billing/credits";
const MAX_BODY_BYTES: usize = 64 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// One provider-reported quota window. A zero reset time means unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuotaWindow {
    pub remaining_percent: u8,
    pub resets_at: u64,
}

/// The quota windows Spore can display. Missing windows are not errors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AccountQuota {
    pub five_hour: Option<QuotaWindow>,
    pub weekly: Option<QuotaWindow>,
    pub monthly: Option<QuotaWindow>,
}

#[derive(Debug, thiserror::Error)]
pub enum QuotaError {
    #[error("quota endpoint is unavailable")]
    Unavailable,
    #[error("quota request was cancelled")]
    Cancelled,
    #[error("quota request failed: network error")]
    Network,
    #[error("quota request failed with HTTP status {0}")]
    Http(u16),
    #[error("quota response is invalid")]
    Invalid,
}

#[derive(Clone)]
pub struct QuotaClient {
    codex: Url,
    claude: Url,
    opencode_go: Url,
    commandcode: Url,
    claude_profile: Url,
    client: Client,
}

impl QuotaClient {
    pub fn new() -> Self {
        Self::with_endpoints(
            CODEX_USAGE,
            CLAUDE_USAGE,
            OPENCODE_GO_USAGE,
            COMMANDCODE_CREDITS,
        )
        .expect("static quota endpoints are valid")
    }

    fn with_endpoints(
        codex: &str,
        claude: &str,
        opencode_go: &str,
        commandcode: &str,
    ) -> Result<Self, QuotaError> {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|_| QuotaError::Unavailable)?;
        Ok(Self {
            codex: Url::parse(codex).map_err(|_| QuotaError::Unavailable)?,
            claude: Url::parse(claude).map_err(|_| QuotaError::Unavailable)?,
            opencode_go: Url::parse(opencode_go).map_err(|_| QuotaError::Unavailable)?,
            commandcode: Url::parse(commandcode).map_err(|_| QuotaError::Unavailable)?,
            claude_profile: Url::parse(CLAUDE_PROFILE).map_err(|_| QuotaError::Unavailable)?,
            client,
        })
    }

    pub async fn fetch(
        &self,
        kind: Kind,
        credential: &Credential,
        cancel: CancellationToken,
    ) -> Result<AccountQuota, QuotaError> {
        if cancel.is_cancelled() {
            return Err(QuotaError::Cancelled);
        }
        match (kind, credential) {
            (
                Kind::Codex,
                Credential::OAuth {
                    access, account_id, ..
                },
            ) => {
                let mut request = self
                    .client
                    .get(self.codex.clone())
                    .bearer_auth(access.expose())
                    .header("accept", "application/json")
                    .header("originator", "spore");
                if let Some(account_id) = account_id {
                    request = request.header("chatgpt-account-id", account_id);
                }
                let body = self.send(request, cancel).await?;
                parse_codex(&body, now())
            }
            (Kind::Claude, Credential::OAuth { access, .. }) => {
                let request = self
                    .client
                    .get(self.claude.clone())
                    .bearer_auth(access.expose())
                    .header("anthropic-beta", "oauth-2025-04-20")
                    .header("accept", "application/json");
                let body = self.send(request, cancel).await?;
                parse_claude(&body)
            }
            (Kind::OpenCodeGo, Credential::OAuth { access, .. }) => {
                let request = self
                    .client
                    .get(self.opencode_go.clone())
                    .bearer_auth(access.expose())
                    .header("accept", "application/json");
                let body = self.send(request, cancel).await?;
                parse_opencode_go(&body)
            }
            (Kind::OpenCodeGo, Credential::ApiKey { key }) => {
                let request = self
                    .client
                    .get(self.opencode_go.clone())
                    .bearer_auth(key.expose())
                    .header("accept", "application/json");
                let body = self.send(request, cancel).await?;
                parse_opencode_go(&body)
            }
            (Kind::CommandCode | Kind::CommandCodeSub, Credential::ApiKey { key }) => {
                let request = self
                    .client
                    .get(self.commandcode.clone())
                    .header("x-api-key", key.expose())
                    .header("accept", "application/json");
                let body = self.send(request, cancel).await?;
                parse_commandcode(&body)
            }
            _ => Ok(AccountQuota::default()),
        }
    }

    /// Email of a Claude subscription account. Other providers return `None`.
    pub async fn profile_email(
        &self,
        kind: Kind,
        credential: &Credential,
        cancel: CancellationToken,
    ) -> Option<String> {
        let (Kind::Claude, Credential::OAuth { access, .. }) = (kind, credential) else {
            return None;
        };
        let request = self
            .client
            .get(self.claude_profile.clone())
            .bearer_auth(access.expose())
            .header("anthropic-beta", "oauth-2025-04-20")
            .header("accept", "application/json");
        let body = self.send(request, cancel).await.ok()?;
        let value: serde_json::Value = serde_json::from_slice(&body).ok()?;
        let email = value["account"]["email"]
            .as_str()
            .or_else(|| value["account"]["email_address"].as_str())?;
        crate::auth::valid_email(email).then(|| email.to_owned())
    }

    async fn send(
        &self,
        request: RequestBuilder,
        cancel: CancellationToken,
    ) -> Result<Vec<u8>, QuotaError> {
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(QuotaError::Cancelled),
            response = request.send() => response.map_err(|_| QuotaError::Network)?,
        };
        let status = response.status();
        if !status.is_success() {
            return Err(QuotaError::Http(status.as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_BODY_BYTES as u64)
        {
            return Err(QuotaError::Invalid);
        }
        let mut response = response;
        let mut body = Vec::new();
        loop {
            let chunk = tokio::select! {
                _ = cancel.cancelled() => return Err(QuotaError::Cancelled),
                chunk = response.chunk() => chunk.map_err(|_| QuotaError::Network)?,
            };
            let Some(chunk) = chunk else {
                break;
            };
            if chunk.len() > MAX_BODY_BYTES.saturating_sub(body.len()) {
                return Err(QuotaError::Invalid);
            }
            body.extend_from_slice(&chunk);
        }
        if cancel.is_cancelled() {
            return Err(QuotaError::Cancelled);
        }
        Ok(body)
    }
}

impl Default for QuotaClient {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowSlot {
    FiveHour,
    Weekly,
    Monthly,
}

fn set_window(quota: &mut AccountQuota, slot: WindowSlot, window: QuotaWindow) {
    match slot {
        WindowSlot::FiveHour => quota.five_hour = Some(window),
        WindowSlot::Weekly => quota.weekly = Some(window),
        WindowSlot::Monthly => quota.monthly = Some(window),
    }
}

fn remaining_from_used(used: f64) -> u8 {
    (100.0 - used).round().clamp(0.0, 100.0) as u8
}

fn codex_slot(seconds: u64) -> Option<WindowSlot> {
    match seconds {
        0..=21_600 => Some(WindowSlot::FiveHour),
        518_400..=2_419_199 => Some(WindowSlot::Weekly),
        2_419_200.. => Some(WindowSlot::Monthly),
        _ => None,
    }
}

fn codex_window(value: &Value, now: u64) -> Option<QuotaWindow> {
    let used = value.get("used_percent")?.as_f64()?;
    if !used.is_finite() {
        return None;
    }
    let reset_at = value.get("reset_at").and_then(Value::as_u64).unwrap_or(0);
    let resets_at = if reset_at > 0 {
        reset_at
    } else {
        match value.get("reset_after_seconds").and_then(Value::as_u64) {
            Some(seconds) if seconds > 0 => now.saturating_add(seconds),
            _ => 0,
        }
    };
    Some(QuotaWindow {
        remaining_percent: remaining_from_used(used),
        resets_at,
    })
}

fn parse_codex(body: &[u8], now: u64) -> Result<AccountQuota, QuotaError> {
    let value: Value = serde_json::from_slice(body).map_err(|_| QuotaError::Invalid)?;
    let mut quota = AccountQuota::default();
    let Some(rate_limit) = value.get("rate_limit") else {
        return Ok(quota);
    };
    for (key, fallback) in [
        ("primary_window", WindowSlot::FiveHour),
        ("secondary_window", WindowSlot::Weekly),
    ] {
        let Some(window) = rate_limit.get(key) else {
            continue;
        };
        let Some(parsed) = codex_window(window, now) else {
            continue;
        };
        let slot = window
            .get("limit_window_seconds")
            .and_then(Value::as_u64)
            .and_then(codex_slot)
            .unwrap_or(fallback);
        set_window(&mut quota, slot, parsed);
    }
    Ok(quota)
}

fn parse_claude(body: &[u8]) -> Result<AccountQuota, QuotaError> {
    let value: Value = serde_json::from_slice(body).map_err(|_| QuotaError::Invalid)?;
    let mut quota = AccountQuota::default();
    let Some(limits) = value.get("limits").and_then(Value::as_array) else {
        return Ok(quota);
    };
    for limit in limits {
        let Some(kind) = limit.get("kind").and_then(Value::as_str) else {
            continue;
        };
        let slot = match kind {
            "session" => WindowSlot::FiveHour,
            "weekly_all" => WindowSlot::Weekly,
            "monthly" | "monthly_all" => WindowSlot::Monthly,
            _ => continue,
        };
        let Some(percent) = limit.get("percent").and_then(Value::as_f64) else {
            continue;
        };
        if !percent.is_finite() || percent < 0.0 {
            continue;
        }
        let resets_at = limit
            .get("resets_at")
            .and_then(Value::as_str)
            .and_then(parse_iso8601)
            .unwrap_or(0);
        set_window(
            &mut quota,
            slot,
            QuotaWindow {
                remaining_percent: remaining_from_used(percent),
                resets_at,
            },
        );
    }
    Ok(quota)
}

fn parse_opencode_go(body: &[u8]) -> Result<AccountQuota, QuotaError> {
    let value: Value = serde_json::from_slice(body).map_err(|_| QuotaError::Invalid)?;
    let mut quota = AccountQuota::default();
    let Some(usage) = value.get("usage") else {
        return Ok(quota);
    };
    for (key, slot) in [
        ("rolling", WindowSlot::FiveHour),
        ("weekly", WindowSlot::Weekly),
        ("monthly", WindowSlot::Monthly),
    ] {
        if let Some(window) = usage.get(key).and_then(opencode_window) {
            set_window(&mut quota, slot, window);
        }
    }
    Ok(quota)
}

fn parse_commandcode(body: &[u8]) -> Result<AccountQuota, QuotaError> {
    let value: Value = serde_json::from_slice(body).map_err(|_| QuotaError::Invalid)?;
    let mut quota = AccountQuota::default();
    let Some(limits) = value.get("windowLimits") else {
        return Ok(quota);
    };
    for (key, slot) in [
        ("fiveHour", WindowSlot::FiveHour),
        ("weekly", WindowSlot::Weekly),
    ] {
        if let Some(window) = limits.get(key).and_then(commandcode_window) {
            set_window(&mut quota, slot, window);
        }
    }
    Ok(quota)
}

/// `used` and `cap` count the window, and `resetAt` is epoch milliseconds.
fn commandcode_window(value: &Value) -> Option<QuotaWindow> {
    let used = value.get("used")?.as_f64()?;
    let cap = value.get("cap")?.as_f64()?;
    if !used.is_finite() || !cap.is_finite() || used < 0.0 || cap <= 0.0 {
        return None;
    }
    let percent = (used / cap * 100.0).min(100.0);
    let resets_at = value
        .get("resetAt")
        .and_then(Value::as_f64)
        .filter(|millis| *millis > 0.0)
        .map(|millis| (millis / 1000.0) as u64)
        .unwrap_or(0);
    Some(QuotaWindow {
        remaining_percent: remaining_from_used(percent),
        resets_at,
    })
}

fn opencode_window(value: &Value) -> Option<QuotaWindow> {
    let rate_limited = value.get("status").and_then(Value::as_str) == Some("rate-limited");
    let remaining_percent = if rate_limited {
        0
    } else {
        let percent = value.get("percent")?.as_f64()?;
        if !percent.is_finite() || percent < 0.0 {
            return None;
        }
        remaining_from_used(percent)
    };
    let resets_at = value
        .get("resetsAt")
        .and_then(Value::as_str)
        .and_then(parse_iso8601)
        .unwrap_or(0);
    Some(QuotaWindow {
        remaining_percent,
        resets_at,
    })
}

/// Parse `YYYY-MM-DDTHH:MM:SS[.fff]Z` in UTC. Anything outside that shape is
/// rejected instead of being partially consumed.
fn parse_iso8601(value: &str) -> Option<u64> {
    let bytes = value.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year = digits(&bytes[0..4])?;
    let month = digits(&bytes[5..7])?;
    let day = digits(&bytes[8..10])?;
    let hour = digits(&bytes[11..13])?;
    let minute = digits(&bytes[14..16])?;
    let second = digits(&bytes[17..19])?;
    let end = if bytes.get(19) == Some(&b'.') {
        let start = 20;
        let mut end = start;
        while bytes.get(end).is_some_and(|byte| byte.is_ascii_digit()) {
            end += 1;
        }
        if end == start || end - start > 9 {
            return None;
        }
        end
    } else {
        19
    };
    if bytes.get(end) != Some(&b'Z') || end + 1 != bytes.len() {
        return None;
    }
    if year == 0
        || !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let days = days_from_civil(year as i64, month as i64, day as i64);
    let seconds = days
        .checked_mul(86_400)?
        .checked_add((hour * 3_600 + minute * 60 + second) as i64)?;
    u64::try_from(seconds).ok()
}

fn digits(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() {
        return None;
    }
    let mut value = 0u64;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u64::from(byte - b'0'))?;
    }
    Some(value)
}

fn is_leap_year(year: u64) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn days_in_month(year: u64, month: u64) -> u64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{Secret, now};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        task::JoinHandle,
    };

    fn oauth(access: &str, account_id: Option<&str>) -> Credential {
        Credential::OAuth {
            access: Secret::new(access),
            refresh: Secret::new("refresh-secret"),
            expires_at: 0,
            account_id: account_id.map(str::to_owned),
            org_id: None,
        }
    }

    pub(super) fn client_for(endpoint: &str) -> QuotaClient {
        QuotaClient::with_endpoints(endpoint, endpoint, endpoint, endpoint).unwrap()
    }

    pub(super) struct Reply {
        status: u16,
        headers: Vec<(&'static str, String)>,
        body: Vec<u8>,
    }

    impl Reply {
        pub(super) fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body: body.into(),
            }
        }

        fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
            self.headers.push((name, value.into()));
            self
        }
    }

    async fn read_request(socket: &mut TcpStream) -> String {
        let mut request = Vec::new();
        let mut buffer = [0u8; 1024];
        loop {
            let read = socket.read(&mut buffer).await.unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&request).into_owned()
    }

    pub(super) async fn serve(reply: Reply) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let endpoint = format!("http://{}/usage", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            let mut response = format!("HTTP/1.1 {} X\r\n", reply.status);
            for (name, value) in &reply.headers {
                response.push_str(&format!("{name}: {value}\r\n"));
            }
            response.push_str(&format!(
                "Content-Length: {}\r\nConnection: close\r\n\r\n",
                reply.body.len()
            ));
            let mut bytes = response.into_bytes();
            bytes.extend_from_slice(&reply.body);
            let _ = socket.write_all(&bytes).await;
            request
        });
        (endpoint, task)
    }

    #[test]
    fn production_endpoints_are_fixed_and_https() {
        let client = QuotaClient::new();
        assert_eq!(client.codex.as_str(), CODEX_USAGE);
        assert_eq!(client.claude.as_str(), CLAUDE_USAGE);
        assert_eq!(client.opencode_go.as_str(), OPENCODE_GO_USAGE);
        assert_eq!(client.commandcode.as_str(), COMMANDCODE_CREDITS);
        for url in [
            &client.codex,
            &client.claude,
            &client.opencode_go,
            &client.commandcode,
        ] {
            assert_eq!(url.scheme(), "https");
        }
    }

    #[tokio::test]
    async fn codex_fetches_windows_and_sends_headers() {
        let body = r#"{
            "rate_limit": {
                "primary_window": {
                    "used_percent": 5,
                    "limit_window_seconds": 18000,
                    "reset_after_seconds": 60,
                    "reset_at": 1767323045
                },
                "secondary_window": {
                    "used_percent": 80,
                    "limit_window_seconds": 604800,
                    "reset_after_seconds": 120,
                    "reset_at": 0
                }
            },
            "additional_rate_limits": [
                {"used_percent": 99, "limit_window_seconds": 2592000, "reset_at": 99}
            ]
        }"#;
        let (endpoint, task) = serve(Reply::new(200, body)).await;
        let before = now();
        let quota = client_for(&endpoint)
            .fetch(
                Kind::Codex,
                &oauth("codex-token", Some("account-123")),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let after = now();
        assert_eq!(
            quota.five_hour,
            Some(QuotaWindow {
                remaining_percent: 95,
                resets_at: 1_767_323_045
            })
        );
        let weekly = quota.weekly.unwrap();
        assert_eq!(weekly.remaining_percent, 20);
        assert!((before + 120..=after + 120).contains(&weekly.resets_at));
        assert!(quota.monthly.is_none());

        let request = task.await.unwrap().to_ascii_lowercase();
        assert!(request.contains("authorization: bearer codex-token"));
        assert!(request.contains("chatgpt-account-id: account-123"));
        assert!(request.contains("originator: spore"));
        assert!(request.contains("accept: application/json"));
    }

    #[test]
    fn codex_parser_classifies_and_clamps() {
        let body = br#"{"rate_limit":{
            "primary_window":{"used_percent":100,"limit_window_seconds":2592000,"reset_at":7,"reset_after_seconds":100},
            "secondary_window":{"used_percent":-5,"limit_window_seconds":30000,"reset_at":0,"reset_after_seconds":30}
        }}"#;
        let quota = parse_codex(body, 1_000).unwrap();
        assert_eq!(
            quota.monthly,
            Some(QuotaWindow {
                remaining_percent: 0,
                resets_at: 7
            })
        );
        assert_eq!(
            quota.weekly,
            Some(QuotaWindow {
                remaining_percent: 100,
                resets_at: 1_030
            })
        );
        assert!(quota.five_hour.is_none());

        let fallback = parse_codex(
            br#"{"rate_limit":{"primary_window":{"used_percent":25},"secondary_window":{"used_percent":75}}}"#,
            10,
        )
        .unwrap();
        assert_eq!(
            fallback.five_hour,
            Some(QuotaWindow {
                remaining_percent: 75,
                resets_at: 0
            })
        );
        assert_eq!(
            fallback.weekly,
            Some(QuotaWindow {
                remaining_percent: 25,
                resets_at: 0
            })
        );
    }

    #[test]
    fn codex_window_slots_use_bounded_seconds() {
        assert_eq!(codex_slot(0), Some(WindowSlot::FiveHour));
        assert_eq!(codex_slot(21_600), Some(WindowSlot::FiveHour));
        assert_eq!(codex_slot(21_601), None);
        assert_eq!(codex_slot(518_400), Some(WindowSlot::Weekly));
        assert_eq!(codex_slot(2_419_199), Some(WindowSlot::Weekly));
        assert_eq!(codex_slot(2_419_200), Some(WindowSlot::Monthly));
    }

    #[tokio::test]
    async fn claude_fetches_limits_and_sends_headers() {
        let body = r#"{"limits":[
            {"kind":"session","percent":12.5,"resets_at":"2026-01-02T03:04:05Z"},
            {"kind":"weekly_all","percent":100,"resets_at":"2026-01-03T00:00:00.123Z"},
            {"kind":"monthly_all","percent":50,"resets_at":"not-a-date"},
            {"kind":"session","percent":-1,"resets_at":"2026-01-02T03:04:05Z"},
            {"kind":"monthly","resets_at":"2026-01-02T03:04:05Z"},
            {"kind":"unknown","percent":0,"resets_at":"2026-01-02T03:04:05Z"}
        ]}"#;
        let (endpoint, task) = serve(Reply::new(200, body)).await;
        let quota = client_for(&endpoint)
            .fetch(
                Kind::Claude,
                &oauth("claude-token", None),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            quota.five_hour,
            Some(QuotaWindow {
                remaining_percent: 88,
                resets_at: 1_767_323_045
            })
        );
        assert_eq!(
            quota.weekly,
            Some(QuotaWindow {
                remaining_percent: 0,
                resets_at: 1_767_398_400
            })
        );
        assert_eq!(
            quota.monthly,
            Some(QuotaWindow {
                remaining_percent: 50,
                resets_at: 0
            })
        );

        let request = task.await.unwrap().to_ascii_lowercase();
        assert!(request.contains("authorization: bearer claude-token"));
        assert!(request.contains("anthropic-beta: oauth-2025-04-20"));
        assert!(request.contains("accept: application/json"));
    }

    #[test]
    fn iso8601_parser_accepts_bounded_utc_timestamps() {
        assert_eq!(parse_iso8601("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601("2026-01-02T03:04:05Z"), Some(1_767_323_045));
        assert_eq!(parse_iso8601("2024-02-29T23:59:59Z"), Some(1_709_251_199));
        assert_eq!(
            parse_iso8601("2026-01-02T03:04:05.123456789Z"),
            Some(1_767_323_045)
        );
        for invalid in [
            "",
            "2026-02-29T00:00:00Z",
            "2026-01-02T03:04:05",
            "2026-01-02T03:04:05+00:00",
            "2026-01-02T03:04:05.Z",
            "2026-01-02T03:04:05.1234567890Z",
            "2026-13-02T03:04:05Z",
            "0000-01-01T00:00:00Z",
        ] {
            assert_eq!(parse_iso8601(invalid), None, "{invalid}");
        }
    }

    #[tokio::test]
    async fn opencode_go_fetches_usage_with_oauth() {
        let body = r#"{"usage":{
            "rolling":{"status":"ok","percent":30,"resetsAt":"2026-01-02T03:04:05Z"},
            "weekly":{"status":"ok","percent":100,"resetsAt":"2026-01-03T00:00:00Z"},
            "monthly":{"status":"ok","percent":50,"resetsAt":"bad"}
        }}"#;
        let (endpoint, task) = serve(Reply::new(200, body)).await;
        let quota = client_for(&endpoint)
            .fetch(
                Kind::OpenCodeGo,
                &oauth("go-token", None),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            quota,
            AccountQuota {
                five_hour: Some(QuotaWindow {
                    remaining_percent: 70,
                    resets_at: 1_767_323_045
                }),
                weekly: Some(QuotaWindow {
                    remaining_percent: 0,
                    resets_at: 1_767_398_400
                }),
                monthly: Some(QuotaWindow {
                    remaining_percent: 50,
                    resets_at: 0
                }),
            }
        );
        let request = task.await.unwrap().to_ascii_lowercase();
        assert!(request.contains("authorization: bearer go-token"));
    }

    #[tokio::test]
    async fn opencode_go_api_key_and_rate_limit() {
        let body =
            r#"{"usage":{"rolling":{"status":"rate-limited","resetsAt":"2026-01-02T03:04:05Z"}}}"#;
        let (endpoint, task) = serve(Reply::new(200, body)).await;
        let quota = client_for(&endpoint)
            .fetch(
                Kind::OpenCodeGo,
                &Credential::api_key("go-key"),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            quota,
            AccountQuota {
                five_hour: Some(QuotaWindow {
                    remaining_percent: 0,
                    resets_at: 1_767_323_045
                }),
                weekly: None,
                monthly: None,
            }
        );
        let request = task.await.unwrap().to_ascii_lowercase();
        assert!(request.contains("authorization: bearer go-key"));
    }

    #[tokio::test]
    async fn unsupported_routes_and_credentials_are_empty() {
        let client = client_for("http://127.0.0.1:9/usage");
        let cancel = CancellationToken::new();
        for (kind, credential) in [
            (Kind::Codex, Credential::api_key("key")),
            (Kind::Claude, Credential::api_key("key")),
            (Kind::OpenAi, oauth("token", None)),
            (Kind::Anthropic, oauth("token", None)),
            (Kind::OpenCode, oauth("token", None)),
        ] {
            assert_eq!(
                client
                    .fetch(kind, &credential, cancel.clone())
                    .await
                    .unwrap(),
                AccountQuota::default()
            );
        }
    }

    #[tokio::test]
    async fn http_failures_are_status_only() {
        for status in [401, 429, 500] {
            let (endpoint, task) = serve(Reply::new(status, "")).await;
            let error = client_for(&endpoint)
                .fetch(Kind::Codex, &oauth("token", None), CancellationToken::new())
                .await
                .unwrap_err();
            assert!(matches!(error, QuotaError::Http(code) if code == status));
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let (endpoint, task) =
            serve(Reply::new(302, "").header("Location", "http://127.0.0.1:9/elsewhere")).await;
        let error = client_for(&endpoint)
            .fetch(
                Kind::Claude,
                &oauth("token", None),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, QuotaError::Http(302)));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn malformed_and_oversized_bodies_are_invalid() {
        let (endpoint, task) = serve(Reply::new(200, "not json")).await;
        let error = client_for(&endpoint)
            .fetch(
                Kind::Claude,
                &oauth("token", None),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, QuotaError::Invalid));
        task.await.unwrap();

        let oversized = vec![b'x'; MAX_BODY_BYTES + 1];
        let (endpoint, task) = serve(Reply::new(200, oversized)).await;
        let error = client_for(&endpoint)
            .fetch(
                Kind::OpenCodeGo,
                &oauth("token", None),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, QuotaError::Invalid));
        task.abort();
    }

    #[tokio::test]
    async fn cancellation_stops_an_in_flight_request() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let endpoint = format!("http://{}/usage", listener.local_addr().unwrap());
        let (started, waiting) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            let _ = started.send(());
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let client = client_for(&endpoint);
        let cancel = CancellationToken::new();
        let child = cancel.clone();
        let credential = oauth("token", None);
        let fetch =
            tokio::spawn(async move { client.fetch(Kind::Claude, &credential, child).await });
        waiting.await.unwrap();
        cancel.cancel();
        let error = fetch.await.unwrap().unwrap_err();
        assert!(matches!(error, QuotaError::Cancelled));
        task.abort();
    }

    #[tokio::test]
    async fn errors_never_include_secret_text() {
        const SECRET: &str = "sk-super-secret-token";

        let (endpoint, task) = serve(Reply::new(500, format!(r#"{{"error":"{SECRET}"}}"#))).await;
        let credential = oauth(SECRET, Some("account-1"));
        let error = client_for(&endpoint)
            .fetch(Kind::Codex, &credential, CancellationToken::new())
            .await
            .unwrap_err();
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains(SECRET));
            assert!(!text.contains("refresh-secret"));
            assert!(!text.contains(&endpoint));
        }
        task.await.unwrap();

        let (endpoint, task) = serve(Reply::new(200, format!("not json {SECRET}"))).await;
        let error = client_for(&endpoint)
            .fetch(Kind::Claude, &credential, CancellationToken::new())
            .await
            .unwrap_err();
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains(SECRET));
            assert!(!text.contains(&endpoint));
        }
        task.await.unwrap();

        let error = client_for("http://user:password@127.0.0.1:9/usage")
            .fetch(Kind::Claude, &oauth(SECRET, None), CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(error, QuotaError::Network));
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains("password"));
            assert!(!text.contains(SECRET));
        }
    }
}

#[cfg(test)]
mod commandcode_tests {
    use super::tests::{Reply, client_for, serve};
    use super::*;

    #[tokio::test]
    async fn commandcode_reads_the_five_hour_and_weekly_windows() {
        let body = r#"{"credits":{"monthlyCredits":10,"purchasedCredits":0,"freeCredits":0},
            "windowLimits":{
                "fiveHour":{"used":25,"cap":100,"resetAt":1767323045000},
                "weekly":{"used":100,"cap":100,"resetAt":1768000000000}}}"#;
        let (endpoint, task) = serve(Reply::new(200, body)).await;
        let quota = client_for(&endpoint)
            .fetch(
                Kind::CommandCode,
                &Credential::api_key("cc-key"),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            quota,
            AccountQuota {
                five_hour: Some(QuotaWindow {
                    remaining_percent: 75,
                    resets_at: 1_767_323_045,
                }),
                weekly: Some(QuotaWindow {
                    remaining_percent: 0,
                    resets_at: 1_768_000_000,
                }),
                monthly: None,
            }
        );
        let request = task.await.unwrap();
        assert!(request.contains("x-api-key: cc-key"), "{request}");
    }

    #[tokio::test]
    async fn commandcode_without_a_window_or_with_a_zero_cap_reports_nothing() {
        for body in [
            r#"{"credits":{"monthlyCredits":10}}"#,
            r#"{"windowLimits":{"fiveHour":{"used":3,"cap":0}}}"#,
            r#"{"windowLimits":{"fiveHour":{"used":"3","cap":100}}}"#,
        ] {
            let (endpoint, task) = serve(Reply::new(200, body)).await;
            let quota = client_for(&endpoint)
                .fetch(
                    Kind::CommandCodeSub,
                    &Credential::api_key("k"),
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            assert_eq!(quota, AccountQuota::default(), "{body}");
            let _ = task.await;
        }
    }

    #[tokio::test]
    async fn a_rejected_credit_request_is_an_http_error() {
        let (endpoint, task) = serve(Reply::new(401, "")).await;
        let error = client_for(&endpoint)
            .fetch(
                Kind::CommandCode,
                &Credential::api_key("k"),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "quota request failed with HTTP status 401"
        );
        let _ = task.await;
    }
}
