//! Private credential store with stable account identities. Secrets never leave this module.
use crate::ModelError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub const STORE_VERSION: u32 = 2;
pub const MAX_ACCOUNTS: usize = 8;
pub const MAX_DETAIL_CHARS: usize = 64;
/// Bound for a quota cooldown. A provider may shorten nothing here.
pub const QUOTA_COOLDOWN_SECONDS: u64 = 900;
/// Provider-reported remaining quota older than this is ignored.
/// Minimum spacing between saved last-used updates for one account.
pub const LAST_USED_GRANULARITY: u64 = 60;
pub const REMAINING_FRESH_SECONDS: u64 = 1800;
/// A provider-reported reset further out than this is treated as unknown, so a
/// single bad report cannot block a route forever.
pub const MAX_RESET_SECONDS: u64 = 32 * 24 * 60 * 60;
/// A healthy account at or below this remaining 5h percentage yields to a
/// sibling account before the next request is sent.
pub const FIVE_HOUR_SWITCH_PERCENT: u8 = 5;

/// Current UTC time in seconds. Health records and refreshes use the same clock.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);
impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
    /// Non-secret identity for compare-and-set refresh writes.
    pub fn digest(&self) -> String {
        format!("{:x}", Sha256::digest(self.0.as_bytes()))
    }
}
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Credential {
    ApiKey {
        key: Secret,
    },
    OAuth {
        access: Secret,
        refresh: Secret,
        expires_at: u64,
        #[serde(default)]
        account_id: Option<String>,
        #[serde(default)]
        org_id: Option<String>,
    },
}
impl Credential {
    pub fn api_key(key: impl Into<String>) -> Self {
        Self::ApiKey {
            key: Secret::new(key),
        }
    }
    /// Stable non-secret identity used to bind a refresh write to one credential.
    /// Account email carried in a Codex access token. Other credentials have
    /// none locally. The token is only decoded, never validated.
    pub fn email(&self) -> Option<String> {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let Self::OAuth { access, .. } = self else {
            return None;
        };
        let bytes = URL_SAFE_NO_PAD
            .decode(access.expose().split('.').nth(1)?)
            .ok()?;
        let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        let email = claims["https://api.openai.com/profile"]["email"]
            .as_str()
            .or_else(|| claims["email"].as_str())?;
        valid_email(email).then(|| email.to_owned())
    }
    pub fn identity(&self) -> String {
        match self {
            Self::ApiKey { key } => format!("api-key:{}", key.digest()),
            Self::OAuth { refresh, .. } => format!("oauth:{}", refresh.digest()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    #[default]
    Ok,
    Quota,
    Error,
}

/// Bounded account health. It holds fixed labels, never provider text.
/// Unknown fields are ignored so a newer build can add one while an older
/// server process still runs; bounds are checked by [`Health::validate`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Health {
    pub state: HealthState,
    pub checked_at: u64,
    pub cooldown_until: u64,
    pub remaining_percent: Option<u8>,
    /// Provider-reported remaining percent of the rolling 5h window. `None`
    /// means it was never reported, so selection falls back to
    /// [`Health::remaining_percent`].
    pub five_hour_percent: Option<u8>,
    pub five_hour_at: u64,
    /// Unix seconds when the exhausted window the provider reported resets. A
    /// route is skipped until then even after the short quota cooldown lapses.
    /// Zero is unknown.
    pub reset_at: u64,
    pub detail: Option<String>,
}
impl Health {
    pub fn quota(detail: &'static str, at: u64, remaining_percent: Option<u8>) -> Self {
        Self {
            state: HealthState::Quota,
            checked_at: at,
            cooldown_until: at.saturating_add(QUOTA_COOLDOWN_SECONDS),
            remaining_percent: remaining_percent.map(|value| value.min(100)),
            five_hour_percent: None,
            five_hour_at: 0,
            reset_at: 0,
            detail: Some(detail.into()),
        }
    }
    pub fn error(detail: &'static str, at: u64) -> Self {
        Self {
            state: HealthState::Error,
            checked_at: at,
            cooldown_until: at.saturating_add(60),
            remaining_percent: None,
            five_hour_percent: None,
            five_hour_at: 0,
            reset_at: 0,
            detail: Some(detail.into()),
        }
    }
    pub fn ok(at: u64) -> Self {
        Self {
            state: HealthState::Ok,
            checked_at: at,
            cooldown_until: 0,
            remaining_percent: None,
            five_hour_percent: None,
            five_hour_at: 0,
            reset_at: 0,
            detail: None,
        }
    }
    /// Remaining quota percentage reported recently by the provider.
    fn fresh_remaining(&self, at: u64) -> Option<u8> {
        (at.saturating_sub(self.checked_at) <= REMAINING_FRESH_SECONDS)
            .then_some(self.remaining_percent)
            .flatten()
    }
    /// Lowest fresh remaining percent across the 5h, 7d, and 30d windows. The
    /// 5h value is reported on its own; the reported minimum already covers
    /// the weekly and monthly windows. Either one nearly empty is enough.
    fn switch_percent(&self, at: u64) -> Option<u8> {
        let five_hour = (at.saturating_sub(self.five_hour_at) <= REMAINING_FRESH_SECONDS)
            .then_some(self.five_hour_percent)
            .flatten();
        [five_hour, self.fresh_remaining(at)]
            .into_iter()
            .flatten()
            .min()
    }
    fn nearly_exhausted(&self, at: u64) -> bool {
        self.state == HealthState::Ok
            && self
                .switch_percent(at)
                .is_some_and(|value| value <= FIVE_HOUR_SWITCH_PERCENT)
    }
    fn usable(&self, at: u64) -> bool {
        !matches!(self.state, HealthState::Quota | HealthState::Error) || self.cooldown_until <= at
    }
    /// The exhausted window the provider reported has not reset yet. Absurd
    /// reset times are ignored so a bad report cannot park a route for long.
    fn blocked(&self, at: u64) -> bool {
        self.reset_at > at && self.reset_at <= at.saturating_add(MAX_RESET_SECONDS)
    }
    /// The account can start a request now: no cooldown and no exhausted
    /// window with a reset still ahead.
    fn selectable(&self, at: u64) -> bool {
        self.usable(at) && !self.blocked(at)
    }
    fn validate(&self) -> Result<(), ModelError> {
        if self.cooldown_until.saturating_sub(self.checked_at) > QUOTA_COOLDOWN_SECONDS {
            return Err(ModelError::Invalid("account cooldown is too long".into()));
        }
        if self
            .detail
            .as_ref()
            .is_some_and(|detail| detail.len() > MAX_DETAIL_CHARS || detail.contains(['\r', '\n']))
        {
            return Err(ModelError::Invalid("account detail is invalid".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    pub credential: Credential,
    #[serde(default)]
    pub health: Health,
    /// Unix seconds of the last request sent with this account. Zero is unknown.
    #[serde(default)]
    pub last_used_at: u64,
}

/// Authentication method behind an account. It carries no credential material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    #[serde(rename = "oauth")]
    OAuth,
    ApiKey,
}

/// Metadata for display. It never contains a secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountSummary {
    pub id: String,
    pub label: Option<String>,
    pub selected: bool,
    pub state: HealthState,
    pub remaining_percent: Option<u8>,
    pub cooldown_until: u64,
    pub last_used_at: u64,
    pub kind: AccountKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}
impl Account {
    pub fn summary(&self, selected: bool) -> AccountSummary {
        AccountSummary {
            id: self.id.clone(),
            label: self.label.clone().or_else(|| self.credential.email()),
            selected,
            state: self.health.state,
            remaining_percent: self.health.remaining_percent,
            cooldown_until: self.health.cooldown_until,
            last_used_at: self.last_used_at,
            kind: match &self.credential {
                Credential::OAuth { .. } => AccountKind::OAuth,
                Credential::ApiKey { .. } => AccountKind::ApiKey,
            },
            expires_at: match &self.credential {
                Credential::OAuth { expires_at, .. } => Some(*expires_at),
                Credential::ApiKey { .. } => None,
            },
        }
    }
}

/// A reset time in the near future, else zero for unknown.
fn known_reset(reset_at: u64, at: u64) -> u64 {
    if reset_at > at && reset_at <= at.saturating_add(MAX_RESET_SECONDS) {
        reset_at
    } else {
        0
    }
}

pub fn resolve_key(
    explicit: Option<&str>,
    environment: Option<&str>,
    stored: Option<&str>,
) -> Result<Secret, ModelError> {
    let value = explicit
        .or(environment)
        .or(stored)
        .ok_or_else(|| ModelError::Invalid(crate::NO_API_KEY.into()))?;
    if value.trim().is_empty() || value.trim() != value || value.contains(['\r', '\n']) {
        return Err(ModelError::Invalid(
            "API key is empty or contains invalid whitespace".into(),
        ));
    }
    Ok(Secret::new(value))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Store {
    version: u32,
    #[serde(default)]
    accounts: BTreeMap<String, Vec<Account>>,
    #[serde(default)]
    selected: BTreeMap<String, String>,
    /// Provider priority order, stored as account ids. An id that is absent from
    /// this list keeps its stored insertion position after the ranked ids.
    #[serde(default)]
    order: BTreeMap<String, Vec<String>>,
}
impl Default for Store {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            accounts: BTreeMap::new(),
            selected: BTreeMap::new(),
            order: BTreeMap::new(),
        }
    }
}

fn active_account(store: &Store, provider: &str, at: u64) -> Option<Account> {
    let accounts = ordered_accounts(store, provider);
    let selected = store.selected.get(provider);
    let current = accounts
        .iter()
        .find(|account| Some(&account.id) == selected && account.health.selectable(at))
        .or_else(|| {
            accounts
                .iter()
                .find(|account| account.health.selectable(at))
        })?;
    // A nearly exhausted account yields to a usable sibling that is unknown
    // or has more quota left. The stored selection is not changed.
    if current.health.nearly_exhausted(at) {
        let best = accounts
            .iter()
            .filter(|account| account.id != current.id && account.health.selectable(at))
            .filter(|account| !account.health.nearly_exhausted(at))
            .max_by_key(|account| account.health.switch_percent(at).unwrap_or(0));
        if let Some(best) = best {
            return Some(best.clone());
        }
    }
    Some(current.clone())
}

/// A consistent read of the credential store for one operation. It never
/// locks or reads the file again; a refresh still re-reads under its lock.
#[derive(Clone, Debug, Default)]
pub struct CredentialSnapshot {
    store: Store,
}

impl CredentialStore {
    pub fn snapshot(&self) -> Result<CredentialSnapshot, ModelError> {
        let (_lock, store) = self.read_locked()?;
        Ok(CredentialSnapshot { store })
    }
}

impl CredentialSnapshot {
    pub fn accounts(&self, provider: &str) -> Vec<Account> {
        ordered_accounts(&self.store, provider)
    }
    pub fn selected_id(&self, provider: &str) -> Option<String> {
        self.store.selected.get(provider).cloned()
    }
    pub fn active(&self, provider: &str, at: u64) -> Option<Account> {
        active_account(&self.store, provider, at)
    }
}

fn accounts_of<'a>(store: &'a mut Store, provider: &str) -> &'a mut Vec<Account> {
    store.accounts.entry(provider.into()).or_default()
}

/// Accounts of one provider in priority order. Ids that the stored order does
/// not name keep their insertion position after the ranked ids, so a store
/// written before the order existed still reads in insertion order.
fn ordered_accounts(store: &Store, provider: &str) -> Vec<Account> {
    let accounts = store.accounts.get(provider).cloned().unwrap_or_default();
    let Some(order) = store.order.get(provider).filter(|order| !order.is_empty()) else {
        return accounts;
    };
    let mut ordered: Vec<Account> = Vec::with_capacity(accounts.len());
    for id in order {
        if let Some(account) = accounts
            .iter()
            .find(|account| &account.id == id && !ordered.iter().any(|ranked| &ranked.id == id))
        {
            ordered.push(account.clone());
        }
    }
    for account in accounts {
        if !ordered.iter().any(|ranked| ranked.id == account.id) {
            ordered.push(account);
        }
    }
    ordered
}

#[derive(Clone)]
pub struct CredentialStore {
    path: PathBuf,
    legacy: Option<PathBuf>,
}
impl CredentialStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path, legacy: None }
    }
    /// Use `legacy` as a read-only source when `path` does not exist yet.
    pub fn with_legacy(path: PathBuf, legacy: PathBuf) -> Self {
        Self {
            path,
            legacy: Some(legacy),
        }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    fn lock(&self) -> Result<File, ModelError> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| ModelError::Invalid("credential path needs a parent".into()))?;
        if !parent.exists() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)?;
            }
            #[cfg(not(unix))]
            fs::create_dir_all(parent)?;
        }
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let lock = options.open(self.path.with_extension("lock"))?;
        // A bounded retry absorbs short same-process/host contention without
        // blocking an async worker indefinitely.
        for attempt in 0..50 {
            match lock.try_lock() {
                Ok(()) => return Ok(lock),
                Err(std::fs::TryLockError::WouldBlock) if attempt < 49 => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(ModelError::CredentialStoreBusy);
                }
                Err(std::fs::TryLockError::Error(error)) => {
                    return Err(ModelError::Io(error));
                }
            }
        }
        Err(ModelError::CredentialStoreBusy)
    }
    fn read(&self, path: &Path) -> Result<Option<Store>, ModelError> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let file = match options.open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if file.metadata()?.permissions().mode() & 0o077 != 0 {
                return Err(ModelError::Invalid(
                    "credential file must be owner-only".into(),
                ));
            }
        }
        if file.metadata()?.len() > 1_048_576 {
            return Err(ModelError::Invalid("credential store is too large".into()));
        }
        let mut bytes = Vec::new();
        file.take(1_048_577).read_to_end(&mut bytes)?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| {
            ModelError::Invalid("credential store is invalid JSON; contents were not logged".into())
        })?;
        if value.get("version").is_some() {
            let store: Store = serde_json::from_value(value).map_err(|_| {
                ModelError::Invalid("credential store has an invalid schema".into())
            })?;
            if store.version != STORE_VERSION {
                return Err(ModelError::Invalid(
                    "credential store version is not supported".into(),
                ));
            }
            Ok(Some(store))
        } else {
            migrate(value).map(Some)
        }
    }
    /// Write atomically with owner-only permissions.
    fn write(&self, store: &Store) -> Result<(), ModelError> {
        let mut temporary =
            tempfile::NamedTempFile::new_in(self.path.parent().expect("validated parent"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temporary
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        let bytes = serde_json::to_vec(store)
            .map_err(|_| ModelError::Invalid("credential serialization failed".into()))?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(&self.path)
            .map_err(|error| ModelError::Io(error.error))?;
        File::open(self.path.parent().expect("validated parent"))?.sync_all()?;
        Ok(())
    }
    fn read_locked(&self) -> Result<(File, Store), ModelError> {
        let lock = self.lock()?;
        if let Some(store) = self.read(&self.path)? {
            return Ok((lock, store));
        }
        // Migrate the legacy root file once, under the canonical lock, without
        // changing or deleting the source. A later read prefers the new file.
        if let Some(legacy) = &self.legacy
            && let Some(store) = self.read(legacy)?
        {
            self.write(&store)?;
            return Ok((lock, store));
        }
        Ok((lock, Store::default()))
    }
    fn update<T>(
        &self,
        change: impl FnOnce(&mut Store) -> Result<T, ModelError>,
    ) -> Result<T, ModelError> {
        let (_lock, mut store) = self.read_locked()?;
        let value = change(&mut store)?;
        self.write(&store)?;
        Ok(value)
    }
}
impl CredentialStore {
    pub fn accounts(&self, provider: &str) -> Result<Vec<Account>, ModelError> {
        let (_lock, store) = self.read_locked()?;
        Ok(ordered_accounts(&store, provider))
    }
    pub fn summaries(&self, provider: &str) -> Result<Vec<AccountSummary>, ModelError> {
        let (_lock, store) = self.read_locked()?;
        let selected = store.selected.get(provider);
        Ok(ordered_accounts(&store, provider)
            .iter()
            .map(|account| account.summary(selected == Some(&account.id)))
            .collect())
    }
    /// Summaries for every stored provider, keyed by provider route.
    pub fn summaries_all(&self) -> Result<BTreeMap<String, Vec<AccountSummary>>, ModelError> {
        let (_lock, store) = self.read_locked()?;
        Ok(store
            .accounts
            .keys()
            .map(|provider| {
                let selected = store.selected.get(provider);
                let accounts = ordered_accounts(&store, provider)
                    .iter()
                    .map(|account| account.summary(selected == Some(&account.id)))
                    .collect();
                (provider.clone(), accounts)
            })
            .collect())
    }
    pub fn selected_id(&self, provider: &str) -> Result<Option<String>, ModelError> {
        let (_lock, store) = self.read_locked()?;
        Ok(store.selected.get(provider).cloned())
    }
    /// The selected account, else the first usable account. Never returns an exhausted account first.
    pub fn active(&self, provider: &str, at: u64) -> Result<Option<Account>, ModelError> {
        // Read once: separate accounts/selected reads take the lock twice and
        // can observe a transient busy lock under concurrent tests or callers.
        let (_lock, store) = self.read_locked()?;
        Ok(active_account(&store, provider, at))
    }
    /// The next usable account after `after` in stored order. Stops at one rotation cycle.
    pub fn next_usable(
        &self,
        provider: &str,
        after: Option<&str>,
        at: u64,
    ) -> Result<Option<Account>, ModelError> {
        let accounts = self.accounts(provider)?;
        let index = after
            .and_then(|id| accounts.iter().position(|account| account.id == id))
            .map_or(0, |index| index + 1);
        Ok(accounts
            .iter()
            .skip(index)
            .chain(accounts.iter().take(index))
            .find(|account| account.health.selectable(at) && Some(account.id.as_str()) != after)
            .cloned())
    }
    /// Move one account up (`delta` -1) or down (`delta` 1) in its provider
    /// priority order and persist the new order. A move clears the stored single
    /// selection, so the priority order decides the active account. Returns
    /// false when the account exists but cannot move further.
    pub fn move_account(&self, provider: &str, id: &str, delta: i8) -> Result<bool, ModelError> {
        if delta != -1 && delta != 1 {
            return Err(ModelError::Invalid("account move is -1 or 1".into()));
        }
        self.update(|store| {
            if !store
                .accounts
                .get(provider)
                .is_some_and(|accounts| accounts.iter().any(|account| account.id == id))
            {
                return Err(ModelError::Invalid("account does not exist".into()));
            }
            let mut order: Vec<String> = ordered_accounts(store, provider)
                .into_iter()
                .map(|account| account.id)
                .collect();
            let index = order
                .iter()
                .position(|candidate| candidate == id)
                .ok_or_else(|| ModelError::Invalid("account does not exist".into()))?;
            let target = if delta < 0 {
                index.checked_sub(1)
            } else {
                (index + 1 < order.len()).then_some(index + 1)
            };
            let Some(target) = target else {
                return Ok(false);
            };
            order.swap(index, target);
            store.order.insert(provider.into(), order);
            store.selected.remove(provider);
            Ok(true)
        })
    }
    pub fn add_account(
        &self,
        provider: &str,
        credential: Credential,
        label: Option<String>,
    ) -> Result<Account, ModelError> {
        validate_label(label.as_deref())?;
        self.update(|store| {
            let accounts = accounts_of(store, provider);
            if accounts.len() >= MAX_ACCOUNTS {
                return Err(ModelError::Invalid(
                    "account pool has reached its limit".into(),
                ));
            }
            let account = Account {
                id: unique_id(accounts, provider),
                label,
                credential,
                health: Health::default(),
                last_used_at: 0,
            };
            accounts.push(account.clone());
            Ok(account)
        })
    }
    /// Add an account, or replace the credential of an identical existing identity.
    pub fn upsert_account(
        &self,
        provider: &str,
        credential: Credential,
    ) -> Result<Account, ModelError> {
        let identity = credential.identity();
        self.update(|store| {
            let accounts = accounts_of(store, provider);
            if let Some(account) = accounts
                .iter_mut()
                .find(|account| account.credential.identity() == identity)
            {
                account.credential = credential;
                account.health = Health::default();
                return Ok(account.clone());
            }
            if accounts.len() >= MAX_ACCOUNTS {
                return Err(ModelError::Invalid(
                    "account pool has reached its limit".into(),
                ));
            }
            let account = Account {
                id: unique_id(accounts, provider),
                label: None,
                credential,
                health: Health::default(),
                last_used_at: 0,
            };
            accounts.push(account.clone());
            Ok(account)
        })
    }
    /// Record that a request used this account. Writes are throttled to once
    /// per minute so busy sessions do not rewrite the credential file.
    pub fn touch(&self, provider: &str, id: &str, at: u64) -> Result<(), ModelError> {
        let recent = self.accounts(provider)?.iter().any(|account| {
            account.id == id && at.saturating_sub(account.last_used_at) < LAST_USED_GRANULARITY
        });
        if recent {
            return Ok(());
        }
        self.update(|store| {
            if let Some(account) = accounts_of(store, provider)
                .iter_mut()
                .find(|account| account.id == id)
            {
                account.last_used_at = at;
            }
            Ok(())
        })
    }
    /// Set a label only when the account has none.
    pub fn label_if_empty(&self, provider: &str, id: &str, label: &str) -> Result<(), ModelError> {
        validate_label(Some(label))?;
        self.update(|store| {
            if let Some(account) = accounts_of(store, provider)
                .iter_mut()
                .find(|account| account.id == id && account.label.is_none())
            {
                account.label = Some(label.to_owned());
            }
            Ok(())
        })
    }
    pub fn remove_account(&self, provider: &str, id: &str) -> Result<bool, ModelError> {
        self.update(|store| {
            let accounts = accounts_of(store, provider);
            let before = accounts.len();
            accounts.retain(|account| account.id != id);
            let removed = accounts.len() != before;
            if removed
                && store
                    .selected
                    .get(provider)
                    .is_some_and(|value| value == id)
            {
                store.selected.remove(provider);
            }
            if removed && let Some(order) = store.order.get_mut(provider) {
                order.retain(|candidate| candidate != id);
            }
            Ok(removed)
        })
    }
    pub fn select(&self, provider: &str, id: Option<&str>) -> Result<(), ModelError> {
        self.update(|store| {
            match id {
                Some(id) => {
                    if !accounts_of(store, provider)
                        .iter()
                        .any(|account| account.id == id)
                    {
                        return Err(ModelError::Invalid("account does not exist".into()));
                    }
                    store.selected.insert(provider.into(), id.into());
                }
                None => {
                    store.selected.remove(provider);
                }
            }
            Ok(())
        })
    }
    /// Record provider-reported remaining quota. Zero blocks the account until
    /// `reset_at` or until a fresh report confirms recovery.
    pub fn record_remaining(
        &self,
        provider: &str,
        id: &str,
        percent: u8,
        reset_at: u64,
        at: u64,
    ) -> Result<(), ModelError> {
        self.update(|store| {
            let Some(account) = accounts_of(store, provider)
                .iter_mut()
                .find(|account| account.id == id)
            else {
                return Ok(());
            };
            let health = &mut account.health;
            if health.state == HealthState::Error {
                return Ok(());
            }
            // A fresh positive report supersedes an earlier empty window.
            // Keep rejection cooldowns when no empty window was reported.
            if percent > 0
                && health.state == HealthState::Quota
                && health.remaining_percent == Some(0)
            {
                health.state = HealthState::Ok;
            }
            health.remaining_percent = Some(percent.min(100));
            health.reset_at = known_reset(reset_at, at);
            if health.state == HealthState::Ok {
                health.checked_at = at;
                if percent == 0 {
                    health.state = HealthState::Quota;
                    health.cooldown_until = at.saturating_add(QUOTA_COOLDOWN_SECONDS);
                    health.detail = Some("quota exhausted".into());
                } else {
                    health.cooldown_until = 0;
                    health.detail = None;
                }
            }
            Ok(())
        })
    }
    /// Mark an account quota-exhausted after a rejection. The provider-reported
    /// windows and their reset time are kept, so selection knows when the route
    /// can serve again instead of retrying it every cooldown.
    pub fn mark_quota(&self, provider: &str, id: &str, at: u64) -> Result<(), ModelError> {
        self.update(|store| {
            let Some(account) = accounts_of(store, provider)
                .iter_mut()
                .find(|account| account.id == id)
            else {
                return Err(ModelError::Invalid("account does not exist".into()));
            };
            account.health.state = HealthState::Quota;
            account.health.checked_at = at;
            account.health.cooldown_until = at.saturating_add(QUOTA_COOLDOWN_SECONDS);
            account.health.detail = Some("quota exhausted".into());
            Ok(())
        })
    }
    /// Whether the provider still has an account that can start a request. An
    /// empty pool leaves the decision to the caller, which may hold an
    /// environment key instead.
    pub fn has_quota(&self, provider: &str, at: u64) -> Result<bool, ModelError> {
        let (_lock, store) = self.read_locked()?;
        Ok(store.accounts.get(provider).is_none_or(|accounts| {
            accounts.is_empty() || accounts.iter().any(|account| account.health.selectable(at))
        }))
    }
    /// Record the provider-reported remaining percent of the rolling 5h window.
    /// Selection switches away from the account before the next request when
    /// this value is at or below [`FIVE_HOUR_SWITCH_PERCENT`]. Only percentages
    /// are stored, never provider text, and the timestamp decides freshness.
    pub fn record_five_hour(
        &self,
        provider: &str,
        id: &str,
        percent: u8,
        at: u64,
    ) -> Result<(), ModelError> {
        self.update(|store| {
            let Some(account) = accounts_of(store, provider)
                .iter_mut()
                .find(|account| account.id == id)
            else {
                return Ok(());
            };
            account.health.five_hour_percent = Some(percent.min(100));
            account.health.five_hour_at = at;
            Ok(())
        })
    }
    pub fn set_health(&self, provider: &str, id: &str, health: Health) -> Result<(), ModelError> {
        health.validate()?;
        self.update(|store| {
            let account = accounts_of(store, provider)
                .iter_mut()
                .find(|account| account.id == id)
                .ok_or_else(|| ModelError::Invalid("account does not exist".into()))?;
            account.health = health;
            Ok(())
        })
    }
    /// Replace a credential only when the stored identity still matches the expected one.
    /// Returns the credential that remains stored, which is the winner of a refresh race.
    pub fn replace_refreshed(
        &self,
        provider: &str,
        id: &str,
        expected_identity: &str,
        updated: Credential,
    ) -> Result<Credential, ModelError> {
        self.update(|store| {
            let account = accounts_of(store, provider)
                .iter_mut()
                .find(|account| account.id == id)
                .ok_or_else(|| ModelError::Invalid("account does not exist".into()))?;
            if account.credential.identity() != expected_identity {
                return Ok(account.credential.clone());
            }
            account.credential = updated.clone();
            Ok(updated)
        })
    }
    /// Legacy single-credential read for configured-state checks. Health does not hide credentials.
    pub fn get(&self, provider: &str) -> Result<Option<Credential>, ModelError> {
        let (_lock, store) = self.read_locked()?;
        let selected = store.selected.get(provider);
        let accounts = store.accounts.get(provider);
        Ok(accounts.and_then(|accounts| {
            accounts
                .iter()
                .find(|account| Some(&account.id) == selected)
                .or_else(|| accounts.first())
                .map(|account| account.credential.clone())
        }))
    }
    /// Legacy write. It replaces the selected or first account and never adds a duplicate slot.
    pub fn put(&self, provider: &str, credential: Credential) -> Result<(), ModelError> {
        self.update(|store| {
            let selected = store.selected.get(provider).cloned();
            let accounts = accounts_of(store, provider);
            let position = accounts
                .iter()
                .position(|account| Some(&account.id) == selected.as_ref())
                .or(if accounts.is_empty() { None } else { Some(0) });
            match position {
                Some(index) => {
                    let account = &mut accounts[index];
                    account.credential = credential;
                    account.health = Health::default();
                }
                None => {
                    let id = unique_id(accounts, provider);
                    accounts.push(Account {
                        id,
                        label: None,
                        credential,
                        health: Health::default(),
                        last_used_at: 0,
                    });
                }
            }
            Ok(())
        })
    }
    /// Remove every account and the selection for one provider.
    pub fn remove(&self, provider: &str) -> Result<(), ModelError> {
        self.update(|store| {
            store.accounts.remove(provider);
            store.selected.remove(provider);
            Ok(())
        })
    }
}

/// A displayable address: bounded, single line, with one `@`.
pub fn valid_email(email: &str) -> bool {
    !email.is_empty()
        && email.len() <= MAX_DETAIL_CHARS
        && email.matches('@').count() == 1
        && !email.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn validate_label(label: Option<&str>) -> Result<(), ModelError> {
    if label.is_some_and(|label| {
        label.is_empty()
            || label.len() > MAX_DETAIL_CHARS
            || label.contains(['\r', '\n'])
            || label.trim() != label
    }) {
        return Err(ModelError::Invalid("account label is invalid".into()));
    }
    Ok(())
}

fn unique_id(accounts: &[Account], provider: &str) -> String {
    for _ in 0..8 {
        let id = format!("account-{:016x}", rand::random::<u64>());
        if !accounts.iter().any(|account| account.id == id) {
            return id;
        }
    }
    // Deterministic fallback keeps a write possible instead of failing on random repetition.
    let mut index = accounts.len();
    loop {
        let id = format!(
            "account-{:016x}",
            Sha256::digest(format!("{provider}:{index}").as_bytes())[..8]
                .iter()
                .fold(0u64, |value, byte| value << 8 | u64::from(*byte))
        );
        if !accounts.iter().any(|account| account.id == id) {
            return id;
        }
        index += 1;
    }
}

/// Migrate the provider-keyed map to account records with stable derived identities.
fn migrate(value: serde_json::Value) -> Result<Store, ModelError> {
    let legacy: BTreeMap<String, Credential> = serde_json::from_value(value)
        .map_err(|_| ModelError::Invalid("credential store has an invalid schema".into()))?;
    let mut store = Store {
        version: STORE_VERSION,
        ..Default::default()
    };
    for (provider, credential) in legacy {
        let id = format!(
            "account-{:016x}",
            &Sha256::digest(format!("legacy:{provider}").as_bytes())[..8]
                .iter()
                .fold(0u64, |value, byte| value << 8 | u64::from(*byte))
        );
        store.accounts.insert(
            provider,
            vec![Account {
                id,
                label: None,
                credential,
                health: Health::default(),
                last_used_at: 0,
            }],
        );
    }
    Ok(store)
}
