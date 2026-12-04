//! Bounded OpenCode Console device-code OAuth core.
//!
//! This module implements the transport-neutral parts needed by a host login
//! flow: starting a device authorization, polling once, and refreshing tokens.
//! It deliberately contains no terminal, server, or ambient-login integration.

use crate::{
    ModelError,
    auth::{Credential, Secret, now},
    http::Kind,
};
use async_trait::async_trait;
use reqwest::{Client, Url};
use serde_json::{Value, json};
use std::{fmt, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

pub const OPENCODE_CONSOLE_URL: &str = "https://opencode.ai/console";
/// Host-side override. The value is validated as an endpoint before use.
pub const OPENCODE_CONSOLE_URL_ENV: &str = "SPORE_OPENCODE_CONSOLE_URL";
/// Compatibility spelling for hosts that already expose the upstream name.
pub const OPENCODE_CONSOLE_URL_ENV_ALIAS: &str = "OPENCODE_CONSOLE_URL";
pub const OPENCODE_CLIENT_ID: &str = "opencode-cli";
pub const DEVICE_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
pub const DEVICE_CODE_PATH: &str = "/auth/device/code";
pub const DEVICE_TOKEN_PATH: &str = "/auth/device/token";
pub const USER_PATH: &str = "/api/user";
pub const ORGS_PATH: &str = "/api/orgs";

/// Responses are bounded before they reach a parser.
pub const MAX_DEVICE_RESPONSE_BYTES: usize = 65_536;
/// A device code is never trusted beyond fifteen minutes.
pub const MAX_DEVICE_CODE_LIFETIME: Duration = Duration::from_secs(900);
pub const MAX_POLL_INTERVAL: Duration = Duration::from_secs(60);
pub const MIN_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Refuse implausible token lifetimes instead of storing a near-permanent secret.
pub const MAX_TOKEN_LIFETIME: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(5);
const SLOW_DOWN_STEP: Duration = Duration::from_secs(5);
const EXPIRY_SKEW: u64 = 60;
const MAX_SECRET_CHARS: usize = 16_384;
const MAX_USER_CODE_CHARS: usize = 256;
const MAX_ACCOUNT_ID_CHARS: usize = 256;
const MAX_VERIFICATION_URL_CHARS: usize = 2_048;
const MAX_ORGS: usize = 64;
const MAX_ORG_NAME_CHARS: usize = 256;

/// A device authorization response. The device code is a secret and is never
/// exposed through `Debug` or an accessor.
#[derive(Clone)]
pub struct DeviceAuthorization {
    device_code: Secret,
    user_code: String,
    verification_uri_complete: String,
    expires_in: Duration,
    interval: Duration,
}
impl DeviceAuthorization {
    /// The short code intended for display.
    pub fn user_code(&self) -> &str {
        &self.user_code
    }
    /// The complete verification URL intended for display.
    pub fn verification_uri_complete(&self) -> &str {
        &self.verification_uri_complete
    }
    pub fn expires_in(&self) -> Duration {
        self.expires_in
    }
    pub fn interval(&self) -> Duration {
        self.interval
    }
    /// RFC 8628 `slow_down`: add five seconds, capped at one minute.
    pub fn slow_down(&mut self) {
        self.interval = self
            .interval
            .saturating_add(SLOW_DOWN_STEP)
            .min(MAX_POLL_INTERVAL);
    }
    fn device_code(&self) -> &str {
        self.device_code.expose()
    }
}
impl fmt::Debug for DeviceAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceAuthorization")
            .field("device_code", &"[REDACTED]")
            .field("user_code", &"[REDACTED]")
            .field("verification_uri_complete", &"[REDACTED]")
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

/// One classified token-endpoint response.
#[derive(Debug)]
pub enum DevicePoll {
    Pending,
    SlowDown,
    Authorized(Credential),
    Expired,
    Denied,
}
impl DevicePoll {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Authorized(_) | Self::Expired | Self::Denied)
    }
}

/// A raw response from an injected device HTTP seam. It deliberately has no
/// `Debug` implementation because its body may contain credentials.
pub struct DeviceHttpResponse {
    status: u16,
    body: Vec<u8>,
}
impl DeviceHttpResponse {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            body: body.into(),
        }
    }
    pub fn status(&self) -> u16 {
        self.status
    }
    pub fn body(&self) -> &[u8] {
        &self.body
    }
}

/// Injectable transport for offline tests and host-specific clients.
///
/// Implementations must not include response bodies in returned errors. The
/// core additionally bounds every response before parsing it.
#[async_trait]
pub trait DeviceHttp: Send + Sync {
    async fn post_json(
        &self,
        url: &Url,
        body: &Value,
        cancel: CancellationToken,
    ) -> Result<DeviceHttpResponse, ModelError>;
    /// Bearer-authenticated JSON GET for account and organization scoping.
    async fn get_json(
        &self,
        url: &Url,
        authorization: &Secret,
        cancel: CancellationToken,
    ) -> Result<DeviceHttpResponse, ModelError>;
}

/// Bounded JSON-over-HTTPS transport used in production.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReqwestDeviceHttp;

impl ReqwestDeviceHttp {
    async fn send(
        request: reqwest::RequestBuilder,
        cancel: CancellationToken,
    ) -> Result<DeviceHttpResponse, ModelError> {
        let mut response = tokio::select! {
            _ = cancel.cancelled() => return Err(ModelError::Cancelled),
            result = request.send() => result.map_err(|_| ModelError::Provider(
                "OpenCode Console transport failed; request details omitted".into()
            ))?,
        };
        if response
            .content_length()
            .is_some_and(|length| length > MAX_DEVICE_RESPONSE_BYTES as u64)
        {
            return Err(ModelError::Provider(
                "OpenCode Console response exceeds the size limit".into(),
            ));
        }
        let mut bytes = Vec::new();
        loop {
            let chunk = tokio::select! {
                _ = cancel.cancelled() => return Err(ModelError::Cancelled),
                result = response.chunk() => result.map_err(|_| ModelError::Provider(
                    "OpenCode Console response transport failed".into()
                ))?,
            };
            let Some(chunk) = chunk else {
                break;
            };
            if bytes.len().saturating_add(chunk.len()) > MAX_DEVICE_RESPONSE_BYTES {
                return Err(ModelError::Provider(
                    "OpenCode Console response exceeds the size limit".into(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(DeviceHttpResponse::new(response.status().as_u16(), bytes))
    }

    fn client() -> Result<Client, ModelError> {
        Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| {
                ModelError::Provider("OpenCode Console client initialization failed".into())
            })
    }
}

#[async_trait]
impl DeviceHttp for ReqwestDeviceHttp {
    async fn post_json(
        &self,
        url: &Url,
        body: &Value,
        cancel: CancellationToken,
    ) -> Result<DeviceHttpResponse, ModelError> {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let request = Self::client()?
            .post(url.clone())
            .header("accept", "application/json")
            .json(body);
        Self::send(request, cancel).await
    }

    async fn get_json(
        &self,
        url: &Url,
        authorization: &Secret,
        cancel: CancellationToken,
    ) -> Result<DeviceHttpResponse, ModelError> {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let request = Self::client()?
            .get(url.clone())
            .header("accept", "application/json")
            .bearer_auth(authorization.expose());
        Self::send(request, cancel).await
    }
}

/// The OpenCode Console device-code flow. Only `opencode-go` exposes this
/// capability; API-key and subscription behavior elsewhere is unchanged.
#[derive(Clone)]
pub struct DeviceFlow {
    server: Url,
    http: Arc<dyn DeviceHttp>,
}
impl fmt::Debug for DeviceFlow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceFlow")
            .field("server", &self.server.as_str())
            .finish_non_exhaustive()
    }
}
impl DeviceFlow {
    /// The provider-specific constructor. It refuses kinds without device login.
    pub fn for_kind(kind: Kind) -> Result<Self, ModelError> {
        if !kind.supports_device_login() {
            return Err(ModelError::Invalid(
                "this provider does not support OpenCode Console device login".into(),
            ));
        }
        Self::with_server(&configured_server()?)
    }
    /// OpenCode Go device login with the default OpenCode Console server.
    pub fn opencode_go() -> Result<Self, ModelError> {
        Self::for_kind(Kind::OpenCodeGo)
    }
    /// Explicit endpoint override for host configuration and loopback fixtures.
    pub fn with_server(server: &str) -> Result<Self, ModelError> {
        Self::with_http(server, Arc::new(ReqwestDeviceHttp))
    }
    /// Inject an HTTP seam. `server` is still validated as an endpoint.
    pub fn with_http(server: &str, http: Arc<dyn DeviceHttp>) -> Result<Self, ModelError> {
        Ok(Self {
            server: validated_server(server)?,
            http,
        })
    }
    pub fn server(&self) -> &str {
        self.server.as_str()
    }

    /// Request a device and user code.
    pub async fn start(
        &self,
        cancel: CancellationToken,
    ) -> Result<DeviceAuthorization, ModelError> {
        let response = self
            .post(
                DEVICE_CODE_PATH,
                &json!({
                    "client_id": OPENCODE_CLIENT_ID,
                    "supports_org_scope": true,
                }),
                cancel,
            )
            .await?;
        if !is_success(response.status()) {
            return Err(http_error(response.status()));
        }
        parse_device_code_with_base(response.body(), &self.server)
    }

    /// Poll once. A `slow_down` result advances this authorization's interval
    /// by five seconds. Terminal provider codes are returned as values so the
    /// caller can present a fixed message without provider text.
    pub async fn poll(
        &self,
        authorization: &mut DeviceAuthorization,
        cancel: CancellationToken,
    ) -> Result<DevicePoll, ModelError> {
        let response = self
            .post(
                DEVICE_TOKEN_PATH,
                &json!({
                    "grant_type": DEVICE_CODE_GRANT,
                    "device_code": authorization.device_code(),
                    "client_id": OPENCODE_CLIENT_ID,
                }),
                cancel.clone(),
            )
            .await?;
        let result = parse_device_token(response.body(), None)?;
        if !is_success(response.status()) && matches!(result, DevicePoll::Authorized(_)) {
            return Err(http_error(response.status()));
        }
        if matches!(result, DevicePoll::SlowDown) {
            authorization.slow_down();
        }
        match result {
            DevicePoll::Authorized(credential) => Ok(DevicePoll::Authorized(
                self.scope_credential(credential, cancel).await?,
            )),
            other => Ok(other),
        }
    }

    /// Start and poll until the provider authorizes, denies, or the bounded
    /// device-code lifetime elapses. Cancellation interrupts both HTTP and sleep.
    pub async fn login(&self, cancel: CancellationToken) -> Result<Credential, ModelError> {
        let mut authorization = self.start(cancel.clone()).await?;
        let deadline = tokio::time::Instant::now() + authorization.expires_in();
        loop {
            if cancel.is_cancelled() {
                return Err(ModelError::Cancelled);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(expired_error());
            }
            match self.poll(&mut authorization, cancel.clone()).await? {
                DevicePoll::Pending | DevicePoll::SlowDown => {}
                DevicePoll::Authorized(credential) => return Ok(credential),
                DevicePoll::Expired => return Err(expired_error()),
                DevicePoll::Denied => {
                    return Err(ModelError::Provider(
                        "OpenCode device authorization was denied".into(),
                    ));
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(expired_error());
            }
            let delay = authorization.interval().min(remaining);
            tokio::select! {
                _ = cancel.cancelled() => return Err(ModelError::Cancelled),
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }

    /// Refresh with the existing OAuth credential shape. A response that omits
    /// a rotated refresh token keeps the previous one.
    pub async fn refresh(
        &self,
        previous: &Credential,
        cancel: CancellationToken,
    ) -> Result<Credential, ModelError> {
        let Credential::OAuth { refresh, .. } = previous else {
            return Err(ModelError::Invalid(
                "OpenCode Go refresh requires OAuth credentials".into(),
            ));
        };
        let response = self
            .post(
                DEVICE_TOKEN_PATH,
                &json!({
                    "grant_type": "refresh_token",
                    "refresh_token": refresh.expose(),
                    "client_id": OPENCODE_CLIENT_ID,
                }),
                cancel.clone(),
            )
            .await?;
        if !is_success(response.status()) {
            return Err(http_error(response.status()));
        }
        let value = parse_json(response.body(), "OpenCode refresh response")?;
        if value.get("error").is_some() {
            return Err(ModelError::Provider(
                "OpenCode token refresh was rejected".into(),
            ));
        }
        let requested_org = response_org_id(&value)?;
        let mut updated = parse_credential(&value, Some(previous))?;
        // A refresh may move the account to another organization. Verify an
        // explicitly changed scope before persisting it; an unchanged or absent
        // scope keeps the previous organization without a network request.
        let previous_org = match previous {
            Credential::OAuth { org_id, .. } => org_id.as_deref(),
            _ => None,
        };
        match requested_org {
            Some(requested) if previous_org != Some(requested.as_str()) => {
                self.verify_org_change(&mut updated, requested, cancel)
                    .await?;
            }
            _ => {}
        }
        Ok(updated)
    }

    /// Check that the new organization is in the live list, then store it.
    async fn verify_org_change(
        &self,
        updated: &mut Credential,
        requested: String,
        cancel: CancellationToken,
    ) -> Result<(), ModelError> {
        let Credential::OAuth { access, org_id, .. } = updated else {
            unreachable!("parse_credential always returns OAuth");
        };
        let orgs = self.fetch_orgs(access, cancel).await?;
        if !orgs.iter().any(|org| org.id == requested) {
            return Err(org_not_available());
        }
        *org_id = Some(requested);
        Ok(())
    }

    /// Resolve account and organization identity after a successful device
    /// authorization. The token's organization wins when it is present and is
    /// always checked against the live organization list. A token without an
    /// organization is accepted only when the account has exactly one.
    async fn scope_credential(
        &self,
        credential: Credential,
        cancel: CancellationToken,
    ) -> Result<Credential, ModelError> {
        let Credential::OAuth { access, org_id, .. } = &credential else {
            return Err(ModelError::Invalid(
                "OpenCode Go authorization returned the wrong credential type".into(),
            ));
        };
        let requested_org = org_id.clone();
        let access = access.clone();
        let account_id = self.fetch_account_id(&access, cancel.clone()).await?;
        let orgs = self.fetch_orgs(&access, cancel).await?;
        let org_id = select_org(requested_org.as_deref(), &orgs)?;
        match credential {
            Credential::OAuth {
                access,
                refresh,
                expires_at,
                ..
            } => Ok(Credential::OAuth {
                access,
                refresh,
                expires_at,
                account_id: Some(account_id),
                org_id: Some(org_id),
            }),
            _ => unreachable!("matched OAuth credential"),
        }
    }

    async fn fetch_account_id(
        &self,
        access: &Secret,
        cancel: CancellationToken,
    ) -> Result<String, ModelError> {
        let response = self.get(USER_PATH, access, cancel).await?;
        if !is_success(response.status()) {
            return Err(http_error(response.status()));
        }
        parse_user_id(response.body())
    }

    async fn fetch_orgs(
        &self,
        access: &Secret,
        cancel: CancellationToken,
    ) -> Result<Vec<OrgScope>, ModelError> {
        let response = self.get(ORGS_PATH, access, cancel).await?;
        if !is_success(response.status()) {
            return Err(http_error(response.status()));
        }
        parse_orgs(response.body())
    }

    async fn get(
        &self,
        path: &str,
        access: &Secret,
        cancel: CancellationToken,
    ) -> Result<DeviceHttpResponse, ModelError> {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let url = self.endpoint(path)?;
        let response = self.http.get_json(&url, access, cancel).await?;
        if response.body().len() > MAX_DEVICE_RESPONSE_BYTES {
            return Err(ModelError::Provider(
                "OpenCode Console response exceeds the size limit".into(),
            ));
        }
        Ok(response)
    }

    async fn post(
        &self,
        path: &str,
        body: &Value,
        cancel: CancellationToken,
    ) -> Result<DeviceHttpResponse, ModelError> {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let url = self.endpoint(path)?;
        let response = self.http.post_json(&url, body, cancel).await?;
        if response.body().len() > MAX_DEVICE_RESPONSE_BYTES {
            return Err(ModelError::Provider(
                "OpenCode Console response exceeds the size limit".into(),
            ));
        }
        Ok(response)
    }

    fn endpoint(&self, path: &str) -> Result<Url, ModelError> {
        let mut url = self.server.clone();
        let base = url.path().trim_end_matches('/');
        url.set_path(&format!("{base}{path}"));
        url.set_query(None);
        url.set_fragment(None);
        Ok(url)
    }
}

/// Parse a device authorization response body using the default OpenCode
/// Console origin for provider-relative verification URLs.
pub fn parse_device_code(body: &[u8]) -> Result<DeviceAuthorization, ModelError> {
    let base = Url::parse(OPENCODE_CONSOLE_URL)
        .map_err(|_| ModelError::Provider("OpenCode Console URL is invalid".into()))?;
    parse_device_code_with_base(body, &base)
}

fn parse_device_code_with_base(body: &[u8], base: &Url) -> Result<DeviceAuthorization, ModelError> {
    let value = parse_json(body, "OpenCode device code response")?;
    let device_code = bounded_string(&value, "device_code", MAX_SECRET_CHARS)?;
    let user_code = bounded_string(&value, "user_code", MAX_USER_CODE_CHARS)?;
    let verification_uri_complete = verification_url(&value, &user_code, base)?;
    let expires_in = value["expires_in"]
        .as_u64()
        .filter(|seconds| *seconds > 0)
        .ok_or_else(|| {
            ModelError::Provider("OpenCode device code response has no valid expiry".into())
        })?;
    let expires_in = Duration::from_secs(expires_in).min(MAX_DEVICE_CODE_LIFETIME);
    let interval = value["interval"]
        .as_u64()
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_POLL_INTERVAL)
        .clamp(MIN_POLL_INTERVAL, MAX_POLL_INTERVAL);
    Ok(DeviceAuthorization {
        device_code: Secret::new(device_code),
        user_code,
        verification_uri_complete,
        expires_in,
        interval,
    })
}

/// Parse one token-endpoint response. Error descriptions are never surfaced.
pub fn parse_device_token(
    body: &[u8],
    previous: Option<&Credential>,
) -> Result<DevicePoll, ModelError> {
    let value = parse_json(body, "OpenCode device token response")?;
    if let Some(error) = value["error"].as_str() {
        return match error {
            "authorization_pending" => Ok(DevicePoll::Pending),
            "slow_down" => Ok(DevicePoll::SlowDown),
            "expired_token" => Ok(DevicePoll::Expired),
            "access_denied" => Ok(DevicePoll::Denied),
            _ => Err(ModelError::Provider(
                "OpenCode device authorization failed".into(),
            )),
        };
    }
    Ok(DevicePoll::Authorized(parse_credential(&value, previous)?))
}

/// Parse a refresh response into the shared OAuth credential shape.
pub fn parse_refresh_token(
    body: &[u8],
    previous: Option<&Credential>,
) -> Result<Credential, ModelError> {
    let value = parse_json(body, "OpenCode refresh response")?;
    if value.get("error").is_some() {
        return Err(ModelError::Provider(
            "OpenCode token refresh was rejected".into(),
        ));
    }
    parse_credential(&value, previous)
}

fn parse_credential(
    value: &Value,
    previous: Option<&Credential>,
) -> Result<Credential, ModelError> {
    if !value.is_object() {
        return Err(ModelError::Provider(
            "OpenCode OAuth response is not a JSON object".into(),
        ));
    }
    let access = bounded_string(value, "access_token", MAX_SECRET_CHARS)?;
    let previous_refresh = match previous {
        Some(Credential::OAuth { refresh, .. }) => Some(refresh.expose()),
        _ => None,
    };
    let refresh = value["refresh_token"]
        .as_str()
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .or_else(|| previous_refresh.map(str::to_owned))
        .ok_or_else(|| {
            ModelError::Provider("OpenCode OAuth response has no refresh token".into())
        })?;
    if refresh.len() > MAX_SECRET_CHARS {
        return Err(ModelError::Provider(
            "OpenCode OAuth refresh token is too large".into(),
        ));
    }
    let seconds = value["expires_in"]
        .as_u64()
        .filter(|seconds| *seconds > 0)
        .ok_or_else(|| {
            ModelError::Provider("OpenCode OAuth response has no valid expiry".into())
        })?;
    let lifetime = Duration::from_secs(seconds);
    if lifetime > MAX_TOKEN_LIFETIME {
        return Err(ModelError::Provider(
            "OpenCode OAuth response expiry exceeds the limit".into(),
        ));
    }
    let account_id = value["accountId"]
        .as_str()
        .or_else(|| value["account_id"].as_str())
        .filter(|id| !id.is_empty())
        .map(bounded_account_id)
        .transpose()?
        .or_else(|| match previous {
            Some(Credential::OAuth { account_id, .. }) => account_id.clone(),
            _ => None,
        });
    let org_id = optional_org_id(value, previous);
    Ok(Credential::OAuth {
        access: Secret::new(access),
        refresh: Secret::new(refresh),
        expires_at: now().saturating_add(seconds.saturating_sub(EXPIRY_SKEW)),
        account_id,
        org_id,
    })
}

fn optional_org_id(value: &Value, previous: Option<&Credential>) -> Option<String> {
    response_org_id(value)
        .ok()
        .flatten()
        .or_else(|| match previous {
            Some(Credential::OAuth { org_id, .. }) => org_id.clone(),
            _ => None,
        })
}

/// The organization id explicitly present in a token response. Invalid values
/// are errors rather than silently discarded so a moved scope cannot be missed.
fn response_org_id(value: &Value) -> Result<Option<String>, ModelError> {
    for key in ["org_id", "orgId", "orgID"] {
        let Some(raw) = value.get(key) else {
            continue;
        };
        let Some(id) = raw.as_str().filter(|id| !id.is_empty()) else {
            return Err(ModelError::Provider(
                "OpenCode OAuth response organization id is invalid".into(),
            ));
        };
        return bounded_account_id(id).map(Some).map_err(|_| {
            ModelError::Provider("OpenCode OAuth response organization id is invalid".into())
        });
    }
    Ok(None)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OrgScope {
    id: String,
    #[allow(dead_code)]
    name: Option<String>,
}

fn parse_user_id(body: &[u8]) -> Result<String, ModelError> {
    let value = parse_json(body, "OpenCode user response")?;
    // The live Console API returns the user object flat. Older fixtures and
    // proxies may wrap it under `user`, so accept that as a fallback.
    let id = value["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .or_else(|| value["user"]["id"].as_str().filter(|id| !id.is_empty()))
        .ok_or_else(|| ModelError::Provider("OpenCode user response has no account id".into()))?;
    bounded_account_id(id)
        .map_err(|_| ModelError::Provider("OpenCode user response account id is invalid".into()))
}

fn parse_orgs(body: &[u8]) -> Result<Vec<OrgScope>, ModelError> {
    let value = parse_json(body, "OpenCode organizations response")?;
    let list = value
        .get("orgs")
        .and_then(Value::as_array)
        .or_else(|| value.as_array())
        .ok_or_else(|| {
            ModelError::Provider("OpenCode organizations response has no organization list".into())
        })?;
    if list.len() > MAX_ORGS {
        return Err(ModelError::Provider(
            "OpenCode organizations response has too many organizations".into(),
        ));
    }
    let mut orgs: Vec<OrgScope> = Vec::with_capacity(list.len());
    for entry in list {
        let id = entry["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| ModelError::Provider("OpenCode organization is missing an id".into()))?;
        let id = bounded_account_id(id)
            .map_err(|_| ModelError::Provider("OpenCode organization id is invalid".into()))?;
        let name = entry["name"].as_str().filter(|name| !name.is_empty());
        let name = match name {
            Some(name)
                if name.len() <= MAX_ORG_NAME_CHARS && !name.contains(['\r', '\n', '\0']) =>
            {
                Some(name.to_owned())
            }
            Some(_) => {
                return Err(ModelError::Provider(
                    "OpenCode organization name is invalid".into(),
                ));
            }
            None => None,
        };
        if !orgs.iter().any(|org| org.id == id) {
            orgs.push(OrgScope { id, name });
        }
    }
    Ok(orgs)
}

fn select_org(requested: Option<&str>, orgs: &[OrgScope]) -> Result<String, ModelError> {
    match requested {
        Some(id) => {
            if orgs.iter().any(|org| org.id == id) {
                Ok(id.to_owned())
            } else {
                Err(org_not_available())
            }
        }
        None if orgs.len() == 1 => Ok(orgs[0].id.clone()),
        None if orgs.is_empty() => Err(ModelError::Provider(
            "OpenCode account has no organizations; OpenCode Go requires an organization".into(),
        )),
        None => Err(ModelError::Provider(
            "OpenCode account belongs to multiple organizations and the authorization was not scoped to one; re-run login".into(),
        )),
    }
}

fn org_not_available() -> ModelError {
    ModelError::Provider(
        "OpenCode authorization is scoped to an organization that is not available to this account; re-run login".into(),
    )
}

fn parse_json(body: &[u8], context: &'static str) -> Result<Value, ModelError> {
    if body.len() > MAX_DEVICE_RESPONSE_BYTES {
        return Err(ModelError::Provider(format!(
            "{context} exceeds the size limit"
        )));
    }
    serde_json::from_slice(body)
        .map_err(|_| ModelError::Provider(format!("{context} is invalid JSON; payload omitted")))
}

fn bounded_string(
    value: &Value,
    field: &'static str,
    maximum: usize,
) -> Result<String, ModelError> {
    let text = value[field]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| ModelError::Provider(format!("OpenCode response has no {field}")))?;
    if text.len() > maximum || text.contains(['\r', '\n', '\0']) {
        return Err(ModelError::Provider(format!(
            "OpenCode response {field} is invalid"
        )));
    }
    Ok(text.to_owned())
}

fn bounded_account_id(value: &str) -> Result<String, ModelError> {
    if value.len() > MAX_ACCOUNT_ID_CHARS || value.contains(['\r', '\n', '\0']) {
        return Err(ModelError::Provider(
            "OpenCode response account id is invalid".into(),
        ));
    }
    Ok(value.to_owned())
}

/// Upstream returns relative `/console/device` URLs and may omit the complete
/// form. Prefer the complete URL, then the plain URL (adding the user code),
/// then the compatibility alias. All candidates are resolved against the
/// configured server origin and validated before display.
fn verification_url(value: &Value, user_code: &str, base: &Url) -> Result<String, ModelError> {
    let mut error = None;
    for field in [
        "verification_uri_complete",
        "verification_uri",
        "verification_url",
    ] {
        let Some(candidate) = value[field]
            .as_str()
            .filter(|candidate| !candidate.is_empty())
        else {
            continue;
        };
        match validate_display_url(candidate, base) {
            Ok(mut url) => {
                if !url
                    .query_pairs()
                    .any(|(key, _)| key == "user_code" || key == "code")
                {
                    url.query_pairs_mut().append_pair("user_code", user_code);
                }
                return Ok(url.to_string());
            }
            Err(candidate_error) => {
                error.get_or_insert(candidate_error);
            }
        }
    }
    Err(error.unwrap_or_else(|| {
        ModelError::Provider("OpenCode response has no verification URL".into())
    }))
}

fn validate_display_url(value: &str, base: &Url) -> Result<Url, ModelError> {
    if value.len() > MAX_VERIFICATION_URL_CHARS
        || value.chars().any(char::is_control)
        || value.chars().any(char::is_whitespace)
    {
        return Err(invalid_display_url());
    }
    let url = Url::options()
        .base_url(Some(base))
        .parse(value)
        .map_err(|_| invalid_display_url())?;
    if url.as_str().len() > MAX_VERIFICATION_URL_CHARS {
        return Err(invalid_display_url());
    }
    if !matches!(url.scheme(), "https" | "http") {
        return Err(ModelError::Provider(
            "OpenCode response verification URL must use HTTP or HTTPS".into(),
        ));
    }
    if url.host_str().is_none() {
        return Err(invalid_display_url());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ModelError::Provider(
            "OpenCode response verification URL must not contain credentials".into(),
        ));
    }
    Ok(url)
}

fn invalid_display_url() -> ModelError {
    ModelError::Provider("OpenCode response verification URL is invalid".into())
}

fn configured_server() -> Result<String, ModelError> {
    for name in [OPENCODE_CONSOLE_URL_ENV, OPENCODE_CONSOLE_URL_ENV_ALIAS] {
        if let Ok(value) = std::env::var(name)
            && !value.is_empty()
        {
            return Ok(value);
        }
    }
    Ok(OPENCODE_CONSOLE_URL.into())
}

fn validated_server(server: &str) -> Result<Url, ModelError> {
    let url = Url::parse(server)
        .map_err(|_| ModelError::Invalid("invalid OpenCode Console server URL".into()))?;
    crate::http::check_endpoint(&url)?;
    if url.fragment().is_some() {
        return Err(ModelError::Invalid(
            "OpenCode Console server URL must not contain a fragment".into(),
        ));
    }
    Ok(url)
}

fn is_success(status: u16) -> bool {
    (200..300).contains(&status)
}

fn http_error(status: u16) -> ModelError {
    ModelError::Provider(format!(
        "OpenCode Console OAuth request failed: HTTP {status}"
    ))
}

fn expired_error() -> ModelError {
    ModelError::Provider("OpenCode device code expired; restart the login".into())
}

#[cfg(test)]
mod tests;
