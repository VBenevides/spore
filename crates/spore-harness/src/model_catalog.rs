//! Stored additions to the bundled model catalog. The bundle stays the
//! reviewed source of truth. This store only adds models that the public Pi
//! catalog lists after the bundle was built, and nothing in it holds a
//! credential. A refresh never removes a model, so a pinned session keeps its
//! limits and reasoning levels after a provider retires a model.
use crate::config::Config;
use serde::{Deserialize, Serialize};
use spore_models::{
    ModelError,
    auth::now,
    catalog::{self, CatalogModel},
    http::Kind,
    remote::{self, Fetched, Source},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

pub const FILE: &str = "model-catalog.json";
pub const VERSION: u32 = 1;
/// Seconds before a source is asked again. An unchanged list costs one
/// conditional request that the server answers without a body.
pub const REFRESH_INTERVAL_SECONDS: u64 = 4 * 60 * 60;
/// Environment variable that replaces the catalog base URL.
pub const URL_VARIABLE: &str = "SPORE_MODEL_CATALOG_URL";
/// Environment variable that turns network refresh off when set to `0`, `off`,
/// `false`, or `no`. Stored additions still apply.
pub const REFRESH_VARIABLE: &str = "SPORE_MODEL_CATALOG_REFRESH";
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const REFRESH_DEADLINE: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Store {
    pub version: u32,
    #[serde(default)]
    pub sources: BTreeMap<String, Stored>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stored {
    /// Time of the last successful check, including a `304` answer.
    pub checked_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// Models that the bundle lacked. The list only grows.
    #[serde(default)]
    pub models: Vec<CatalogModel>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Outcome {
    /// Sources that were asked.
    pub checked: usize,
    /// Models that this process added to its catalog.
    pub added: usize,
    /// Sources that failed, with a fixed reason and no URL.
    pub failed: Vec<String>,
}

fn path(state_dir: &Path) -> PathBuf {
    state_dir.join(FILE)
}

/// Read the store. A missing, oversized, corrupt, or unknown-version file is an
/// empty store, never an error and never trusted.
pub fn load(state_dir: &Path) -> Store {
    let empty = Store {
        version: VERSION,
        sources: BTreeMap::new(),
    };
    let file = path(state_dir);
    let Ok(metadata) = std::fs::metadata(&file) else {
        return empty;
    };
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return empty;
    }
    let Ok(bytes) = std::fs::read(&file) else {
        return empty;
    };
    serde_json::from_slice::<Store>(&bytes)
        .ok()
        .filter(|store| store.version == VERSION)
        .unwrap_or(empty)
}

fn save(state_dir: &Path, store: &Store) -> Result<(), ModelError> {
    use std::io::Write;
    let mut temporary = tempfile::NamedTempFile::new_in(state_dir)?;
    temporary.write_all(
        &serde_json::to_vec(store)
            .map_err(|_| ModelError::Invalid("model catalog serialization failed".into()))?,
    )?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(path(state_dir))
        .map_err(|error| ModelError::Io(error.error))?;
    Ok(())
}

/// Add the stored models to this process. Reads one small file and does no
/// network I/O. Calling it again is safe, because a known model is skipped.
pub fn apply(state_dir: &Path) -> usize {
    let store = load(state_dir);
    catalog::extend(store.sources.into_values().flat_map(|stored| stored.models))
}

fn same(a: &CatalogModel, b: &CatalogModel) -> bool {
    a.provider == b.provider && a.id == b.id
}

/// Merge a fetched list into a stored one. Models that the bundle has are
/// skipped, because the bundle wins. A model that is already stored takes the
/// newer data, and a model that the provider dropped stays. Returns false when
/// the cap would be exceeded, so the caller keeps the earlier list.
fn merge(stored: &mut Stored, fetched: Vec<CatalogModel>, others: usize) -> bool {
    let bundled = |model: &CatalogModel| catalog::models().iter().any(|other| same(other, model));
    // A newer bundle can include a model that an older run stored.
    let mut merged = stored.models.clone();
    merged.retain(|model| !bundled(model));
    for model in fetched {
        if bundled(&model) {
            continue;
        }
        match merged.iter_mut().find(|existing| same(existing, &model)) {
            Some(existing) => *existing = model,
            None => merged.push(model),
        }
    }
    if merged.len() + others > catalog::MAX_EXTRA {
        return false;
    }
    stored.models = merged;
    true
}

fn fresh(stored: Option<&Stored>, at: u64) -> bool {
    stored.is_some_and(|stored| at.saturating_sub(stored.checked_at) < REFRESH_INTERVAL_SECONDS)
}

/// Ask each public catalog for new models and store the additions. A source that
/// was checked within [`REFRESH_INTERVAL_SECONDS`] is skipped unless `force` is set.
/// One failed source never blocks the others or damages stored data.
pub async fn refresh(
    state_dir: &Path,
    base: &str,
    sources: &[Source],
    force: bool,
    cancel: CancellationToken,
) -> Outcome {
    let mut outcome = Outcome::default();
    for source in sources.iter().copied() {
        let at = now();
        let stored = load(state_dir).sources.get(source.id).cloned();
        if !force && fresh(stored.as_ref(), at) {
            continue;
        }
        outcome.checked += 1;
        let etag = stored.as_ref().and_then(|stored| stored.etag.clone());
        let fetched = remote::fetch(base, &source, etag.as_deref(), cancel.clone()).await;
        if let Err(reason) = record(state_dir, &source, stored, fetched, at) {
            outcome.failed.push(format!("{}: {reason}", source.id));
        }
        if cancel.is_cancelled() {
            break;
        }
    }
    outcome.added = apply(state_dir);
    outcome
}

fn record(
    state_dir: &Path,
    source: &Source,
    stored: Option<Stored>,
    fetched: Result<Fetched, ModelError>,
    at: u64,
) -> Result<(), &'static str> {
    let mut stored = stored.unwrap_or_default();
    match fetched {
        Ok(Fetched::NotModified) => stored.checked_at = at,
        Ok(Fetched::Updated { etag, models }) => {
            // Count the other sources so the whole store stays inside the cap.
            let others = load(state_dir)
                .sources
                .iter()
                .filter(|(id, _)| id.as_str() != source.id)
                .map(|(_, stored)| stored.models.len())
                .sum();
            if !merge(&mut stored, models, others) {
                return Err("stored list would exceed its limit");
            }
            stored.checked_at = at;
            stored.etag = etag;
        }
        Err(_) => return Err("request failed"),
    }
    // Re-read just before the write so another process's sources survive.
    let mut current = load(state_dir);
    current.version = VERSION;
    current.sources.insert(source.id.to_owned(), stored);
    save(state_dir, &current).map_err(|_| "store could not be written")
}

/// The catalog base URL, which an environment variable can replace.
pub fn base_url() -> String {
    std::env::var(URL_VARIABLE)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| remote::BASE_URL.to_owned())
}

/// Whether a refresh setting allows network access.
pub fn enabled_for(value: Option<&str>) -> bool {
    !value.is_some_and(|value| {
        ["0", "off", "false", "no"]
            .iter()
            .any(|off| value.trim().eq_ignore_ascii_case(off))
    })
}

/// Sources whose routes have a stored account or an environment key. A route
/// the user never set up costs no request. The request carries no credential,
/// so an account that is out of quota or cooling down still counts.
pub fn configured_sources(state_dir: &Path) -> Vec<Source> {
    let credentials = crate::state::credential_store(state_dir);
    let ready = |kind: Kind| {
        std::env::var(kind.api_key_variable()).is_ok_and(|value| !value.trim().is_empty())
            || credentials
                .accounts(kind.credential_id())
                .is_ok_and(|accounts| !accounts.is_empty())
    };
    remote::SOURCES
        .into_iter()
        .filter(|source| source.routes.iter().copied().any(ready))
        .collect()
}

/// Start one background refresh for the configured routes. The call returns at
/// once and never waits for the network. It does nothing for an offline fixture,
/// a read-only host, an opt-out, or a process that already started one. It
/// reports whether a thread started.
pub fn start_refresh(config: &Config) -> bool {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if config.script.is_some()
        || config.read_only_host()
        || !enabled_for(std::env::var(REFRESH_VARIABLE).ok().as_deref())
    {
        return false;
    }
    let sources = configured_sources(&config.state_dir);
    if sources.is_empty() || STARTED.swap(true, Ordering::SeqCst) {
        return false;
    }
    let state_dir = config.state_dir.clone();
    std::thread::Builder::new()
        .name("model-catalog".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            let cancel = CancellationToken::new();
            let guard = cancel.clone();
            let _ = runtime.block_on(async move {
                tokio::time::timeout(
                    REFRESH_DEADLINE,
                    refresh(&state_dir, &base_url(), &sources, false, cancel),
                )
                .await
                .inspect_err(|_| guard.cancel())
            });
        })
        .is_ok()
}
