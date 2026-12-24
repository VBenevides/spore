//! Direct OAuth compatibility based on pinned Pi behavior; not a claim of provider approval.
mod callback;
pub mod device;
use crate::{
    ModelError, ModelEvent, ModelInfo, Provider, Reply, Request,
    auth::{Credential, CredentialStore, Secret},
    http::{HttpProvider, Kind, route_supports_images, uses_responses},
};
use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
pub use callback::{Callback, LoopbackCallback};
pub use device::{DeviceAuthorization, DeviceFlow, DeviceHttp, DeviceHttpResponse, DevicePoll};
use rand::RngCore;
use reqwest::{Client, Url};
use serde_json::Value;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn configuration(
    kind: Kind,
) -> Result<
    (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
    ),
    ModelError,
> {
    match kind {
        Kind::Claude => Ok((
            "https://claude.ai/oauth/authorize",
            "https://platform.claude.com/v1/oauth/token",
            "9d1c250a-e61b-44d9-88ed-5944d1962f5e",
            "https://platform.claude.com/oauth/code/callback",
            "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload",
        )),
        Kind::Codex => Ok((
            "https://auth.openai.com/oauth/authorize",
            "https://auth.openai.com/oauth/token",
            "app_EMoamEEZ73f0CkXaXp7hrann",
            "http://localhost:1455/auth/callback",
            "openid profile email offline_access",
        )),
        _ => Err(ModelError::Invalid(
            "this provider uses API keys, not subscription OAuth".into(),
        )),
    }
}
fn client() -> Result<Client, ModelError> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| ModelError::Provider("OAuth client initialization failed".into()))
}
fn random() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub struct OAuthFlow {
    kind: Kind,
    verifier: Secret,
    state: Secret,
    url: String,
}
impl OAuthFlow {
    pub fn begin(kind: Kind) -> Result<Self, ModelError> {
        let (authorize, _, id, redirect, scope) = configuration(kind)?;
        let verifier = random();
        let state = random();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut url = Url::parse(authorize).expect("static OAuth URL");
        url.query_pairs_mut().extend_pairs([
            ("client_id", id),
            ("response_type", "code"),
            ("redirect_uri", redirect),
            ("scope", scope),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", &state),
        ]);
        if kind == Kind::Claude {
            url.query_pairs_mut().append_pair("code", "true");
        }
        if kind == Kind::Codex {
            url.query_pairs_mut()
                .append_pair("id_token_add_organizations", "true")
                .append_pair("codex_cli_simplified_flow", "true")
                .append_pair("originator", "pi");
        }
        Ok(Self {
            kind,
            verifier: Secret::new(verifier),
            state: Secret::new(state),
            url: url.into(),
        })
    }
    pub fn authorization_url(&self) -> &str {
        &self.url
    }
    pub fn validate_input(&self, input: &str) -> Result<String, ModelError> {
        if input.len() > 16384 {
            return Err(ModelError::Invalid(
                "authorization response is too large".into(),
            ));
        }
        let input = input.trim();
        let (code, state) = if let Ok(url) = Url::parse(input) {
            let fields: std::collections::BTreeMap<_, _> = url.query_pairs().into_owned().collect();
            (
                fields.get("code").cloned().unwrap_or_default(),
                fields.get("state").cloned().unwrap_or_default(),
            )
        } else if let Some((code, state)) = input.split_once('#') {
            (code.to_owned(), state.to_owned())
        } else {
            return Err(ModelError::Invalid(
                "paste the full redirect URL or code#state; a bare code is not accepted".into(),
            ));
        };
        if code.is_empty() || state != self.state.expose() {
            return Err(ModelError::Invalid(
                "OAuth state mismatch or missing code".into(),
            ));
        }
        Ok(code)
    }
    pub async fn exchange(
        self,
        input: &str,
        cancel: CancellationToken,
    ) -> Result<Credential, ModelError> {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let code = self.validate_input(input)?;
        let (_, endpoint, id, redirect, _) = configuration(self.kind)?;
        let fields = json!({"grant_type":"authorization_code","client_id":id,"code":code,"state":self.state.expose(),"redirect_uri":redirect,"code_verifier":self.verifier.expose()});
        let body = token_request(self.kind, endpoint, fields, cancel).await?;
        parse_tokens(self.kind, &body, None)
    }
}

async fn token_request(
    kind: Kind,
    endpoint: &str,
    fields: Value,
    cancel: CancellationToken,
) -> Result<Value, ModelError> {
    let outgoing = client()?.post(endpoint);
    let outgoing = if kind == Kind::Claude {
        outgoing.json(&fields)
    } else {
        outgoing.form(&fields)
    };
    let mut response = tokio::select! { _ = cancel.cancelled() => return Err(ModelError::Cancelled), result = outgoing.send() => result.map_err(|_| ModelError::Provider("OAuth transport failed; sensitive request details omitted".into()))? };
    if !response.status().is_success() {
        return Err(ModelError::Provider(format!(
            "OAuth service rejected request: HTTP {}",
            response.status().as_u16()
        )));
    }
    let mut bytes = vec![];
    loop {
        let chunk = tokio::select! { _ = cancel.cancelled() => return Err(ModelError::Cancelled), result = response.chunk() => result.map_err(|_| ModelError::Provider("OAuth response transport failed".into()))? };
        let Some(chunk) = chunk else { break };
        if bytes.len() + chunk.len() > 65536 {
            return Err(ModelError::Provider(
                "OAuth response exceeds size limit".into(),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| ModelError::Provider("invalid OAuth JSON; sensitive payload omitted".into()))
}

pub fn parse_tokens(
    kind: Kind,
    value: &Value,
    previous: Option<&Credential>,
) -> Result<Credential, ModelError> {
    let access = value["access_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ModelError::Provider("OAuth response has no access token".into()))?;
    let previous_refresh = match previous {
        Some(Credential::OAuth { refresh, .. }) => Some(refresh.expose()),
        _ => None,
    };
    let refresh = value["refresh_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or(previous_refresh)
        .ok_or_else(|| ModelError::Provider("OAuth response has no refresh token".into()))?;
    let ttl = value["expires_in"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| ModelError::Provider("OAuth response has no valid expiry".into()))?;
    let org_id = optional_org_id(value, previous);
    let account_id = if kind == Kind::Codex {
        let encoded = access.split('.').nth(1).ok_or_else(|| {
            ModelError::Provider("Codex access token lacks account claims".into())
        })?;
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| ModelError::Provider("invalid Codex account claims".into()))?;
        let claims: Value = serde_json::from_slice(&bytes)
            .map_err(|_| ModelError::Provider("invalid Codex account claims".into()))?;
        Some(
            claims["https://api.openai.com/auth"]["chatgpt_account_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ModelError::Provider("Codex account id is missing".into()))?
                .to_owned(),
        )
    } else {
        None
    };
    Ok(Credential::OAuth {
        access: Secret::new(access),
        refresh: Secret::new(refresh),
        expires_at: now().saturating_add(ttl.saturating_sub(60)),
        account_id,
        org_id,
    })
}

fn optional_org_id(value: &Value, previous: Option<&Credential>) -> Option<String> {
    let parsed = ["org_id", "orgId", "orgID"]
        .iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .filter(|id| !id.is_empty() && id.len() <= 256 && !id.contains(['\r', '\n', '\0']))
        .map(str::to_owned);
    parsed.or_else(|| match previous {
        Some(Credential::OAuth { org_id, .. }) => org_id.clone(),
        _ => None,
    })
}

#[derive(Clone)]
pub struct SubscriptionProvider {
    pub kind: Kind,
    pub model_id: String,
    pub store: CredentialStore,
    pub endpoint: Option<String>,
    retries: usize,
    reasoning: Option<crate::ReasoningEffort>,
    rotation: bool,
    disable_reasoning: bool,
    pi_compatibility: bool,
    cache_routing: std::sync::Arc<std::sync::OnceLock<String>>,
    #[cfg(test)]
    token_endpoint: Option<String>,
}
impl SubscriptionProvider {
    pub fn new(
        kind: Kind,
        model_id: String,
        store: CredentialStore,
        endpoint: Option<String>,
    ) -> Result<Self, ModelError> {
        configuration(kind)?;
        Ok(Self {
            kind,
            model_id,
            store,
            endpoint,
            retries: 0,
            reasoning: None,
            rotation: false,
            disable_reasoning: false,
            pi_compatibility: false,
            cache_routing: Default::default(),
            #[cfg(test)]
            token_endpoint: None,
        })
    }
    /// Select rewrite transport while retaining subscription authentication.
    pub fn with_pi_compatibility(mut self) -> Self {
        self.pi_compatibility = true;
        self
    }
    /// Rotate only to another stored account of the same provider and route.
    pub fn with_rotation(mut self, rotation: bool) -> Self {
        self.rotation = rotation;
        self
    }
    pub fn with_reasoning(
        mut self,
        reasoning: Option<crate::ReasoningEffort>,
    ) -> Result<Self, ModelError> {
        HttpProvider::new(
            self.kind,
            &self.model_id,
            Secret::new(String::new()),
            self.endpoint.as_deref(),
            Some("capability-check".into()),
        )?
        .with_reasoning(reasoning)?;
        self.reasoning = reasoning;
        Ok(self)
    }
    /// Run every request on this provider without model reasoning. Compaction
    /// summaries use it so a thinking budget cannot consume the summary.
    pub fn without_reasoning(mut self) -> Self {
        self.disable_reasoning = true;
        self
    }
    pub fn with_retries(mut self, retries: usize) -> Result<Self, ModelError> {
        if retries > 2 {
            return Err(ModelError::Invalid(
                "provider retries must be between 0 and 2".into(),
            ));
        }
        self.retries = retries;
        Ok(self)
    }
    /// Stored credential for one account, refreshed when the token expired.
    /// The refresh holds the provider lock and writes with a compare-and-swap,
    /// so a monitoring call shares one rotation with a scheduled model call.
    pub async fn credentials(
        &self,
        account_id: &str,
        cancel: CancellationToken,
    ) -> Result<Credential, ModelError> {
        let provider = self.kind.credential_id();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(35);
        // Coordinate refresh across provider instances and processes, not just one task.
        let lock_path = self
            .store
            .path()
            .with_extension(format!("{}.refresh", provider));
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        // Ensure the private store directory exists before opening the refresh lock.
        let _ = self.store.accounts(provider)?;
        let lock = options.open(lock_path)?;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock)
                    if tokio::time::Instant::now() < deadline =>
                {
                    tokio::select! { _ = cancel.cancelled() => return Err(ModelError::Cancelled), _ = tokio::time::sleep(Duration::from_millis(50)) => {} }
                }
                Err(_) => {
                    return Err(ModelError::Provider(
                        "subscription refresh lock unavailable".into(),
                    ));
                }
            }
        }
        let accounts = self.store.accounts(provider)?;
        let account = accounts
            .iter()
            .find(|account| account.id == account_id)
            .cloned()
            .ok_or_else(|| {
                ModelError::Invalid("selected account was removed; choose another account".into())
            })?;
        let previous = account.credential;
        let Credential::OAuth {
            ref refresh,
            expires_at,
            ..
        } = previous
        else {
            return Err(ModelError::Invalid(
                "subscription entry contains the wrong credential type".into(),
            ));
        };
        if expires_at > now() {
            return Ok(previous);
        }
        // Refresh writes are bound to the credential identity that this task read.
        let identity = previous.identity();
        let (_, endpoint, id, _, _) = configuration(self.kind)?;
        #[cfg(test)]
        let endpoint = self.token_endpoint.as_deref().unwrap_or(endpoint);
        let fields =
            json!({"grant_type":"refresh_token","client_id":id,"refresh_token":refresh.expose()});
        let body = token_request(self.kind, endpoint, fields, cancel).await?;
        let updated = parse_tokens(self.kind, &body, Some(&previous))?;
        self.store
            .replace_refreshed(provider, &account.id, &identity, updated)
    }
}
#[async_trait]
impl Provider for SubscriptionProvider {
    fn without_reasoning(&self) -> Option<std::sync::Arc<dyn Provider>> {
        Some(std::sync::Arc::new(Self {
            disable_reasoning: true,
            ..self.clone()
        }))
    }
    fn model(&self) -> ModelInfo {
        let limits = crate::catalog::limits(self.kind, &self.model_id);
        ModelInfo {
            id: self.model_id.clone(),
            context_tokens: limits.map_or(128_000, |model| model.context_tokens),
            output_tokens: limits.map_or(4096, |model| model.output_tokens),
            tools: true,
        }
    }
    fn supports_images(&self) -> bool {
        route_supports_images(
            self.kind,
            uses_responses(self.kind, &self.model_id, self.endpoint.as_deref()),
        )
    }
    async fn stream(
        &self,
        request: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        let provider = self.kind.credential_id();
        let now = crate::auth::now();
        let mut account = match self.store.active(provider, now)? {
            Some(account) => account,
            None if !self.store.accounts(provider)?.is_empty() => return Err(ModelError::Quota),
            None => {
                return Err(ModelError::Invalid(
                    "subscription login is required; API-key fallback is disabled".into(),
                ));
            }
        };
        // Rotation never crosses a provider or a billing route.
        let attempts = if self.rotation {
            self.store.accounts(provider)?.len().max(1)
        } else {
            1
        };
        for _ in 0..attempts {
            let _ = self.store.touch(provider, &account.id, now);
            match self
                .attempt(&account.id, request.clone(), events.clone(), cancel.clone())
                .await
            {
                Err(ModelError::Quota) if self.rotation => {
                    self.store.mark_quota(provider, &account.id, now)?;
                    match self.store.next_usable(provider, Some(&account.id), now)? {
                        Some(next) => {
                            let _ = events
                                .send(ModelEvent::Activity(
                                    crate::RequestActivity::SwitchingAccount,
                                ))
                                .await;
                            account = next;
                        }
                        None => return Err(ModelError::Quota),
                    }
                }
                other => return other,
            }
        }
        Err(ModelError::Quota)
    }
}
impl SubscriptionProvider {
    async fn attempt(
        &self,
        account_id: &str,
        request: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        let credential = self.credentials(account_id, cancel.clone()).await?;
        let Credential::OAuth {
            access,
            account_id,
            org_id,
            ..
        } = credential
        else {
            return Err(ModelError::Invalid(
                "expected subscription credentials".into(),
            ));
        };
        let provider = HttpProvider::new(
            self.kind,
            &self.model_id,
            access,
            self.endpoint.as_deref(),
            account_id,
        )?
        .with_org_id(org_id)
        .with_cache_routing(self.cache_routing.clone())
        .with_retries(self.retries)?;
        let provider = if self.pi_compatibility {
            provider.with_pi_compatibility()?
        } else {
            provider
        };
        let provider = if self.disable_reasoning {
            provider.without_reasoning()
        } else {
            provider.with_reasoning(self.reasoning)?
        };
        provider.stream(request, events, cancel).await
    }
}

#[cfg(test)]
mod tests;
