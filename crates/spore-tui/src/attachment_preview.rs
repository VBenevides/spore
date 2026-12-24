//! Bounded thumbnails for user image attachments.
//!
//! [`preview`] decodes once per path/width/mtime and draws portable half-block
//! cells (`▀` with separate foreground and background colors). [`native`]
//! returns the same bounded geometry as raw RGBA for a Kitty placement. Both
//! keep the transcript scrollable on every terminal; failures are cached for
//! the portable path so a missing file never causes a decode attempt on every
//! frame.
use image::{
    ImageReader, RgbaImage,
    imageops::{FilterType, resize},
};
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};
use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
    io::Cursor,
    path::{Component, Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

pub const MAX_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;
pub const SESSION_PREFIX: &str = "spore-session://";
const MAX_CACHED: usize = 24;
const MAX_SESSION_NAME: usize = 128;

#[derive(Clone)]
pub struct Preview {
    /// Width in terminal cells. Callers pad the remainder of the block.
    pub columns: usize,
    pub lines: Vec<Line<'static>>,
}

/// RGBA thumbnail sized for a native Kitty placement.
#[derive(Clone, Debug)]
pub struct NativePreview {
    /// Placement width in terminal cells.
    pub columns: usize,
    /// Placement height in terminal cells.
    pub rows: usize,
    /// Uploaded pixel width.
    pub width: u32,
    /// Uploaded pixel height.
    pub height: u32,
    /// Tightly packed RGBA8 pixels, `width * height * 4` bytes.
    pub rgba: std::sync::Arc<[u8]>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    path: PathBuf,
    len: u64,
    modified: Option<(u64, u32)>,
    columns: u16,
    rows: u16,
}

#[derive(Default)]
struct Cache {
    entries: HashMap<Key, Option<Preview>>,
}

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Cache::default()))
}

/// A thumbnail, or the cell box it will occupy once the worker has decoded it.
pub enum Deferred<T> {
    Ready(Option<T>),
    Pending { columns: usize, rows: usize },
}

static DEFER: AtomicBool = AtomicBool::new(false);
static FINISHED: AtomicBool = AtomicBool::new(false);

/// Decode on a worker thread from now on. Only a client that redraws on
/// [`take_finished`] may turn this on.
pub fn defer_decoding() {
    DEFER.store(true, Ordering::Release);
}

/// True once after the worker finished a decode.
pub fn take_finished() -> bool {
    FINISHED.swap(false, Ordering::AcqRel)
}

/// When to look for a finished decode again.
pub fn decode_deadline() -> Option<Instant> {
    let busy = FINISHED.load(Ordering::Acquire)
        || waiting().lock().is_ok_and(|waiting| !waiting.is_empty());
    busy.then(|| Instant::now() + Duration::from_millis(10))
}

fn file_key(
    workspace: &Path,
    session_images: Option<&Path>,
    label: &str,
    columns: usize,
    rows: usize,
) -> Option<Key> {
    let path = resolve(workspace, session_images, label)?;
    let metadata = bounded_metadata(&path)?;
    let modified = metadata.modified().ok().map(|time| {
        let duration = time.duration_since(UNIX_EPOCH).unwrap_or_default();
        (duration.as_secs(), duration.subsec_nanos())
    });
    Some(Key {
        path,
        len: metadata.len(),
        modified,
        columns: columns.min(u16::MAX as usize) as u16,
        rows: rows.min(u16::MAX as usize) as u16,
    })
}

fn cached_preview(key: &Key) -> Option<Option<Preview>> {
    cache().lock().ok()?.entries.get(key).cloned()
}

fn decode_preview(key: Key, background: Color) -> Option<Preview> {
    let preview = decode(&key.path, key.columns.into(), key.rows.into(), background);
    if let Ok(mut cache) = cache().lock() {
        if cache.entries.len() >= MAX_CACHED {
            cache.entries.clear();
        }
        cache.entries.insert(key, preview.clone());
    }
    preview
}

/// Decode a bounded thumbnail. Workspace-relative labels resolve below
/// `workspace`; absolute labels are refused because journals never store host
/// paths. `spore-session://<session>/<name>` labels resolve below
/// `session_images` only when the label names the current session.
pub fn preview(
    workspace: &Path,
    session_images: Option<&Path>,
    label: &str,
    max_columns: usize,
    max_rows: usize,
    background: Color,
) -> Option<Preview> {
    let key = file_key(
        workspace,
        session_images,
        label,
        max_columns.clamp(1, 256),
        max_rows.clamp(1, 32),
    )?;
    cached_preview(&key).unwrap_or_else(|| decode_preview(key, background))
}

/// [`preview`] that leaves an uncached decode to the worker.
pub fn preview_or_defer(
    workspace: &Path,
    session_images: Option<&Path>,
    label: &str,
    max_columns: usize,
    max_rows: usize,
    background: Color,
) -> Deferred<Preview> {
    let Some(key) = file_key(
        workspace,
        session_images,
        label,
        max_columns.clamp(1, 256),
        max_rows.clamp(1, 32),
    ) else {
        return Deferred::Ready(None);
    };
    if let Some(cached) = cached_preview(&key) {
        return Deferred::Ready(cached);
    }
    if !DEFER.load(Ordering::Acquire) {
        return Deferred::Ready(decode_preview(key, background));
    }
    let Some((width, height, columns, rows)) = header_box(&key) else {
        return Deferred::Ready(None);
    };
    let columns = (columns as u32).clamp(1, width) as usize;
    let rows = (rows as u32)
        .saturating_mul(2)
        .clamp(2, height.max(2))
        .div_ceil(2) as usize;
    enqueue(key.clone(), Some(background), move || {
        decode_preview(key, background);
    });
    Deferred::Pending { columns, rows }
}

fn cached_native(key: &Key) -> Option<Option<NativePreview>> {
    native_cache().lock().ok()?.get(key).cloned()
}

fn decode_native_cached(key: Key) -> Option<NativePreview> {
    let result = decode_native(&key.path, key.columns.into(), key.rows.into());
    if let Ok(mut cache) = native_cache().lock() {
        let bytes: usize = cache.values().flatten().map(|value| value.rgba.len()).sum();
        let added = result.as_ref().map_or(0, |value| value.rgba.len());
        if cache.len() >= MAX_CACHED || bytes.saturating_add(added) > 16 * 1024 * 1024 {
            cache.clear();
        }
        if added <= 16 * 1024 * 1024 {
            cache.insert(key, result.clone());
        }
    }
    result
}

/// Decode an attachment into bounded RGBA pixels for a native Kitty placement.
/// Label resolution and file limits match [`preview`]. The cell geometry keeps
/// the source aspect ratio and the pixel target is about 8 by 16 pixels per
/// cell, capped at 2048 pixels on either axis.
pub fn native(
    workspace: &Path,
    session_images: Option<&Path>,
    label: &str,
    max_columns: usize,
    max_rows: usize,
) -> Option<NativePreview> {
    let key = file_key(workspace, session_images, label, max_columns, max_rows)?;
    cached_native(&key).unwrap_or_else(|| decode_native_cached(key))
}

/// [`native`] that leaves an uncached decode to the worker.
pub fn native_or_defer(
    workspace: &Path,
    session_images: Option<&Path>,
    label: &str,
    max_columns: usize,
    max_rows: usize,
) -> Deferred<NativePreview> {
    let Some(key) = file_key(workspace, session_images, label, max_columns, max_rows) else {
        return Deferred::Ready(None);
    };
    if let Some(cached) = cached_native(&key) {
        return Deferred::Ready(cached);
    }
    if !DEFER.load(Ordering::Acquire) {
        return Deferred::Ready(decode_native_cached(key));
    }
    let Some((_, _, columns, rows)) = header_box(&key) else {
        return Deferred::Ready(None);
    };
    enqueue(key.clone(), None, move || {
        decode_native_cached(key);
    });
    Deferred::Pending { columns, rows }
}

/// Source size and cell box, read from the image header alone.
fn header_box(key: &Key) -> Option<(u32, u32, usize, usize)> {
    let (width, height) = ImageReader::open(&key.path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let (columns, rows) = cell_size(width, height, key.columns.into(), key.rows.into())?;
    Some((width, height, columns, rows))
}

type Job = (Key, Option<Color>);
type Task = (Job, Box<dyn FnOnce() + Send>);

fn waiting() -> &'static Mutex<HashSet<Job>> {
    static WAITING: OnceLock<Mutex<HashSet<Job>>> = OnceLock::new();
    WAITING.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Queue one decode. A job that already waits is not queued again.
fn enqueue(key: Key, background: Option<Color>, work: impl FnOnce() + Send + 'static) {
    static WORKER: OnceLock<Option<mpsc::Sender<Task>>> = OnceLock::new();
    let Some(worker) = WORKER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<Task>();
        std::thread::Builder::new()
            .name("spore-image-decode".into())
            .spawn(move || {
                for (job, work) in receiver {
                    // A panic must not leave the job waiting forever.
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
                    FINISHED.store(true, Ordering::Release);
                    if let Ok(mut waiting) = waiting().lock() {
                        waiting.remove(&job);
                    }
                }
            })
            .ok()
            .map(|_| sender)
    }) else {
        return;
    };
    let job = (key, background);
    if let Ok(mut waiting) = waiting().lock()
        && waiting.insert(job.clone())
        && worker.send((job.clone(), Box::new(work))).is_err()
    {
        waiting.remove(&job);
    }
}

fn native_cache() -> &'static Mutex<HashMap<Key, Option<NativePreview>>> {
    static CACHE: OnceLock<Mutex<HashMap<Key, Option<NativePreview>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn decode_native(path: &Path, max_columns: usize, max_rows: usize) -> Option<NativePreview> {
    let image = read_rgba(path)?;
    let (source_width, source_height) = image.dimensions();
    let (columns, rows) = cell_size(source_width, source_height, max_columns, max_rows)?;
    let (width, height) = pixel_target(columns, rows, source_width, source_height);
    let rgba = if (width, height) == (source_width, source_height) {
        image.into_raw()
    } else {
        resize(&image, width, height, FilterType::Lanczos3).into_raw()
    };
    Some(NativePreview {
        columns,
        rows,
        width,
        height,
        rgba: rgba.into(),
    })
}

fn bounded_metadata(path: &Path) -> Option<std::fs::Metadata> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    (metadata.file_type().is_file() && metadata.len() <= MAX_IMAGE_BYTES).then_some(metadata)
}

fn read_rgba(path: &Path) -> Option<RgbaImage> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return None;
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let image = reader.decode().ok()?.to_rgba8();
    (image.width() > 0 && image.height() > 0).then_some(image)
}

fn resolve(workspace: &Path, session_images: Option<&Path>, label: &str) -> Option<PathBuf> {
    if label.is_empty() || label.len() > 1024 || label.chars().any(char::is_control) {
        return None;
    }
    if let Some(rest) = label.strip_prefix(SESSION_PREFIX) {
        return resolve_session(session_images?, rest);
    }
    let relative = Path::new(label);
    if relative.is_absolute()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    Some(workspace.join(relative))
}

/// Resolve `<session>/<name>` below the current session's images directory.
/// The session component must match the directory owner, and the name must be
/// one ordinary, non-hidden file component.
fn resolve_session(images: &Path, label: &str) -> Option<PathBuf> {
    let (session, name) = label.split_once('/')?;
    let current = images.parent()?.file_name()?.to_str()?;
    if session != current || !crate::valid_session_id(session) {
        return None;
    }
    if name.is_empty()
        || name.len() > MAX_SESSION_NAME
        || name.starts_with('.')
        || name.chars().any(char::is_control)
    {
        return None;
    }
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Some(images.join(name)),
        _ => None,
    }
}

/// Cell geometry that preserves the source aspect ratio inside the caller's
/// box. Shared by the portable and native renderers. Very tall images that
/// collapse below four columns are refused so the caption stays readable.
fn cell_size(
    source_width: u32,
    source_height: u32,
    max_columns: usize,
    max_rows: usize,
) -> Option<(usize, usize)> {
    let max_columns = max_columns.clamp(1, 256);
    let max_rows = max_rows.clamp(1, 32);
    let source_ratio = f64::from(source_width) / f64::from(source_height);
    let mut cell_width = max_columns as f64;
    let mut cell_height = (cell_width / source_ratio / 2.0).ceil();
    if cell_height > max_rows as f64 {
        cell_height = max_rows as f64;
        cell_width = (cell_height * 2.0 * source_ratio).ceil();
    }
    (cell_width >= 4.0).then_some((cell_width as usize, cell_height as usize))
}

const PIXELS_PER_COLUMN: u64 = 8;
const PIXELS_PER_ROW: u64 = 16;
const MAX_NATIVE_PIXELS: u64 = 2048;

/// Fit the source into the cells' pixel budget, capped at 2048 pixels on
/// either axis. Rounding is clamped back into the box so both dimensions stay
/// bounded.
fn pixel_target(columns: usize, rows: usize, source_width: u32, source_height: u32) -> (u32, u32) {
    let max_width = (columns as u64 * PIXELS_PER_COLUMN).clamp(1, MAX_NATIVE_PIXELS);
    let max_height = (rows as u64 * PIXELS_PER_ROW).clamp(1, MAX_NATIVE_PIXELS);
    let scale = (max_width as f64 / f64::from(source_width))
        .min(max_height as f64 / f64::from(source_height));
    let width = ((f64::from(source_width) * scale).round() as u64).clamp(1, max_width) as u32;
    let height = ((f64::from(source_height) * scale).round() as u64).clamp(1, max_height) as u32;
    (width, height)
}

fn decode(path: &Path, columns: usize, rows: usize, background: Color) -> Option<Preview> {
    let image = read_rgba(path)?;
    let (width, height) = image.dimensions();
    // Cells are roughly twice as tall as they are wide, so two pixel rows per
    // cell preserve the image's displayed aspect ratio. Both cell dimensions
    // are computed here so the resize target is already bounded.
    let (cell_width, cell_height) = cell_size(width, height, columns, rows)?;
    let target_width = (cell_width as u32).clamp(1, width);
    let target_height = (cell_height as u32)
        .saturating_mul(2)
        .clamp(2, height.max(2));
    let thumb = resize(&image, target_width, target_height, FilterType::Lanczos3);
    let (thumb_width, thumb_height) = thumb.dimensions();
    let background = match background {
        Color::Rgb(r, g, b) => [r, g, b],
        _ => [0, 0, 0],
    };
    let mut lines = Vec::with_capacity((thumb_height as usize).div_ceil(2));
    let mut y = 0;
    while y < thumb_height {
        let mut spans = Vec::with_capacity(thumb_width as usize);
        for x in 0..thumb_width {
            let top = blend(thumb.get_pixel(x, y).0, background);
            let bottom = if y + 1 < thumb_height {
                blend(thumb.get_pixel(x, y + 1).0, background)
            } else {
                top
            };
            spans.push(Span::styled(
                "▀",
                Style::default()
                    .fg(Color::Rgb(top[0], top[1], top[2]))
                    .bg(Color::Rgb(bottom[0], bottom[1], bottom[2])),
            ));
        }
        lines.push(Line::from(spans));
        y += 2;
    }
    Some(Preview {
        columns: thumb_width as usize,
        lines,
    })
}

fn blend(pixel: [u8; 4], background: [u8; 3]) -> [u8; 3] {
    let alpha = u16::from(pixel[3]);
    if alpha == 255 {
        return [pixel[0], pixel[1], pixel[2]];
    }
    if alpha == 0 {
        return background;
    }
    let inverse = 255 - alpha;
    [0, 1, 2].map(|index| {
        ((u16::from(pixel[index]) * alpha + u16::from(background[index]) * inverse) / 255) as u8
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save_image(path: &Path) {
        image::RgbaImage::from_fn(200, 120, |x, y| {
            image::Rgba([(x % 255) as u8, (y % 255) as u8, 120, 255])
        })
        .save(path)
        .unwrap();
    }

    #[test]
    fn previews_are_bounded_and_resolve_only_workspace_labels() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("large.png");
        save_image(&path);
        let thumb = preview(
            directory.path(),
            None,
            "large.png",
            24,
            4,
            Color::Rgb(20, 20, 20),
        )
        .expect("preview");
        assert!(thumb.columns <= 24);
        assert!(thumb.lines.len() <= 4);
        assert!(thumb.lines.iter().all(|line| line.width() == thumb.columns));
        assert!(
            preview(
                directory.path(),
                None,
                "../large.png",
                24,
                4,
                Color::Rgb(0, 0, 0)
            )
            .is_none(),
            "parent traversal is rejected"
        );
        assert!(
            preview(
                directory.path(),
                None,
                &path.to_string_lossy(),
                24,
                4,
                Color::Rgb(0, 0, 0)
            )
            .is_none(),
            "absolute host paths are rejected"
        );
    }

    #[test]
    fn session_labels_resolve_only_the_current_session_images() {
        let directory = tempfile::tempdir().unwrap();
        let images = directory
            .path()
            .join("sessions")
            .join("current")
            .join("images");
        std::fs::create_dir_all(&images).unwrap();
        save_image(&images.join("shot.png"));
        let background = Color::Rgb(20, 20, 20);

        let thumb = preview(
            directory.path(),
            Some(&images),
            "spore-session://current/shot.png",
            24,
            4,
            background,
        )
        .expect("session preview");
        assert!(thumb.columns <= 24);
        assert!(thumb.lines.len() <= 4);

        for label in [
            "spore-session://other/shot.png",
            "spore-session://current/../shot.png",
            "spore-session://current//etc/passwd",
            "spore-session://current/nested/shot.png",
            "spore-session://current/.hidden.png",
            "spore-session://current/missing.png",
        ] {
            assert!(
                preview(directory.path(), Some(&images), label, 24, 4, background).is_none(),
                "{label} must not resolve"
            );
        }
        assert!(
            preview(
                directory.path(),
                None,
                "spore-session://current/shot.png",
                24,
                4,
                background,
            )
            .is_none(),
            "a session label needs the current session images directory"
        );
    }

    #[test]
    fn native_previews_resolve_workspace_and_current_session_labels() {
        let directory = tempfile::tempdir().unwrap();
        save_image(&directory.path().join("large.png"));
        let images = directory
            .path()
            .join("sessions")
            .join("current")
            .join("images");
        std::fs::create_dir_all(&images).unwrap();
        save_image(&images.join("shot.png"));

        for preview in [
            native(directory.path(), None, "large.png", 24, 4).expect("workspace preview"),
            native(
                directory.path(),
                Some(&images),
                "spore-session://current/shot.png",
                24,
                4,
            )
            .expect("session preview"),
        ] {
            assert!(preview.columns <= 24);
            assert!(preview.rows <= 4);
            assert!(preview.width <= preview.columns as u32 * 8);
            assert!(preview.height <= preview.rows as u32 * 16);
            assert_eq!(
                preview.rgba.len(),
                preview.width as usize * preview.height as usize * 4
            );
        }
    }

    #[test]
    fn native_previews_reject_session_mismatch_and_traversal() {
        let directory = tempfile::tempdir().unwrap();
        save_image(&directory.path().join("large.png"));
        let images = directory
            .path()
            .join("sessions")
            .join("current")
            .join("images");
        std::fs::create_dir_all(&images).unwrap();
        save_image(&images.join("shot.png"));

        for label in [
            "spore-session://other/shot.png",
            "spore-session://current/../shot.png",
            "spore-session://current//etc/passwd",
            "spore-session://current/nested/shot.png",
            "spore-session://current/.hidden.png",
            "spore-session://current/missing.png",
        ] {
            assert!(
                native(directory.path(), Some(&images), label, 24, 4).is_none(),
                "{label} must not resolve"
            );
        }
        assert!(
            native(
                directory.path(),
                None,
                "spore-session://current/shot.png",
                24,
                4
            )
            .is_none(),
            "a session label needs the current session images directory"
        );
        assert!(native(directory.path(), None, "../large.png", 24, 4).is_none());
        assert!(
            native(
                directory.path(),
                None,
                &directory.path().join("large.png").to_string_lossy(),
                24,
                4
            )
            .is_none(),
            "absolute host paths are rejected"
        );
    }

    #[test]
    fn native_previews_stay_within_cell_and_pixel_bounds() {
        let directory = tempfile::tempdir().unwrap();
        image::RgbaImage::from_fn(4000, 500, |x, y| {
            image::Rgba([(x % 255) as u8, (y % 255) as u8, 90, 255])
        })
        .save(directory.path().join("wide.png"))
        .unwrap();

        let wide = native(directory.path(), None, "wide.png", usize::MAX, usize::MAX)
            .expect("wide preview");
        assert_eq!(wide.columns, 256, "columns keep the portable cap");
        assert_eq!(wide.rows, 16);
        assert_eq!(wide.width, 2048, "pixels are capped on the long axis");
        assert_eq!(wide.height, 256);
        assert!(wide.width <= wide.columns as u32 * 8);
        assert!(wide.height <= wide.rows as u32 * 16);
        assert!((wide.width as f64 / wide.height as f64 - 8.0).abs() < 0.01);
        assert_eq!(
            wide.rgba.len(),
            wide.width as usize * wide.height as usize * 4
        );

        let narrow = native(directory.path(), None, "wide.png", 12, 4).expect("narrow preview");
        assert!(narrow.columns <= 12);
        assert!(narrow.rows <= 4);
        assert!(narrow.width <= narrow.columns as u32 * 8);
        assert!(narrow.height <= narrow.rows as u32 * 16);
        assert_eq!(
            narrow.rgba.len(),
            narrow.width as usize * narrow.height as usize * 4
        );

        image::RgbaImage::from_fn(100, 4000, |_, y| {
            image::Rgba([40, (y % 255) as u8, 200, 255])
        })
        .save(directory.path().join("tall.png"))
        .unwrap();
        assert!(
            native(directory.path(), None, "tall.png", 24, 4).is_none(),
            "a very tall image collapses below four columns"
        );
    }

    #[test]
    fn native_cache_shares_pixels_and_invalidates_file_and_geometry_changes() {
        let directory = tempfile::tempdir().unwrap();
        save_image(&directory.path().join("cached.png"));
        let first = native(directory.path(), None, "cached.png", 64, 10).unwrap();
        let second = native(directory.path(), None, "cached.png", 64, 10).unwrap();
        assert!(std::sync::Arc::ptr_eq(&first.rgba, &second.rgba));
        let resized = native(directory.path(), None, "cached.png", 12, 4).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&first.rgba, &resized.rgba));
        image::RgbaImage::new(120, 40)
            .save(directory.path().join("cached.png"))
            .unwrap();
        let replaced = native(directory.path(), None, "cached.png", 64, 10).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&first.rgba, &replaced.rgba));
        std::fs::remove_file(directory.path().join("cached.png")).unwrap();
        assert!(native(directory.path(), None, "cached.png", 64, 10).is_none());
        let cache = native_cache().lock().unwrap();
        assert!(cache.len() <= MAX_CACHED);
        assert!(
            cache
                .values()
                .flatten()
                .map(|value| value.rgba.len())
                .sum::<usize>()
                <= 16 * 1024 * 1024
        );
    }
}
