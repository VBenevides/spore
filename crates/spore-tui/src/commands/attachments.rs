//! Image attachment helpers and the `Interaction` attachment methods.
//!
//! Clipboard and external paths are copied into a private directory. Workspace
//! paths keep a relative label. Directory mode is owner-only and a symlink at
//! the target path is refused.

use super::Interaction;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Maximum pending attachments for one prompt. Mirrors the model request bound.
pub const MAX_ATTACHMENTS: usize = 8;

/// Largest image that may be stored for one attachment.
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
/// Longest side kept without resizing when the bytes already fit the cap.
const MAX_KEEP_DIMENSION: u32 = 4096;
/// Hard sanity bound applied before decoding an oversized image.
const MAX_DECODE_DIMENSION: u32 = 16_384;
/// Longest side used first when an oversized image must be downscaled.
const DOWNSCALE_SIDE: u32 = 2048;

const _: () = assert!(DOWNSCALE_SIDE <= MAX_KEEP_DIMENSION);
const _: () = assert!(MAX_KEEP_DIMENSION < MAX_DECODE_DIMENSION);

const DECODE_ERROR: &str = "Clipboard image could not be decoded; use PNG, JPEG, or WebP.";

fn image_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIMENSION);
    limits.max_image_height = Some(MAX_DECODE_DIMENSION);
    limits.max_alloc = Some(256 * 1024 * 1024);
    limits
}

fn scaled_dimensions(width: u32, height: u32, longest: u32) -> (u32, u32) {
    if width >= height {
        let new_width = longest.min(width);
        let new_height =
            ((u64::from(height) * u64::from(new_width)) / u64::from(width.max(1))).max(1) as u32;
        (new_width, new_height)
    } else {
        let new_height = longest.min(height);
        let new_width =
            ((u64::from(width) * u64::from(new_height)) / u64::from(height.max(1))).max(1) as u32;
        (new_width, new_height)
    }
}

/// Keep bytes that already fit the attachment cap unchanged. Larger images are
/// decoded with hard dimension and allocation bounds, then re-encoded as PNG or
/// JPEG at progressively smaller sizes until the result fits. The returned
/// extension describes the actual encoded bytes.
fn prepare_image(bytes: &[u8], extension: &'static str) -> Result<(Vec<u8>, &'static str), String> {
    if bytes.len() <= MAX_IMAGE_BYTES {
        return Ok((bytes.to_vec(), extension));
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| DECODE_ERROR.to_string())?;
    reader.limits(image_limits());
    let (width, height) = reader
        .into_dimensions()
        .map_err(|_| DECODE_ERROR.to_string())?;
    if width == 0 || height == 0 || width > MAX_DECODE_DIMENSION || height > MAX_DECODE_DIMENSION {
        return Err(DECODE_ERROR.into());
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| DECODE_ERROR.to_string())?;
    reader.limits(image_limits());
    let decoded = reader.decode().map_err(|_| DECODE_ERROR.to_string())?;
    let longest = width.max(height);
    for target in [DOWNSCALE_SIDE, 1536, 1024] {
        let (width, height) = scaled_dimensions(width, height, target.min(longest));
        let resized =
            image::DynamicImage::from(image::imageops::thumbnail(&decoded, width, height));
        let mut png = std::io::Cursor::new(Vec::new());
        if resized.write_to(&mut png, image::ImageFormat::Png).is_ok() {
            let png = png.into_inner();
            if png.len() <= MAX_IMAGE_BYTES {
                return Ok((png, "png"));
            }
        }
        let mut jpeg = std::io::Cursor::new(Vec::new());
        let rgb = resized.to_rgb8();
        if image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 82)
            .encode_image(&rgb)
            .is_ok()
        {
            let jpeg = jpeg.into_inner();
            if jpeg.len() <= MAX_IMAGE_BYTES {
                return Ok((jpeg, "jpg"));
            }
        }
    }
    Err("Image is too large to attach even after shrinking.".into())
}

fn image_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("jpg")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// Relative label from the supplied workspace to the pasted path. The path is
/// only considered when it is lexically below that workspace; `.` components
/// are dropped and `..`, roots, or prefixes are refused.
fn workspace_relative_label(workspace: &Path, path: &Path) -> Option<PathBuf> {
    let candidate = if path.is_absolute() || path.starts_with(workspace) {
        path.to_path_buf()
    } else {
        workspace.join(path)
    };
    clean_relative(candidate.strip_prefix(workspace).ok()?)
}

/// Keep only safe relative components so a label never carries traversal.
fn clean_relative(path: &Path) -> Option<PathBuf> {
    let mut label = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => label.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!label.as_os_str().is_empty()).then_some(label)
}

/// Write one content-addressed session image. The directory chain is tightened
/// to owner-only; an existing regular file with the same bytes is reused.
fn save_session_image(
    bytes: &[u8],
    extension: &str,
    directory: &Path,
    session: &str,
) -> Result<String, String> {
    if let Some(parent) = directory.parent() {
        private_directory(parent)?;
    }
    private_directory(directory)?;
    let digest = Sha256::digest(bytes);
    let name = format!("{digest:x}.{extension}");
    let path = directory.join(&name);
    match private_create(&path) {
        Ok(mut file) => {
            file.write_all(bytes)
                .map_err(|_| "Image could not be saved.".to_string())?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(&path)
                .map_err(|_| "Existing session image could not be read.".to_string())?;
            if !metadata.file_type().is_file() || metadata.len() != bytes.len() as u64 {
                return Err("Existing session image is not a safe identical file.".into());
            }
            let existing = fs::read(&path)
                .map_err(|_| "Existing session image could not be read.".to_string())?;
            if existing != bytes {
                return Err("Existing session image does not match its content address.".into());
            }
        }
        Err(_) => return Err("Image could not be saved.".to_string()),
    }
    Ok(format!("spore-session://{session}/{name}"))
}

/// Create an owner-only directory, or tighten an existing real directory. A
/// symlink or non-directory at the same path is refused.
fn private_directory(path: &Path) -> Result<(), String> {
    let mut metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder
                .create(path)
                .map_err(|_| "Cannot create the session image directory.".to_string())?;
            fs::symlink_metadata(path)
                .map_err(|_| "Session image directory is unavailable.".to_string())?
        }
        Err(_) => return Err("Session image directory is unavailable.".to_string()),
    };
    if !metadata.file_type().is_dir() {
        return Err("Session image path is not a real directory.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                .map_err(|_| "Session image directory could not be secured.".to_string())?;
            metadata = fs::symlink_metadata(path)
                .map_err(|_| "Session image directory is unavailable.".to_string())?;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err("Session image directory must be owner-only.".into());
            }
        }
    }
    Ok(())
}

fn private_create(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

impl Interaction {
    /// Attach an image path pasted into the composer. Returns `Ok(None)` when
    /// the paste is ordinary text, `Ok(Some(label))` when attached, and `Err`
    /// when it looked like an image but could not be accepted. External files
    /// are copied below the supplied session image directory; workspace files
    /// keep their relative label.
    pub fn attach_pasted_path(
        &mut self,
        text: &str,
        workspace: &Path,
        session: Option<(&Path, &str)>,
    ) -> Result<Option<String>, String> {
        let mut value = text.trim();
        if let Some(rest) = value.strip_prefix("file://") {
            value = rest;
        }
        if let Some(rest) = value.strip_prefix('@') {
            value = rest;
        }
        let value = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .unwrap_or(value)
            .trim();
        if value.is_empty() || value.contains(['\n', '\r', '\0']) {
            return Ok(None);
        }
        let path = PathBuf::from(value);
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        if !extension
            .as_deref()
            .is_some_and(|extension| matches!(extension, "png" | "jpg" | "jpeg" | "webp"))
        {
            if extension
                .as_deref()
                .is_some_and(|extension| matches!(extension, "gif" | "bmp"))
            {
                return Err(
                    "GIF/BMP images are not supported; convert to PNG, JPEG, or WebP.".into(),
                );
            }
            return Ok(None);
        }
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => return Ok(None),
        };
        if !metadata.is_file() || metadata.len() > MAX_IMAGE_BYTES as u64 {
            return Err("Image must be a regular file no larger than 8 MiB.".into());
        }
        let supplied_workspace = workspace;
        let workspace = supplied_workspace
            .canonicalize()
            .map_err(|_| "Workspace is unavailable for image attachment.".to_string())?;
        let canonical = path
            .canonicalize()
            .map_err(|_| "Image path could not be resolved.".to_string())?;
        let mut header = [0u8; 12];
        let read = fs::File::open(&canonical)
            .and_then(|mut file| file.read(&mut header))
            .map_err(|_| "Image could not be read.".to_string())?;
        if image_extension(&header[..read]).is_none() {
            return Err("File does not contain a supported image.".into());
        }
        if let Ok(canonical_relative) = canonical.strip_prefix(&workspace) {
            // Canonical containment is authoritative. Prefer the pasted
            // lexical path below the supplied workspace so a symlinked
            // temporary root still yields the user's relative label.
            let relative = workspace_relative_label(supplied_workspace, &path)
                .or_else(|| clean_relative(canonical_relative))
                .ok_or_else(|| "Image path is invalid.".to_string())?;
            let relative = relative.to_string_lossy().replace('\\', "/");
            return self.push_attachment_with_label(relative.clone(), Some(relative));
        }
        let bytes = fs::read(&canonical).map_err(|_| "Image could not be read.".to_string())?;
        self.attach_image_bytes(&bytes, &workspace, session)
    }

    /// Save pasted/clipboard image bytes into the session image directory when
    /// one is available, and otherwise below the workspace. Only recognized
    /// raster image magic is accepted.
    pub fn attach_image_bytes(
        &mut self,
        bytes: &[u8],
        workspace: &Path,
        session: Option<(&Path, &str)>,
    ) -> Result<Option<String>, String> {
        let extension = image_extension(bytes)
            .ok_or_else(|| "Clipboard does not contain a supported image.".to_string())?;
        let (bytes, extension) = prepare_image(bytes, extension)?;
        let bytes = bytes.as_slice();
        if let Some((directory, session)) = session {
            if !crate::valid_session_id(session) {
                return Err("Session image identifier is invalid.".into());
            }
            let label = save_session_image(bytes, extension, directory, session)?;
            return self.push_attachment_with_label(label.clone(), Some(label));
        }
        let workspace = workspace
            .canonicalize()
            .map_err(|_| "Workspace is unavailable for image attachment.".to_string())?;
        let directory = workspace.join(".spore").join("attachments");
        private_directory(&workspace.join(".spore"))?;
        private_directory(&directory)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let mut relative = String::new();
        for attempt in 0..32 {
            let name = if attempt == 0 {
                format!("pasted-{stamp}.{extension}")
            } else {
                format!("pasted-{stamp}-{attempt}.{extension}")
            };
            let path = directory.join(&name);
            match private_create(&path) {
                Ok(mut file) => {
                    file.write_all(bytes)
                        .map_err(|_| "Image could not be saved.".to_string())?;
                    relative = format!(".spore/attachments/{name}");
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err("Image could not be saved.".to_string()),
            }
        }
        if relative.is_empty() {
            return Err("Image attachment name could not be allocated.".into());
        }
        self.push_attachment(relative)
    }

    fn push_attachment(&mut self, relative: String) -> Result<Option<String>, String> {
        self.push_attachment_with_label(relative, None)
    }

    fn push_attachment_with_label(
        &mut self,
        reference: String,
        label: Option<String>,
    ) -> Result<Option<String>, String> {
        let label = label.unwrap_or_else(|| {
            Path::new(&reference)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(&reference)
                .to_owned()
        });
        if self.attachments.len() >= MAX_ATTACHMENTS {
            return Err(format!(
                "At most {MAX_ATTACHMENTS} attachments are allowed for one message."
            ));
        }
        if !self.attachments.iter().any(|pending| pending == &reference) {
            self.attachments.push(reference);
        }
        Ok(Some(label))
    }

    /// Move the pending list out, for a draft that returns to the queue with its
    /// images attached.
    pub fn take_attachments(&mut self) -> Vec<String> {
        std::mem::take(&mut self.attachments)
    }

    /// Put a recalled follow-up's images back in `[Image N]` order.
    pub fn set_attachments(&mut self, attachments: Vec<String>) {
        self.attachments = attachments;
    }

    /// Drop pending attachments whose `[Image N]` marker is gone from the
    /// composer, so deleting a marker also detaches the image. Returns true when
    /// the pending list changed.
    pub fn sync_attachments(&mut self, text: &str) -> bool {
        let before = self.attachments.len();
        if before == 0 {
            return false;
        }
        let mut kept = Vec::with_capacity(before);
        for (index, attachment) in std::mem::take(&mut self.attachments)
            .into_iter()
            .enumerate()
        {
            if has_image_marker(text, index + 1) {
                kept.push(attachment);
            }
        }
        let changed = kept.len() != before;
        self.attachments = kept;
        changed
    }
}

/// True when the composer still contains the `[Image N]` marker for one image.
fn has_image_marker(text: &str, number: usize) -> bool {
    let marker = format!("[Image {number}]");
    text.contains(&marker)
}

#[cfg(test)]
mod tests {
    use super::scaled_dimensions;

    #[test]
    fn downscaling_preserves_the_source_aspect_ratio() {
        // Integer truncation of 3000 * 2048 / 4200.
        assert_eq!(scaled_dimensions(4200, 3000, 2048), (2048, 1462));
        assert_eq!(scaled_dimensions(1200, 4097, 2048), (599, 2048));
        assert_eq!(scaled_dimensions(4200, 4200, 2048), (2048, 2048));
    }
}
