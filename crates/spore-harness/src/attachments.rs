//! Authorized image attachment loading. The same path policy guards these reads.
//!
//! Workspace images use the policy read roots. Session-owned images use the
//! `spore-session://<session>/<name>` label and resolve below
//! `sessions/<session>/images/` only when the label names the current session.
use crate::config::Config;
use spore_models::{
    IMAGE_MEDIA_TYPES, ImagePart, MAX_IMAGE_BYTES, MAX_IMAGES_PER_MESSAGE, MAX_TOTAL_IMAGE_BYTES,
    ModelError,
};
use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

/// Prefix of a session-owned image reference.
pub const SESSION_IMAGE_PREFIX: &str = "spore-session://";
/// Session images are deleted after three days.
pub const SESSION_IMAGE_RETENTION: Duration = Duration::from_secs(3 * 24 * 60 * 60);
/// Upper bound for all retained session images before least-recently-used eviction.
pub const MAX_SESSION_IMAGE_BYTES: u64 = 256 * 1024 * 1024;

const MAX_SESSION_ID: usize = 80;
const MAX_IMAGE_NAME: usize = 128;

/// One decoded attachment and the file state that produced it.
struct Cached {
    len: u64,
    modified: Option<std::time::SystemTime>,
    part: ImagePart,
}

/// Session-scoped attachment cache. It reuses a decode only while the file is unchanged.
#[derive(Default)]
pub struct Cache {
    entries: HashMap<String, Cached>,
}

impl Cache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Load one attachment, reusing a previous decode when the file state matches.
    pub fn load(
        &mut self,
        config: &Config,
        session: &str,
        requested: &str,
    ) -> Result<ImagePart, ModelError> {
        let path = resolve(config, session, requested)?;
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|_| ModelError::Invalid("attachment is not a readable regular file".into()))?;
        let len = metadata.len();
        let modified = metadata.modified().ok();
        if let Some(cached) = self.entries.get(requested)
            && cached.len == len
            && cached.modified == modified
        {
            return Ok(cached.part.clone());
        }
        let part = load(config, session, requested)?;
        self.entries.insert(
            requested.to_owned(),
            Cached {
                len,
                modified,
                part: part.clone(),
            },
        );
        Ok(part)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Media types that the loader accepts. A declared type must match the payload bytes.
pub fn media_type_for(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some(IMAGE_MEDIA_TYPES[0]),
        "jpg" | "jpeg" => Some(IMAGE_MEDIA_TYPES[1]),
        "webp" => Some(IMAGE_MEDIA_TYPES[2]),
        _ => None,
    }
}

/// Session identifiers follow the journal-name rules.
fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_SESSION_ID
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// A session image name is one bounded, relative component with an image extension.
fn valid_image_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_IMAGE_NAME
        && !name.starts_with('.')
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && media_type_for(Path::new(name)).is_some()
}

/// Parse `spore-session://<session>/<name>` into its validated components.
fn parse_session_label(requested: &str) -> Result<(&str, &str), ModelError> {
    let rest = requested
        .strip_prefix(SESSION_IMAGE_PREFIX)
        .ok_or_else(|| ModelError::Invalid("attachment is not a session image".into()))?;
    let (session, name) = rest
        .split_once('/')
        .ok_or_else(|| ModelError::Invalid("session image label is malformed".into()))?;
    if !valid_session_id(session) {
        return Err(ModelError::Invalid(
            "session image label has an invalid session".into(),
        ));
    }
    if !valid_image_name(name) {
        return Err(ModelError::Invalid(
            "session image label has an invalid file name".into(),
        ));
    }
    Ok((session, name))
}

/// Resolve a session image path while requiring the label to name `session`.
pub fn session_image_path(
    images: &Path,
    session: &str,
    requested: &str,
) -> Result<PathBuf, ModelError> {
    let (label_session, name) = parse_session_label(requested)?;
    if !valid_session_id(session) {
        return Err(ModelError::Invalid(
            "current session identifier is invalid".into(),
        ));
    }
    if label_session != session {
        return Err(ModelError::Invalid(
            "session image belongs to another session".into(),
        ));
    }
    Ok(images.join(name))
}

fn private_directory(path: &Path) -> Result<(), ModelError> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| ModelError::Invalid("session image directory is not readable".into()))?;
    if !metadata.file_type().is_dir() {
        return Err(ModelError::Invalid(
            "session image path is not a real directory".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(ModelError::Invalid(
                "session image directory must be owner-only".into(),
            ));
        }
    }
    Ok(())
}

/// Validate the private directory chain and return the resolved file metadata.
fn session_image_file(
    images: &Path,
    session: &str,
    requested: &str,
) -> Result<(PathBuf, &'static str), ModelError> {
    let path = session_image_path(images, session, requested)?;
    if let Some(parent) = images.parent() {
        private_directory(parent)?;
    }
    private_directory(images)?;
    let media_type = media_type_for(&path)
        .ok_or_else(|| ModelError::Invalid("session image has an unsupported extension".into()))?;
    let metadata = std::fs::symlink_metadata(&path)
        .map_err(|_| ModelError::Invalid("session image is not a readable regular file".into()))?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_IMAGE_BYTES as u64 {
        return Err(ModelError::Invalid(
            "session image must be a regular file within the size limit".into(),
        ));
    }
    Ok((path, media_type))
}

/// Confirm that a journal image reference points at one existing, safe session image.
pub(crate) fn validate_session_image(
    images: &Path,
    session: &str,
    requested: &str,
) -> Result<(), ModelError> {
    session_image_file(images, session, requested).map(|_| ())
}

/// Read one validated session image and return its media type and raw bytes.
pub(crate) fn session_image_bytes(
    images: &Path,
    session: &str,
    requested: &str,
) -> Result<(&'static str, Vec<u8>), ModelError> {
    let (path, media_type) = session_image_file(images, session, requested)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(&path)
        .map_err(|_| ModelError::Invalid("session image could not be read".into()))?;
    let metadata = file
        .metadata()
        .map_err(|_| ModelError::Invalid("session image could not be read".into()))?;
    if !metadata.is_file() || metadata.len() > MAX_IMAGE_BYTES as u64 {
        return Err(ModelError::Invalid(
            "session image must be a regular file within the size limit".into(),
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ModelError::Invalid("session image could not be read".into()))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(ModelError::Invalid(
            "session image exceeds the size limit".into(),
        ));
    }
    Ok((media_type, bytes))
}

/// Resolve an attachment path with the workspace read policy or the session image rule.
fn resolve(config: &Config, session: &str, requested: &str) -> Result<PathBuf, ModelError> {
    if requested.starts_with(SESSION_IMAGE_PREFIX) {
        return session_image_path(
            &config.sessions_dir().join(session).join("images"),
            session,
            requested,
        );
    }
    let profile = spore_policy::ExecutionProfile {
        workspace: config.workspace.clone(),
        read_only_roots: config.read_only_roots.clone(),
        ..Default::default()
    };
    // The policy resolves the path and refuses writes, escapes, and unreadable roots.
    spore_policy::resolve_path(&profile, requested, false)
        .map_err(|error| ModelError::Invalid(format!("attachment path is denied: {error}")))
}

/// Load one attachment with the workspace read policy, the size bound, and a magic-byte check.
pub fn load(config: &Config, session: &str, requested: &str) -> Result<ImagePart, ModelError> {
    if requested.is_empty() || requested.trim() != requested || requested.contains('\0') {
        return Err(ModelError::Invalid(
            "attachment path is invalid; remove surrounding whitespace".into(),
        ));
    }
    if requested.starts_with(SESSION_IMAGE_PREFIX) {
        let images = config.sessions_dir().join(session).join("images");
        let (media_type, bytes) = session_image_bytes(&images, session, requested)?;
        return ImagePart::new(media_type, &bytes, Some(requested));
    }
    let path = resolve(config, session, requested)?;
    let media_type = media_type_for(&path).ok_or_else(|| {
        ModelError::Invalid("attachment must be a .png, .jpg, .jpeg, or .webp file".into())
    })?;
    let metadata = std::fs::symlink_metadata(&path)
        .map_err(|_| ModelError::Invalid("attachment is not a readable regular file".into()))?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_IMAGE_BYTES as u64 {
        return Err(ModelError::Invalid(
            "attachment must be a regular file within the size limit".into(),
        ));
    }
    let bytes = std::fs::read(&path)
        .map_err(|_| ModelError::Invalid("attachment could not be read".into()))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(ModelError::Invalid(
            "attachment exceeds the size limit".into(),
        ));
    }
    let label = path
        .strip_prefix(&config.workspace)
        .ok()
        .and_then(|relative| relative.to_str())
        .map(|relative| relative.replace('\\', "/"))
        .unwrap_or_else(|| {
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("attachment")
                .to_string()
        });
    ImagePart::new(media_type, &bytes, Some(&label))
}

/// Load a bounded attachment set for one message.
pub fn load_all(
    config: &Config,
    session: &str,
    requested: &[String],
) -> Result<Vec<ImagePart>, ModelError> {
    if requested.len() > MAX_IMAGES_PER_MESSAGE {
        return Err(ModelError::Invalid(
            "too many attachments for one message".into(),
        ));
    }
    let mut parts = Vec::new();
    let mut total = 0usize;
    for path in requested {
        if parts
            .iter()
            .any(|part: &ImagePart| part.source.as_deref() == Some(path.as_str()))
        {
            continue;
        }
        let part = load(config, session, path)?;
        total = total.saturating_add(part.bytes()?.len());
        if total > MAX_TOTAL_IMAGE_BYTES {
            return Err(ModelError::Invalid(
                "attachments exceed the total size limit".into(),
            ));
        }
        parts.push(part);
    }
    Ok(parts)
}

fn image_directories(sessions: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(sessions) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .map(|entry| entry.path().join("images"))
        .filter(|images| {
            std::fs::symlink_metadata(images)
                .map(|metadata| metadata.file_type().is_dir())
                .unwrap_or(false)
        })
        .collect()
}

/// Regular image files directly inside one images directory, with size and modification time.
fn image_files(images: &Path) -> Vec<(PathBuf, u64, Option<std::time::SystemTime>)> {
    let Ok(entries) = std::fs::read_dir(images) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            media_type_for(&path)?;
            let metadata = std::fs::symlink_metadata(&path).ok()?;
            if !metadata.file_type().is_file() {
                return None;
            }
            Some((path, metadata.len(), metadata.modified().ok()))
        })
        .collect()
}

fn remove_empty(images: &Path) {
    let _ = std::fs::remove_dir(images);
}

/// Delete session image files older than three days and evict the least recently
/// used files while the total exceeds [`MAX_SESSION_IMAGE_BYTES`]. Only regular
/// image files directly below `sessions/*/images/` are considered. Symbolic
/// links are never followed, other files are kept, and per-file failures are
/// ignored.
type ImageFile = (std::path::PathBuf, u64, Option<std::time::SystemTime>);

/// Whether a file is older than the retention window.
fn expired(modified: Option<std::time::SystemTime>, now: std::time::SystemTime) -> bool {
    modified.is_some_and(|modified| {
        matches!(now.duration_since(modified), Ok(age) if age >= SESSION_IMAGE_RETENTION)
    })
}

/// Remove the oldest files until the total fits the byte budget.
fn trim_to_budget(mut retained: Vec<ImageFile>) -> usize {
    let mut total = retained.iter().map(|(_, len, _)| *len).sum::<u64>();
    if total <= MAX_SESSION_IMAGE_BYTES {
        return 0;
    }
    retained.sort_by_key(|(_, _, modified)| modified.unwrap_or(std::time::UNIX_EPOCH));
    let mut removed = 0;
    for (path, len, _) in retained {
        if total <= MAX_SESSION_IMAGE_BYTES {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
            removed += 1;
        }
    }
    removed
}

pub fn prune_session_images(sessions: &Path) -> usize {
    let now = std::time::SystemTime::now();
    let directories: Vec<_> = image_directories(sessions)
        .into_iter()
        .filter(|images| {
            let id = images
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str());
            !sessions
                .parent()
                .zip(id)
                .is_some_and(|(state_dir, id)| crate::trash::contains(state_dir, id))
        })
        .collect();
    let mut removed = 0usize;
    let mut retained = Vec::new();
    for images in &directories {
        for file in image_files(images) {
            if !expired(file.2, now) {
                retained.push(file);
            } else if std::fs::remove_file(&file.0).is_ok() {
                removed += 1;
            }
        }
        remove_empty(images);
    }
    let trimmed = trim_to_budget(retained);
    if trimmed > 0 {
        for images in &directories {
            remove_empty(images);
        }
    }
    removed + trimmed
}
