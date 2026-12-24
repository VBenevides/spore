//! Owner-only, locked, atomic storage for explicitly added provider/model pairs.
//!
//! New pairs live in `<workspace>/.spore/models.json`. The legacy
//! `<state>/models.json` catalog is still read for compatibility but is never
//! written again.
use super::interaction::{route, route_name, validate_model};
use super::{AppError, temporary_id};
use serde_json::{Value, json};
use spore_models::http::Kind;
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const CATALOG_LIMIT: usize = 128;
const CATALOG_BYTES: u64 = 65_536;
const LOCK_ATTEMPTS: u32 = 200;
const LOCK_STEP: std::time::Duration = std::time::Duration::from_millis(10);

fn private_open(path: &Path, create: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(create).create(create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("Model catalog must be a regular file."));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.mode() & 0o077 != 0
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.nlink() != 1
        {
            return Err(io::Error::other(
                "Model catalog must be private and owned by this user.",
            ));
        }
    }
    Ok(file)
}

/// Resolve the project-local catalog directory without following a symlink.
/// Reads return `None` when the directory has not been created yet; writes
/// create it privately.
fn workspace_dir(workspace: &Path, create: bool) -> io::Result<Option<PathBuf>> {
    let dir = workspace.join(".spore");
    let verify = |dir: &Path| -> io::Result<()> {
        let metadata = fs::symlink_metadata(dir)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(io::Error::other(
                "Workspace model catalog directory must be a real directory.",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.uid() != unsafe { libc::geteuid() } {
                return Err(io::Error::other(
                    "Workspace model catalog directory must be owned by this user.",
                ));
            }
        }
        Ok(())
    };
    match fs::symlink_metadata(&dir) {
        Ok(_) => {
            verify(&dir)?;
            Ok(Some(dir))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound && !create => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&dir) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            verify(&dir)?;
            Ok(Some(dir))
        }
        Err(error) => Err(error),
    }
}

/// Wait up to two seconds for a competing writer. A longer hold returns the
/// existing busy error so a stuck lock cannot freeze a turn.
fn lock(dir: &Path, name: &str) -> io::Result<File> {
    let lock = private_open(&dir.join(name), true)?;
    let mut attempts = 0;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(TryLockError::WouldBlock) if attempts < LOCK_ATTEMPTS => {
                attempts += 1;
                std::thread::sleep(LOCK_STEP);
            }
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "the model catalog is busy",
                ));
            }
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

fn load(dir: &Path, name: &str) -> Result<Vec<(Kind, String)>, AppError> {
    let mut file = match private_open(&dir.join(name), false) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    if file.metadata()?.len() > CATALOG_BYTES {
        return Err(AppError::Config(
            "Saved model catalog exceeds 64 KiB.".into(),
        ));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(CATALOG_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > CATALOG_BYTES {
        return Err(AppError::Config(
            "Saved model catalog exceeds 64 KiB.".into(),
        ));
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(AppError::Catalog)?;
    let invalid = || AppError::Config("Saved model catalog has an invalid format.".into());
    let object = value.as_object().ok_or_else(invalid)?;
    if object.len() != 2 || value["version"] != 1 {
        return Err(invalid());
    }
    let models = value["models"].as_array().ok_or_else(invalid)?;
    if models.len() > CATALOG_LIMIT {
        return Err(invalid());
    }
    let mut result = Vec::new();
    for entry in models {
        if entry.as_object().is_none_or(|object| object.len() != 2) {
            return Err(invalid());
        }
        let provider = route(entry["provider"].as_str().ok_or_else(invalid)?)?;
        let model = entry["model"].as_str().ok_or_else(invalid)?;
        validate_model(model)?;
        if result
            .iter()
            .any(|(kind, id)| *kind == provider && id == model)
        {
            return Err(invalid());
        }
        result.push((provider, model.into()));
    }
    Ok(result)
}

/// Read the legacy user-wide catalog. It remains a read-only compatibility
/// source; new entries always go to the workspace catalog.
pub(super) fn read_legacy(state: &Path) -> Result<Vec<(Kind, String)>, AppError> {
    let _lock = lock(state, "models.lock")?;
    load(state, "models.json")
}

/// Read the private project-local catalog without creating a missing `.spore`.
pub(super) fn read_workspace(workspace: &Path) -> Result<Vec<(Kind, String)>, AppError> {
    let Some(dir) = workspace_dir(workspace, false)? else {
        return Ok(Vec::new());
    };
    let _lock = lock(&dir, ".models.lock")?;
    load(&dir, "models.json")
}

pub(super) fn add(workspace: &Path, kind: Kind, model: &str) -> Result<(), AppError> {
    let Some(dir) = workspace_dir(workspace, true)? else {
        return Err(AppError::Config(
            "Workspace model catalog directory is unavailable.".into(),
        ));
    };
    let _lock = lock(&dir, ".models.lock")?;
    let mut models = load(&dir, "models.json")?;
    if models
        .iter()
        .any(|(provider, id)| *provider == kind && id == model)
    {
        // A retry must also confirm durability after a prior directory-sync failure.
        private_open(&dir.join("models.json"), false)?.sync_all()?;
        File::open(&dir)?.sync_all()?;
        return Ok(());
    }
    if models.len() >= CATALOG_LIMIT {
        return Err(AppError::Config(
            "Saved model catalog is full (128 entries).".into(),
        ));
    }
    models.push((kind, model.into()));
    write_models(&dir, &models)
}

/// Remove one explicitly added pair. A pair that is not in the catalog is an
/// error, so a discovered model cannot be deleted through this path.
pub(super) fn remove(workspace: &Path, kind: Kind, model: &str) -> Result<(), AppError> {
    let Some(dir) = workspace_dir(workspace, false)? else {
        return Err(AppError::Config(
            "Workspace model catalog directory is unavailable.".into(),
        ));
    };
    let _lock = lock(&dir, ".models.lock")?;
    let mut models = load(&dir, "models.json")?;
    let before = models.len();
    models.retain(|(provider, id)| !(*provider == kind && id == model));
    if models.len() == before {
        return Err(AppError::Config(format!(
            "{} / {model} is not in the saved model catalog",
            route_name(kind)
        )));
    }
    write_models(&dir, &models)
}

/// Write the catalog through a private temporary file and one atomic rename.
fn write_models(dir: &Path, models: &[(Kind, String)]) -> Result<(), AppError> {
    let entries: Vec<_> = models
        .iter()
        .map(|(kind, id)| json!({"provider":route_name(*kind),"model":id}))
        .collect();
    let bytes =
        serde_json::to_vec(&json!({"version":1,"models":entries})).map_err(AppError::Catalog)?;
    if bytes.len() as u64 > CATALOG_BYTES {
        return Err(AppError::Config(
            "Saved model catalog exceeds 64 KiB.".into(),
        ));
    }
    let temporary = dir.join(format!(".models-{}.tmp", temporary_id()));
    let result = (|| -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, dir.join("models.json"))?;
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(AppError::Io)
}
