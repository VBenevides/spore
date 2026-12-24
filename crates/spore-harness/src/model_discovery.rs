//! Private model-list cache. A cached identity is evidence about a route, not authority.
use crate::state::credential_store;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use spore_models::{
    ModelError,
    auth::{Credential, CredentialSnapshot, CredentialStore, Secret, now, resolve_key},
    discovery::RemoteModel,
    http::Kind,
    oauth::DeviceFlow,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub const CACHE_VERSION: u32 = 2;
pub const CACHE_TTL_SECONDS: u64 = 86_400;
/// Compatible endpoints are in-memory only and rechecked after a short window.
pub const COMPATIBLE_CACHE_TTL_SECONDS: u64 = 300;
pub const MAX_ROUTES: usize = 16;
const MAX_FILE_BYTES: u64 = 512 * 1024;
const REFRESH_LOCK_TIMEOUT: Duration = Duration::from_secs(35);
const REFRESH_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cache {
    pub version: u32,
    #[serde(default)]
    pub routes: BTreeMap<String, Entry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub fetched_at: u64,
    pub models: Vec<RemoteModel>,
}
impl Entry {
    pub fn fresh(&self, at: u64) -> bool {
        at.saturating_sub(self.fetched_at) < CACHE_TTL_SECONDS
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub route: String,
    pub from_cache: bool,
    /// Never null. Absent means the route does not publish a model list.
    pub models: Vec<RemoteModel>,
    pub fetched_at: Option<u64>,
}

fn path(state_dir: &Path) -> PathBuf {
    state_dir.join("model-discovery.json")
}

/// Whether a route has an environment or stored credential without refreshing it.
pub fn configured(kind: Kind, state_dir: &Path, environment: Option<&str>) -> bool {
    let snapshot = credential_store(state_dir).snapshot().ok();
    configured_with(kind, snapshot.as_ref(), environment)
}

pub(crate) fn configured_with(
    kind: Kind,
    credentials: Option<&CredentialSnapshot>,
    environment: Option<&str>,
) -> bool {
    environment.is_some()
        || credentials
            .and_then(|store| store.active(kind.credential_id(), now()))
            .is_some()
}

/// Mark one route's cached list stale so the next listing observes a new login
/// or prompt. Keep the last-known models so provider construction can still
/// resolve limits and reasoning metadata before that refresh completes.
pub fn invalidate(state_dir: &Path, kind: Kind) -> Result<(), ModelError> {
    let route = kind.credential_id();
    let mut cache = load(state_dir);
    if let Some(entry) = cache.routes.get_mut(route)
        && entry.fetched_at != 0
    {
        entry.fetched_at = 0;
        save(state_dir, &cache)?;
    }
    Ok(())
}

pub fn load(state_dir: &Path) -> Cache {
    let empty = || Cache {
        version: CACHE_VERSION,
        routes: BTreeMap::new(),
    };
    let Ok(metadata) = std::fs::metadata(path(state_dir)) else {
        return empty();
    };
    if metadata.len() > MAX_FILE_BYTES {
        return empty();
    }
    let Ok(bytes) = std::fs::read(path(state_dir)) else {
        return empty();
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return empty();
    };
    if value.get("version").and_then(serde_json::Value::as_u64) != Some(CACHE_VERSION as u64) {
        return empty();
    }
    // Keep every valid route even when one entry is corrupt.
    let mut cache = empty();
    if let Some(routes) = value.get("routes").and_then(serde_json::Value::as_object) {
        for (route, entry) in routes {
            if let Ok(entry) = serde_json::from_value::<Entry>(entry.clone()) {
                cache.routes.insert(route.clone(), entry);
            }
        }
    }
    cache
}

/// Reviewed reasoning metadata for OpenCode Go models. The published discovery
/// list is a UI hint, not an exhaustive wire contract: an authenticated smoke
/// confirmed deepseek-v4.1-flash accepts `medium` even though discovery only
/// advertises `low`, `high`, and `max`. Keep reviewed overrides explicit so an
/// untested level never becomes accepted by accident.
fn reviewed_reasoning_efforts(kind: Kind, model_id: &str) -> Option<&'static [&'static str]> {
    match (kind, model_id) {
        (Kind::OpenCodeGo, "deepseek-v4.1-flash") => Some(&["low", "medium", "high", "max"]),
        (Kind::OpenCodeGo, "deepseek-v4-pro") => Some(&["high", "max"]),
        _ => None,
    }
}

// Compatible endpoints cannot share the route-only disk cache. Keep their model
// lists in memory, keyed by endpoint and credential, never persisting fingerprints.
type CompatibleKey = (String, [u8; 32]);
fn compatible_cache() -> &'static Mutex<BTreeMap<CompatibleKey, Entry>> {
    static CACHE: OnceLock<Mutex<BTreeMap<CompatibleKey, Entry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}
fn compatible_key(endpoint: &str, token: &Secret) -> CompatibleKey {
    (
        endpoint.to_owned(),
        Sha256::digest(token.expose().as_bytes()).into(),
    )
}
fn compatible_fresh(entry: &Entry, at: u64) -> bool {
    at.saturating_sub(entry.fetched_at) < COMPATIBLE_CACHE_TTL_SECONDS
}

/// A failed list request is not repeated by plan lookups for this time.
pub const COMPATIBLE_FAILURE_SECONDS: u64 = 30;

#[derive(Default)]
struct Attempts {
    running: BTreeSet<CompatibleKey>,
    failed: BTreeMap<CompatibleKey, u64>,
}
impl Attempts {
    fn failed_recently(&self, key: &CompatibleKey, at: u64) -> bool {
        self.failed
            .get(key)
            .is_some_and(|failed| at.saturating_sub(*failed) < COMPATIBLE_FAILURE_SECONDS)
    }
}
fn compatible_attempts() -> &'static Mutex<Attempts> {
    static ATTEMPTS: OnceLock<Mutex<Attempts>> = OnceLock::new();
    ATTEMPTS.get_or_init(Mutex::default)
}
fn compatible_signal() -> &'static watch::Sender<u64> {
    static SIGNAL: OnceLock<watch::Sender<u64>> = OnceLock::new();
    SIGNAL.get_or_init(|| watch::Sender::new(0))
}
/// Changes each time a compatible endpoint answers with a model list.
pub fn compatible_changes() -> watch::Receiver<u64> {
    compatible_signal().subscribe()
}

/// The endpoint, credential and cached list of one compatible lookup.
struct Lookup {
    state_dir: PathBuf,
    endpoint: String,
    environment: Option<String>,
    snapshot: Option<CredentialSnapshot>,
    key: CompatibleKey,
    entry: Option<Entry>,
}

fn compatible_lookup(state_dir: &Path, endpoint: &str) -> Option<Lookup> {
    let kind = Kind::OpenAiCompatible;
    let environment = std::env::var(kind.api_key_variable()).ok();
    let snapshot = credential_store(state_dir).snapshot().ok();
    let token = if configured_with(kind, snapshot.as_ref(), environment.as_deref()) {
        credential_with(kind, state_dir, snapshot.as_ref(), environment.clone()).ok()?
    } else {
        Secret::new(String::new())
    };
    let key = compatible_key(endpoint, &token);
    let entry = compatible_cache().lock().ok()?.get(&key).cloned();
    Some(Lookup {
        state_dir: state_dir.into(),
        endpoint: endpoint.into(),
        environment,
        snapshot,
        key,
        entry,
    })
}

impl Lookup {
    /// Request the list and remember a failure.
    fn fetch(&self) -> Option<Vec<RemoteModel>> {
        let mut cache = load(&self.state_dir);
        let report = list_blocking_with_credentials(
            Kind::OpenAiCompatible,
            &self.state_dir,
            self.snapshot.as_ref(),
            self.environment.clone(),
            Some(&self.endpoint),
            &mut cache,
        );
        if report.is_err()
            && let Ok(mut attempts) = compatible_attempts().lock()
        {
            if attempts.failed.len() >= MAX_ROUTES {
                attempts.failed.clear();
            }
            attempts.failed.insert(self.key.clone(), now());
        }
        report.ok().map(|report| report.models)
    }
}

/// Obtain the plan for the exact compatible endpoint and selected credential.
/// A first lookup waits for the list; later lookups use the bounded in-memory cache.
pub fn compatible_reasoning_plan(
    state_dir: &Path,
    endpoint: Option<&str>,
    model_id: &str,
) -> Option<spore_models::ReasoningPlan> {
    let lookup = compatible_lookup(state_dir, endpoint?)?;
    let at = now();
    let models = match &lookup.entry {
        Some(entry) if compatible_fresh(entry, at) => entry.models.clone(),
        _ => {
            if compatible_attempts()
                .lock()
                .ok()?
                .failed_recently(&lookup.key, at)
            {
                return None;
            }
            lookup.fetch()?
        }
    };
    plan_from(&models, model_id)
}

/// The plan from cached data only. It never waits for the network. A missing
/// or old list is requested in the background, see [`compatible_changes`].
pub fn cached_compatible_reasoning_plan(
    state_dir: &Path,
    endpoint: Option<&str>,
    model_id: &str,
) -> Option<spore_models::ReasoningPlan> {
    let lookup = compatible_lookup(state_dir, endpoint?)?;
    let at = now();
    let entry = lookup.entry.clone();
    if !entry
        .as_ref()
        .is_some_and(|entry| compatible_fresh(entry, at))
    {
        let mut attempts = compatible_attempts().lock().ok()?;
        if !attempts.failed_recently(&lookup.key, at) && attempts.running.insert(lookup.key.clone())
        {
            std::thread::spawn(move || {
                lookup.fetch();
                if let Ok(mut attempts) = compatible_attempts().lock() {
                    attempts.running.remove(&lookup.key);
                }
            });
        }
    }
    plan_from(&entry?.models, model_id)
}

fn plan_from(models: &[RemoteModel], model_id: &str) -> Option<spore_models::ReasoningPlan> {
    let efforts = models
        .iter()
        .find(|model| model.id == model_id)?
        .reasoning_efforts
        .as_ref()?;
    let mut plan = spore_models::ReasoningPlan::from_discovery(model_id, efforts)?;
    // Compatible endpoints use the OpenAI Chat Completions wire shape even
    // when the model ID happens to contain another provider's name.
    plan.style = spore_models::ReasoningStyle::Chat;
    Some(plan)
}

/// Reasoning plan from cached discovery metadata. Never performs network I/O.
///
/// Reviewed OpenCode Go overrides win over discovery because the published
/// effort list can omit levels the endpoint accepts. Other models use
/// `reasoning_efforts: Some([])` to mean reasoning without an effort ladder and
/// `None` to mean no reasoning support.
pub fn reasoning_plan(
    kind: &Kind,
    state_dir: &Path,
    model_id: &str,
) -> Option<spore_models::ReasoningPlan> {
    if !matches!(kind, Kind::OpenCode | Kind::OpenCodeGo) {
        return None;
    }
    let cache = load(state_dir);
    if let Some(model) = cache
        .routes
        .get(kind.credential_id())
        .and_then(|entry| entry.models.iter().find(|model| model.id == model_id))
    {
        // A cached non-reasoning entry is authoritative. Otherwise the reviewed
        // override can add a level the discovery hint omitted.
        let cached = model.reasoning_efforts.as_ref()?;
        if let Some(efforts) = reviewed_reasoning_efforts(*kind, model_id) {
            let efforts = efforts
                .iter()
                .map(|effort| (*effort).to_owned())
                .collect::<Vec<_>>();
            return spore_models::ReasoningPlan::from_discovery(model_id, &efforts);
        }
        return spore_models::ReasoningPlan::from_discovery(model_id, cached);
    }
    let efforts = reviewed_reasoning_efforts(*kind, model_id)?
        .iter()
        .map(|effort| (*effort).to_owned())
        .collect::<Vec<_>>();
    spore_models::ReasoningPlan::from_discovery(model_id, &efforts)
}

/// Provider-reported limits from cached discovery metadata, if both are valid.
///
/// Only routes that publish their model list can provide discovery limits.
/// Values use the same trust bounds as discovery parsing so a hand-edited or
/// corrupted cache cannot widen the context window.
pub fn limits(kind: Kind, state_dir: &Path, model_id: &str) -> Option<(usize, usize)> {
    if !matches!(kind, Kind::OpenCode | Kind::OpenCodeGo) {
        return None;
    }
    let cache = load(state_dir);
    let model = cache
        .routes
        .get(kind.credential_id())?
        .models
        .iter()
        .find(|model| model.id == model_id)?;
    let context = model.context_tokens?;
    let output = model.output_tokens?;
    let plausible = |tokens: usize| {
        (spore_models::discovery::MIN_LIMIT_TOKENS..=spore_models::discovery::MAX_LIMIT_TOKENS)
            .contains(&tokens)
    };
    (context > output && plausible(context) && plausible(output)).then_some((context, output))
}

fn save(state_dir: &Path, cache: &Cache) -> Result<(), ModelError> {
    use std::io::Write;
    let mut temporary = tempfile::NamedTempFile::new_in(state_dir)?;
    temporary.write_all(
        &serde_json::to_vec(cache)
            .map_err(|_| ModelError::Invalid("model cache serialization failed".into()))?,
    )?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(path(state_dir))
        .map_err(|error| ModelError::Io(error.error))?;
    Ok(())
}

/// Resolve the credential for one API route. Environment values take precedence.
///
/// Stored accounts are resolved through the active selected account. OAuth
/// access tokens are accepted only for OpenCode Go; an expired token is
/// refreshed under the same cross-process lock used by subscription providers.
pub fn credential(
    kind: Kind,
    state_dir: &Path,
    environment: Option<String>,
) -> Result<Secret, ModelError> {
    if kind != Kind::OpenAiCompatible
        && let Some(value) = environment
    {
        return resolve_key(None, Some(value.as_str()), None);
    }
    let snapshot = credential_store(state_dir).snapshot()?;
    credential_with(kind, state_dir, Some(&snapshot), environment)
}

fn credential_with(
    kind: Kind,
    state_dir: &Path,
    credentials: Option<&CredentialSnapshot>,
    environment: Option<String>,
) -> Result<Secret, ModelError> {
    let store = credential_store(state_dir);
    let selected_compatible_account = kind == Kind::OpenAiCompatible
        && credentials
            .and_then(|snapshot| snapshot.selected_id(kind.credential_id()))
            .is_some();
    if let Some(value) = environment.filter(|_| !selected_compatible_account) {
        return resolve_key(None, Some(value.as_str()), None);
    }
    let Some(account) =
        credentials.and_then(|snapshot| snapshot.active(kind.credential_id(), now()))
    else {
        return resolve_key(None, None, None);
    };
    if let Credential::ApiKey { key } = &account.credential {
        return Ok(key.clone());
    }
    if kind != Kind::OpenCodeGo {
        return Err(subscription_credential_error());
    }
    let Credential::OAuth {
        access, expires_at, ..
    } = &account.credential
    else {
        unreachable!("credential is either an API key or OAuth")
    };
    if *expires_at > now() {
        return Ok(access.clone());
    }
    refresh_blocking(store, kind, account.id)
}

fn refresh_blocking(
    store: CredentialStore,
    kind: Kind,
    account_id: String,
) -> Result<Secret, ModelError> {
    // The public credential API stays synchronous for command-line callers.
    // A dedicated runtime keeps refresh cancellation and timeouts available
    // even when the caller is already inside a Tokio runtime.
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| {
                ModelError::Provider("OAuth refresh runtime initialization failed".into())
            })?;
        runtime.block_on(credential_async_refresh(
            &store,
            kind,
            &account_id,
            CancellationToken::new(),
        ))
    })
    .join()
    .map_err(|_| ModelError::Provider("OAuth refresh task failed".into()))?
}

async fn credential_async_refresh(
    store: &CredentialStore,
    kind: Kind,
    account_id: &str,
    cancel: CancellationToken,
) -> Result<Secret, ModelError> {
    let credential = refresh_account(store, kind, account_id, cancel).await?;
    let Credential::OAuth { access, .. } = credential else {
        return Err(ModelError::Invalid(
            "OpenCode Go refresh returned the wrong credential type".into(),
        ));
    };
    Ok(access)
}

/// Refresh one stored account under a cross-process lock, then persist with a
/// compare-and-swap on the credential identity. Returns the stored winner when
/// another process refreshed first, so no caller overwrites newer tokens.
pub(crate) async fn refresh_account(
    store: &CredentialStore,
    kind: Kind,
    account_id: &str,
    cancel: CancellationToken,
) -> Result<Credential, ModelError> {
    if kind != Kind::OpenCodeGo {
        // Claude and Codex use the subscription provider, which owns its own
        // refresh lock and compare-and-swap write.
        if matches!(kind, Kind::Claude | Kind::Codex) {
            let model = String::new();
            return spore_models::oauth::SubscriptionProvider::new(
                kind,
                model,
                store.clone(),
                None,
            )?
            .credentials(account_id, cancel)
            .await;
        }
        return Err(subscription_credential_error());
    }
    if cancel.is_cancelled() {
        return Err(ModelError::Cancelled);
    }
    let provider = kind.credential_id();
    let deadline = tokio::time::Instant::now() + REFRESH_LOCK_TIMEOUT;
    let lock_path = store.path().with_extension(format!("{}.refresh", provider));
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    // Ensure the private store directory exists before opening the refresh lock.
    let _ = store.accounts(provider)?;
    let lock = options.open(lock_path)?;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if tokio::time::Instant::now() < deadline => {
                tokio::select! {
                    _ = cancel.cancelled() => return Err(ModelError::Cancelled),
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                }
            }
            Err(_) => {
                return Err(ModelError::Provider(
                    "OAuth refresh lock unavailable".into(),
                ));
            }
        }
    }
    // Re-read under the lock so a concurrent refresh is observed, not overwritten.
    let accounts = store.accounts(provider)?;
    let account = accounts
        .iter()
        .find(|account| account.id == account_id)
        .cloned()
        .ok_or_else(|| {
            ModelError::Invalid("selected account was removed; choose another account".into())
        })?;
    let previous = account.credential;
    let Credential::OAuth { expires_at, .. } = &previous else {
        return Err(ModelError::Invalid(
            "selected account contains the wrong credential type".into(),
        ));
    };
    if *expires_at > now() {
        return Ok(previous);
    }
    let identity = previous.identity();
    let updated = tokio::time::timeout(
        REFRESH_TIMEOUT,
        DeviceFlow::opencode_go()?.refresh(&previous, cancel),
    )
    .await
    .map_err(|_| ModelError::Provider("OpenCode Go token refresh timed out".into()))??;
    store.replace_refreshed(provider, &account.id, &identity, updated)
}

fn subscription_credential_error() -> ModelError {
    ModelError::Invalid(spore_models::SUBSCRIPTION_ROUTE.into())
}

/// List discovered identities for one route, using the private cache unless a refresh is due.
pub async fn list(
    kind: Kind,
    state_dir: &Path,
    token: Option<Secret>,
    endpoint: Option<&str>,
    refresh: bool,
    cancel: CancellationToken,
) -> Result<Report, ModelError> {
    let cache = load(state_dir);
    let (report, _) = list_inner(kind, state_dir, token, endpoint, refresh, cancel, cache).await?;
    Ok(report)
}

async fn list_inner(
    kind: Kind,
    state_dir: &Path,
    token: Option<Secret>,
    endpoint: Option<&str>,
    refresh: bool,
    cancel: CancellationToken,
    mut cache: Cache,
) -> Result<(Report, Cache), ModelError> {
    if !spore_models::discovery::supported(kind) {
        return Err(ModelError::Invalid(spore_models::NO_MODEL_LIST.into()));
    }
    let route = kind.credential_id();
    let at = spore_models::auth::now();
    if kind != Kind::OpenAiCompatible
        && !refresh
        && let Some(entry) = cache.routes.get(route)
        && entry.fresh(at)
    {
        return Ok((
            Report {
                route: route.into(),
                from_cache: true,
                models: entry.models.clone(),
                fetched_at: Some(entry.fetched_at),
            },
            cache,
        ));
    }
    let token = match token {
        Some(token) => token,
        None if kind == Kind::OpenAiCompatible => Secret::new(String::new()),
        None => return Err(ModelError::Invalid(spore_models::NO_API_KEY.into())),
    };
    if kind == Kind::OpenAiCompatible
        && !refresh
        && let Some(endpoint) = endpoint
        && let Some(entry) = compatible_cache()
            .lock()
            .ok()
            .and_then(|cache| cache.get(&compatible_key(endpoint, &token)).cloned())
            .filter(|entry| compatible_fresh(entry, at))
    {
        return Ok((
            Report {
                route: route.into(),
                from_cache: true,
                models: entry.models,
                fetched_at: Some(entry.fetched_at),
            },
            cache,
        ));
    }
    let models = spore_models::discovery::fetch(kind, token.clone(), endpoint, cancel).await?;
    if kind == Kind::OpenAiCompatible {
        if let Some(endpoint) = endpoint
            && let Ok(mut cache) = compatible_cache().lock()
        {
            if cache.len() >= MAX_ROUTES {
                cache.clear();
            }
            cache.insert(
                compatible_key(endpoint, &token),
                Entry {
                    fetched_at: at,
                    models: models.clone(),
                },
            );
            drop(cache);
            if let Ok(mut attempts) = compatible_attempts().lock() {
                attempts.failed.remove(&compatible_key(endpoint, &token));
            }
            compatible_signal().send_modify(|version| *version += 1);
        }
        return Ok((
            Report {
                route: route.into(),
                from_cache: false,
                models,
                fetched_at: Some(at),
            },
            cache,
        ));
    }
    if cache.routes.len() >= MAX_ROUTES && !cache.routes.contains_key(route) {
        return Err(ModelError::Invalid(
            "model cache has reached its route limit".into(),
        ));
    }
    cache.routes.insert(
        route.into(),
        Entry {
            fetched_at: at,
            models: models.clone(),
        },
    );
    save(state_dir, &cache)?;
    Ok((
        Report {
            route: route.into(),
            from_cache: false,
            models,
            fetched_at: Some(at),
        },
        cache,
    ))
}

/// Synchronous listing for command and picker paths. A fresh cache is used
/// without resolving a credential; otherwise the selected account (including
/// an OAuth access token, refreshed when expired) authorizes one bounded fetch.
pub fn list_blocking(
    kind: Kind,
    state_dir: &Path,
    environment: Option<String>,
    endpoint: Option<&str>,
) -> Result<Report, ModelError> {
    let mut cache = load(state_dir);
    let route = kind.credential_id();
    if kind != Kind::OpenAiCompatible
        && let Some(entry) = cache.routes.get(route)
        && entry.fresh(now())
    {
        return Ok(Report {
            route: route.into(),
            from_cache: true,
            models: entry.models.clone(),
            fetched_at: Some(entry.fetched_at),
        });
    }
    let snapshot = credential_store(state_dir).snapshot()?;
    list_blocking_with_credentials(
        kind,
        state_dir,
        Some(&snapshot),
        environment,
        endpoint,
        &mut cache,
    )
}

pub(crate) fn list_blocking_with_credentials(
    kind: Kind,
    state_dir: &Path,
    credentials: Option<&CredentialSnapshot>,
    environment: Option<String>,
    endpoint: Option<&str>,
    cache: &mut Cache,
) -> Result<Report, ModelError> {
    let route = kind.credential_id();
    let at = now();
    if kind != Kind::OpenAiCompatible
        && let Some(entry) = cache.routes.get(route)
        && entry.fresh(at)
    {
        return Ok(Report {
            route: route.into(),
            from_cache: true,
            models: entry.models.clone(),
            fetched_at: Some(entry.fetched_at),
        });
    }
    let token = if kind == Kind::OpenAiCompatible
        && !configured_with(kind, credentials, environment.as_deref())
    {
        Secret::new(String::new())
    } else {
        credential_with(kind, state_dir, credentials, environment)?
    };
    let state = state_dir.to_path_buf();
    let endpoint = endpoint.map(str::to_owned);
    let snapshot = cache.clone();
    let (report, updated) = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| ModelError::Provider("model discovery runtime failed".into()))?;
        runtime.block_on(list_inner(
            kind,
            &state,
            Some(token),
            endpoint.as_deref(),
            false,
            CancellationToken::new(),
            snapshot,
        ))
    })
    .join()
    .map_err(|_| ModelError::Provider("model discovery task failed".into()))??;
    *cache = updated;
    Ok(report)
}

/// Accept a selection only when the exact identity is in the discovered list.
pub fn select(report: &Report, id: &str) -> Result<String, ModelError> {
    report
        .models
        .iter()
        .find(|model| model.id == id)
        .map(|model| model.id.clone())
        .ok_or_else(|| {
            ModelError::Invalid(
                "model identity is not in the discovered list for this route".into(),
            )
        })
}
