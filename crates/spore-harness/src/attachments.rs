//! Authorized image attachment loading. The same path policy guards these reads.
//!
//! Workspace images use the policy read roots. Session-owned images use the
//! `spore-session://<session>/<name>` label and resolve below
//! `sessions/<session>/images/` only when the label names the current session.
use crate::config::Config;
use serde::{Deserialize, Serialize};
use spore_models::{
    IMAGE_MEDIA_TYPES, ImagePart, MAX_IMAGE_BYTES, MAX_IMAGES_PER_MESSAGE, MAX_TOTAL_IMAGE_BYTES,
    ModelError,
};
use std::{
    collections::{BTreeMap, HashMap},
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Prefix of a session-owned image reference.
pub const SESSION_IMAGE_PREFIX: &str = "spore-session://";
/// Session images are deleted after three days.
pub const SESSION_IMAGE_RETENTION: Duration = Duration::from_secs(3 * 24 * 60 * 60);
/// Upper bound for all retained session images before least-recently-used eviction.
pub const MAX_SESSION_IMAGE_BYTES: u64 = 256 * 1024 * 1024;
/// Upper bound for decoded attachments retained in one process cache.
pub const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;

const MAX_SESSION_ID: usize = 80;
const MAX_IMAGE_NAME: usize = 128;

/// One decoded attachment and the file state that produced it.
struct Cached {
    len: u64,
    modified: Option<std::time::SystemTime>,
    part: ImagePart,
    weight: usize,
    used: u64,
}

/// Session-scoped attachment cache. It reuses a decode only while the file is unchanged
/// and evicts least-recently-used entries to stay within [`MAX_CACHE_BYTES`].
#[derive(Default)]
pub struct Cache {
    entries: HashMap<String, Cached>,
    bytes: usize,
    clock: u64,
}

impl Cache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes retained by decoded attachments in this cache.
    pub fn bytes_used(&self) -> usize {
        self.bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn next_clock(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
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
            let part = cached.part.clone();
            let used = self.next_clock();
            if let Some(cached) = self.entries.get_mut(requested) {
                cached.used = used;
            }
            return Ok(part);
        }
        let part = load(config, session, requested)?;
        let weight = part
            .data
            .len()
            .saturating_add(part.media_type.len())
            .saturating_add(part.source.as_ref().map_or(0, String::len))
            .saturating_add(requested.len());
        if let Some(old) = self.entries.remove(requested) {
            self.bytes = self.bytes.saturating_sub(old.weight);
        }
        if weight <= MAX_CACHE_BYTES {
            while self.bytes.saturating_add(weight) > MAX_CACHE_BYTES {
                let Some(oldest) = self
                    .entries
                    .iter()
                    .min_by_key(|(key, cached)| (cached.used, key.as_str()))
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                if let Some(removed) = self.entries.remove(&oldest) {
                    self.bytes = self.bytes.saturating_sub(removed.weight);
                }
            }
            let used = self.next_clock();
            self.bytes = self.bytes.saturating_add(weight);
            self.entries.insert(
                requested.to_owned(),
                Cached {
                    len,
                    modified,
                    part: part.clone(),
                    weight,
                    used,
                },
            );
        }
        Ok(part)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
        self.clock = 0;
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

/// Changes when a session image file is replaced or rewritten.
pub(crate) type Stamp = (u64, u64, u64, Option<std::time::SystemTime>, i64);

/// Validate one session image and describe its file without reading it.
pub(crate) fn session_image_stamp(
    images: &Path,
    session: &str,
    requested: &str,
) -> Result<Stamp, ModelError> {
    let (path, _) = session_image_file(images, session, requested)?;
    let data = std::fs::symlink_metadata(path)
        .map_err(|_| ModelError::Invalid("session image could not be read".into()))?;
    #[cfg(unix)]
    let (device, inode, changed) = {
        use std::os::unix::fs::MetadataExt;
        (
            data.dev(),
            data.ino(),
            data.ctime() * 1_000_000_000 + data.ctime_nsec(),
        )
    };
    #[cfg(not(unix))]
    let (device, inode, changed) = (0, 0, 0);
    Ok((device, inode, data.len(), data.modified().ok(), changed))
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

const IMAGE_CLEANUP_STAMP_FILE: &str = "image-cleanup-stamps.json";
const IMAGE_CLEANUP_STAMP_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct ImageDirStamp {
    len: u64,
    modified: u64,
    modified_nanos: u32,
    changed: u64,
    changed_nanos: u32,
    inode: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct CachedImageFile {
    path: PathBuf,
    len: u64,
    modified: Option<(u64, u32)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ImageDirCache {
    directory: ImageDirStamp,
    files: Vec<CachedImageFile>,
}

#[derive(Default, Serialize, Deserialize)]
struct ImageCleanupStamps {
    sessions: BTreeMap<String, ImageDirCache>,
}

fn time_parts(time: Option<SystemTime>) -> Option<(u64, u32)> {
    let elapsed = time?.duration_since(UNIX_EPOCH).ok()?;
    Some((elapsed.as_secs(), elapsed.subsec_nanos()))
}

fn time_from_parts(parts: Option<(u64, u32)>) -> Option<SystemTime> {
    let (seconds, nanos) = parts?;
    UNIX_EPOCH.checked_add(Duration::new(seconds, nanos))
}

fn image_dir_stamp(path: &Path) -> Option<ImageDirStamp> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_dir() {
        return None;
    }
    let modified = time_parts(metadata.modified().ok())?;
    let mut stamp = ImageDirStamp {
        len: metadata.len(),
        modified: modified.0,
        modified_nanos: modified.1,
        changed: 0,
        changed_nanos: 0,
        inode: 0,
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        stamp.changed = metadata.ctime() as u64;
        stamp.changed_nanos = metadata.ctime_nsec() as u32;
        stamp.inode = metadata.ino();
    }
    Some(stamp)
}

fn cached_file(path: PathBuf, len: u64, modified: Option<SystemTime>) -> CachedImageFile {
    CachedImageFile {
        path,
        len,
        modified: time_parts(modified),
    }
}

fn valid_cached_image(file: &CachedImageFile, now: SystemTime) -> bool {
    if expired(time_from_parts(file.modified), now) {
        return false;
    }
    let Ok(metadata) = std::fs::symlink_metadata(&file.path) else {
        return false;
    };
    metadata.file_type().is_file()
        && metadata.len() == file.len
        && time_parts(metadata.modified().ok()) == file.modified
}

fn load_image_stamps(sessions: &Path) -> ImageCleanupStamps {
    let Some(state_dir) = sessions.parent() else {
        return ImageCleanupStamps::default();
    };
    let path = state_dir.join(IMAGE_CLEANUP_STAMP_FILE);
    let Ok(metadata) = std::fs::symlink_metadata(&path) else {
        return ImageCleanupStamps::default();
    };
    if !metadata.is_file() || metadata.len() > IMAGE_CLEANUP_STAMP_LIMIT {
        return ImageCleanupStamps::default();
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return ImageCleanupStamps::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn save_image_stamps(sessions: &Path, stamps: &ImageCleanupStamps) -> std::io::Result<()> {
    let Some(state_dir) = sessions.parent() else {
        return Ok(());
    };
    let path = state_dir.join(IMAGE_CLEANUP_STAMP_FILE);
    let mut file = tempfile::NamedTempFile::new_in(state_dir)?;
    {
        use std::io::{BufWriter, Write};
        let mut writer = BufWriter::new(file.as_file_mut());
        serde_json::to_writer(&mut writer, stamps).map_err(std::io::Error::other)?;
        writer.flush()?;
    }
    file.persist(&path).map_err(|error| error.error)?;
    Ok(())
}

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
    let mut stamps = load_image_stamps(sessions);
    let mut dirty = false;
    let mut seen = std::collections::BTreeSet::new();
    let mut removed = 0usize;
    let mut retained = Vec::new();
    let mut scanned = Vec::new();
    for images in &directories {
        let id = images
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(str::to_owned);
        if let Some(id) = &id {
            seen.insert(id.clone());
        }
        let stamp = image_dir_stamp(images);
        let reusable = id
            .as_ref()
            .zip(stamp)
            .and_then(|(id, stamp)| stamps.sessions.get(id).map(|cache| (stamp, cache)));
        if let Some((stamp, cache)) = reusable
            && cache.directory == stamp
            && cache
                .files
                .iter()
                .all(|file| file.path.parent() == Some(images) && valid_cached_image(file, now))
        {
            retained.extend(
                cache
                    .files
                    .iter()
                    .map(|file| (file.path.clone(), file.len, time_from_parts(file.modified))),
            );
            continue;
        }
        let before = retained.len();
        for file in image_files(images) {
            if !expired(file.2, now) {
                retained.push(file);
            } else if std::fs::remove_file(&file.0).is_ok() {
                removed += 1;
            }
        }
        remove_empty(images);
        if let Some(id) = id {
            if let Some(after) = image_dir_stamp(images) {
                let files = retained[before..]
                    .iter()
                    .map(|(path, len, modified)| cached_file(path.clone(), *len, *modified))
                    .collect();
                scanned.push((
                    id,
                    ImageDirCache {
                        directory: after,
                        files,
                    },
                ));
            } else {
                dirty |= stamps.sessions.remove(&id).is_some();
            }
        }
    }
    let trimmed = trim_to_budget(retained);
    if trimmed > 0 {
        for images in &directories {
            remove_empty(images);
        }
        dirty |= !stamps.sessions.is_empty();
        stamps.sessions.clear();
    } else {
        for (id, cache) in scanned {
            stamps.sessions.insert(id, cache);
            dirty = true;
        }
    }
    let before = stamps.sessions.len();
    stamps.sessions.retain(|id, _| seen.contains(id));
    dirty |= stamps.sessions.len() != before;
    if dirty {
        let _ = save_image_stamps(sessions, &stamps);
    }
    removed + trimmed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_evicts_least_recently_used_images_and_reloads_changed_files() {
        let root = tempfile::tempdir().unwrap();
        let config = Config {
            workspace: root.path().into(),
            ..Default::default()
        };
        let mut cache = Cache::new();
        let size = MAX_IMAGE_BYTES;
        let mut payload = vec![0_u8; size];
        payload[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut loaded = Vec::new();
        for index in 0..3 {
            payload[8] = index;
            let name = format!("image{index}.png");
            std::fs::write(root.path().join(&name), &payload).unwrap();
            loaded.push(name);
        }
        let first = cache.load(&config, "s", &loaded[0]).unwrap();
        let second = cache.load(&config, "s", &loaded[1]).unwrap();
        assert_eq!(cache.len(), 2);
        let third = cache.load(&config, "s", &loaded[2]).unwrap();
        assert_eq!(cache.len(), 2);
        assert!(cache.bytes_used() <= MAX_CACHE_BYTES);
        assert_ne!(first.data, second.data);
        // The oldest entry was evicted; changing its file reloads the new bytes.
        payload[8] = 9;
        std::fs::write(root.path().join(&loaded[0]), &payload).unwrap();
        let reloaded = cache.load(&config, "s", &loaded[0]).unwrap();
        assert_ne!(reloaded.data, first.data);
        assert_ne!(first.data, third.data);
        assert!(cache.bytes_used() <= MAX_CACHE_BYTES);
        assert_eq!(cache.len(), 2);
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.bytes_used(), 0);
    }

    #[test]
    fn image_cleanup_skips_unchanged_folders_and_checks_changed_ones() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = root.path().join("state");
        let sessions = state_dir.join("sessions");
        let images = sessions.join("Sess0001").join("images");
        std::fs::create_dir_all(&images).unwrap();
        let file = images.join("a.png");
        std::fs::write(&file, b"\x89PNG\r\n\x1a\n").unwrap();
        assert_eq!(prune_session_images(&sessions), 0);
        assert!(state_dir.join(IMAGE_CLEANUP_STAMP_FILE).is_file());

        // Changing the image after the stamp makes the old file expire.
        let old = SystemTime::now() - Duration::from_secs(4 * 24 * 60 * 60);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
        assert_eq!(prune_session_images(&sessions), 1);
        assert!(!file.exists());

        // A newly added old image changes the folder and is removed.
        std::fs::create_dir_all(&images).unwrap();
        let added = images.join("b.png");
        std::fs::write(&added, b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&added)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
        assert_eq!(prune_session_images(&sessions), 1);
        assert!(!added.exists());

        // A recent unchanged image is retained and stamped.
        std::fs::create_dir_all(&images).unwrap();
        let recent = images.join("c.png");
        std::fs::write(&recent, b"\x89PNG\r\n\x1a\n").unwrap();
        assert_eq!(prune_session_images(&sessions), 0);
        assert!(recent.exists());
        assert_eq!(prune_session_images(&sessions), 0);
        assert!(recent.exists());
    }
}
