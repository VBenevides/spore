//! State-directory cleanup: idle sessions, their scratch directories, and the
//! stored text of tool outputs on archived pages.
//!
//! Cleanup never touches a journal another process holds open and never rewrites
//! model context: archived records are display-only, so shortening them cannot
//! change a request. A favorite page does not exempt its session; the favorite
//! lives in the journal, so it disappears with the session.
use crate::config::Config;
use crate::sessions::IdleJournal;
use crate::state;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Bounds applied by one cleanup pass.
#[derive(Clone, Copy, Debug)]
pub struct Policy {
    /// Sessions untouched for this many hours are deleted. Zero keeps every session.
    pub session_hours: u64,
    /// Stored text cap for one archived tool output. Zero keeps every output.
    pub archived_tool_bytes: u64,
}

impl Policy {
    pub fn from_config(config: &Config) -> Self {
        Self {
            session_hours: config.session_retention_days.saturating_mul(24),
            archived_tool_bytes: config.archived_tool_limit_kb.saturating_mul(1_024),
        }
    }
}

/// What one cleanup pass changed. Every field is a count or a size, never a
/// session identity or stored content.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub sessions_deleted: usize,
    /// Sessions kept because a process still has them open.
    pub live_skipped: usize,
    pub shell_entries_deleted: usize,
    pub project_tmp_entries_deleted: usize,
    pub tools_pruned: usize,
    pub bytes_freed: u64,
    pub errors: usize,
    /// Abandoned scratch directories removed by `delete_abandoned_scratch`.
    pub scratch_abandoned: usize,
    /// Total size of the scratch of sessions that a live process owns. These
    /// directories are reported and never removed.
    pub live_scratch_bytes: u64,
}

impl Report {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    pub fn changed(&self) -> bool {
        self.sessions_deleted > 0
            || self.shell_entries_deleted > 0
            || self.tools_pruned > 0
            || self.bytes_freed > 0
            || self.scratch_abandoned > 0
            || self.project_tmp_entries_deleted > 0
    }
}

/// Delete idle sessions and their scratch directories, then prune archived tool
/// output text. `keep_session` is the session this process owns.
pub fn clean(state_dir: &Path, policy: &Policy, keep_session: Option<&str>) -> Report {
    let mut report = Report::default();
    crate::trash::purge(state_dir, keep_session, SystemTime::now(), &mut report);
    // Abandoned scratch has its own short limit. It does not depend on the
    // session retention, so a setting of zero days still removes dead data.
    let abandoned_after = Duration::from_secs(ABANDONED_SCRATCH_HOURS * 3_600);
    delete_abandoned_scratch(
        state_dir,
        keep_session,
        SystemTime::now(),
        abandoned_after,
        &mut report,
    );
    delete_abandoned_session_tmp(
        state_dir,
        &spore_policy::private_tmp::host_tmp(),
        keep_session,
        SystemTime::now(),
        abandoned_after,
        &mut report,
    );
    if policy.session_hours > 0 {
        let retention = Duration::from_secs(policy.session_hours.saturating_mul(3_600));
        let Some(age) = SystemTime::now().checked_sub(retention) else {
            return report;
        };
        delete_idle_sessions(state_dir, age, keep_session, &mut report);
        delete_shell_scratch(state_dir, age, &mut report);
    }
    let limit = usize::try_from(policy.archived_tool_bytes).unwrap_or(usize::MAX);
    prune_archived_tools(state_dir, limit, keep_session, &mut report);
    report
}

/// Remove stale files of any name inside the current project's `.agent-work/tmp`.
/// Keep directories and recent files. Project scratch has no session owner, so
/// its files expire by modification time even while the server remains active.
/// Open each directory without following links and retain its descriptor during
/// traversal. Descriptor-relative paths prevent a replaced parent from escaping
/// the temporary tree. Spore's execution environment provides Linux procfs.
pub fn clean_project_tmp(workspace: &Path, report: &mut Report) {
    clean_project_tmp_at(workspace, SystemTime::now(), report);
}

fn clean_project_tmp_at(workspace: &Path, now: SystemTime, report: &mut Report) {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    fn open_directory(path: &Path) -> io::Result<fs::File> {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
    }
    fn descriptor_path(file: &fs::File) -> std::path::PathBuf {
        std::path::PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
    }
    fn record_error(error: &io::Error, report: &mut Report) {
        if error.kind() != io::ErrorKind::NotFound {
            report.errors += 1;
        }
    }

    let root = match open_directory(workspace) {
        Ok(root) => root,
        Err(error) => {
            record_error(&error, report);
            return;
        }
    };
    let mut directory = root;
    for name in [".agent-work", "tmp"] {
        let path = descriptor_path(&directory).join(name);
        // A link or non-directory in place of the temporary root is not scratch.
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_dir() => return,
            Ok(_) => {}
            Err(error) => {
                record_error(&error, report);
                return;
            }
        }
        directory = match open_directory(&path) {
            Ok(child) => child,
            Err(error) => {
                record_error(&error, report);
                return;
            }
        };
    }
    let max_age = Duration::from_secs(ABANDONED_SCRATCH_HOURS * 3_600);
    let entries = match fs::read_dir(descriptor_path(&directory)) {
        Ok(entries) => entries,
        Err(error) => {
            record_error(&error, report);
            return;
        }
    };
    // Depth-first traversal keeps handles for ancestors, not every sibling.
    let mut pending = vec![(directory, entries)];
    while let Some((directory, mut entries)) = pending.pop() {
        if let Some(entry) = entries.next() {
            pending.push((directory, entries));
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    record_error(&error, report);
                    continue;
                }
            };
            let path = entry.path();
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(error) => {
                    record_error(&error, report);
                    continue;
                }
            };
            if meta.is_dir() {
                match open_directory(&path) {
                    Ok(child) => match fs::read_dir(descriptor_path(&child)) {
                        Ok(entries) => pending.push((child, entries)),
                        Err(error) => record_error(&error, report),
                    },
                    Err(error) => record_error(&error, report),
                }
                continue;
            }
            let old_enough = meta
                .modified()
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age >= max_age);
            if !old_enough {
                continue;
            }
            match fs::remove_file(&path) {
                Ok(()) => {
                    report.project_tmp_entries_deleted += 1;
                    if meta.is_file() {
                        report.bytes_freed = report.bytes_freed.saturating_add(meta.len());
                    }
                }
                Err(error) => record_error(&error, report),
            }
        }
    }
}

fn delete_idle_sessions(
    state_dir: &Path,
    cutoff: SystemTime,
    keep_session: Option<&str>,
    report: &mut Report,
) {
    for candidate in crate::application::session_candidates(state_dir) {
        if Some(candidate.id.as_str()) == keep_session || candidate.modified >= cutoff {
            continue;
        }
        let journal = match IdleJournal::open(&candidate.path) {
            Ok(Some(journal)) => journal,
            Ok(None) => {
                report.live_skipped += 1;
                continue;
            }
            Err(_) => {
                report.errors += 1;
                continue;
            }
        };
        let size = fs::metadata(&candidate.path).map_or(0, |metadata| metadata.len());
        if journal.delete().is_err() {
            report.errors += 1;
            continue;
        }
        report.sessions_deleted += 1;
        report.bytes_freed = report.bytes_freed.saturating_add(size);
        // Session-owned payloads go with the journal: images, saved jobs, and
        // the scratch directory this session's executions created.
        for owned in [
            state::sessions_dir(state_dir).join(&candidate.id),
            state_dir.join("jobs").join(&candidate.id),
            state::shell_dir(state_dir).join(&candidate.id),
        ] {
            match remove_owned(&owned) {
                Ok(bytes) => report.bytes_freed = report.bytes_freed.saturating_add(bytes),
                Err(_) => report.errors += 1,
            }
        }
    }
}

/// How long scratch with no live owner stays before the cleanup removes it.
pub const ABANDONED_SCRATCH_HOURS: u64 = 12;

/// Prefix of the output directory of one sandbox environment.
const OUTPUT_PREFIX: &str = "spore-sandbox-output-";

/// Remove the scratch that no live process owns, and report the size of the
/// scratch that one does. The scratch root of a session is
/// `shell/<session>/`. It holds one `spore-sandbox-output-*` directory for each
/// environment that the session created. A directory is abandoned when:
///
/// 1. a marker names a process that is gone, or
/// 2. no marker exists and the directory is older than `max_age`.
///
/// A directory with a live marker is never removed, however old it is. The
/// session that the caller owns (`keep_session`) is never removed either, so a
/// process that has no marker yet stays safe.
fn delete_abandoned_scratch(
    state_dir: &Path,
    keep_session: Option<&str>,
    now: SystemTime,
    max_age: Duration,
    report: &mut Report,
) {
    let shell = state::shell_dir(state_dir);
    let Ok(sessions) = fs::read_dir(&shell) else {
        return;
    };
    for session in sessions.filter_map(Result::ok) {
        let name = session.file_name().to_string_lossy().into_owned();
        if !is_session_scratch(&name) {
            continue;
        }
        let root = session.path();
        let Ok(root_meta) = fs::symlink_metadata(&root) else {
            continue;
        };
        // A link is never followed. The top-level pass removes a stray link.
        if !root_meta.is_dir() {
            continue;
        }
        let owned_here = Some(name.as_str()) == keep_session;
        let Ok(children) = fs::read_dir(&root) else {
            continue;
        };
        for child in children.filter_map(Result::ok) {
            let child_name = child.file_name().to_string_lossy().into_owned();
            if !child_name.starts_with(OUTPUT_PREFIX) {
                continue;
            }
            let path = child.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                let _ = fs::remove_file(&path);
                continue;
            }
            if !meta.is_dir() {
                continue;
            }
            let owner = spore_policy::scratch_owner::state(&path);
            if owner == spore_policy::scratch_owner::State::Live || owned_here {
                report.live_scratch_bytes = report
                    .live_scratch_bytes
                    .saturating_add(directory_bytes(&path));
                continue;
            }
            let old_enough = meta
                .modified()
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age >= max_age);
            if owner == spore_policy::scratch_owner::State::Unknown && !old_enough {
                continue;
            }
            spore_policy::bubblewrap::remove_output_tree(&path);
            if path.exists() {
                report.errors += 1;
            } else {
                report.scratch_abandoned += 1;
            }
        }
    }
}

/// Prefix of a private `/tmp` directory that a sandbox session owns.
const SESSION_TMP_PREFIX: &str = spore_policy::private_tmp::PREFIX;

/// Remove the private `/tmp` directories of sessions that no live process owns.
/// Two places hold them: `<host tmp>/spore` and `<state>/shell/tmp`. A directory
/// is removed when its marker names a dead process, or when it has no marker and
/// is older than `max_age`. The session that the caller owns is never removed.
fn delete_abandoned_session_tmp(
    state_dir: &Path,
    host_tmp: &Path,
    keep_session: Option<&str>,
    now: SystemTime,
    max_age: Duration,
    report: &mut Report,
) {
    let places = [
        host_tmp.join(spore_policy::private_tmp::BASE_NAME),
        state::shell_dir(state_dir).join("tmp"),
    ];
    for place in places {
        // A link in place of the base is never followed.
        let Ok(meta) = fs::symlink_metadata(&place) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let Ok(children) = fs::read_dir(&place) else {
            continue;
        };
        for child in children.filter_map(Result::ok) {
            let name = child.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_prefix(SESSION_TMP_PREFIX) else {
                continue;
            };
            let path = child.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                let _ = fs::remove_file(&path);
                continue;
            }
            if !meta.is_dir() {
                continue;
            }
            let owner = spore_policy::scratch_owner::state(&path);
            if owner == spore_policy::scratch_owner::State::Live || Some(id) == keep_session {
                report.live_scratch_bytes = report
                    .live_scratch_bytes
                    .saturating_add(directory_bytes(&path));
                continue;
            }
            let old_enough = meta
                .modified()
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age >= max_age);
            if owner == spore_policy::scratch_owner::State::Unknown && !old_enough {
                continue;
            }
            spore_policy::bubblewrap::remove_output_tree(&path);
            if path.exists() {
                report.errors += 1;
            } else {
                report.scratch_abandoned += 1;
            }
        }
    }
}

fn delete_shell_scratch(state_dir: &Path, cutoff: SystemTime, report: &mut Report) {
    let shell = state::shell_dir(state_dir);
    let Ok(entries) = fs::read_dir(&shell) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Only Spore's own per-run directories and the scratch root of a session
        // whose journal is gone are scratch. Shared caches stay.
        let scratch = name.starts_with("spore-")
            || (is_session_scratch(&name) && !state::session_path(state_dir, &name).is_file());
        if !scratch {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
        if modified >= cutoff {
            continue;
        }
        let path = entry.path();
        if fs::symlink_metadata(&path).is_ok_and(|link| link.file_type().is_symlink()) {
            let _ = fs::remove_file(&path);
            continue;
        }
        match remove_owned(&path) {
            Ok(bytes) => {
                report.shell_entries_deleted += 1;
                report.bytes_freed = report.bytes_freed.saturating_add(bytes);
            }
            Err(_) => report.errors += 1,
        }
    }
}

const CLEANUP_STAMP_FILE: &str = "cleanup-stamps.json";
const CLEANUP_STAMP_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct FileStamp {
    len: u64,
    modified: u64,
    modified_nanos: u32,
    changed: u64,
    changed_nanos: u32,
    inode: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct CleanedSession {
    file: FileStamp,
    archived_tool_bytes: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct CleanupStamps {
    sessions: BTreeMap<String, CleanedSession>,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let modified = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    let mut stamp = FileStamp {
        len: metadata.len(),
        modified: modified.as_secs(),
        modified_nanos: modified.subsec_nanos(),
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

fn load_cleanup_stamps(state_dir: &Path) -> CleanupStamps {
    let path = state_dir.join(CLEANUP_STAMP_FILE);
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return CleanupStamps::default();
    };
    if !metadata.is_file() || metadata.len() > CLEANUP_STAMP_LIMIT {
        return CleanupStamps::default();
    }
    let Ok(bytes) = fs::read(&path) else {
        return CleanupStamps::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn save_cleanup_stamps(state_dir: &Path, stamps: &CleanupStamps) -> io::Result<()> {
    let path = state_dir.join(CLEANUP_STAMP_FILE);
    let mut file = tempfile::NamedTempFile::new_in(state_dir)?;
    {
        use std::io::{BufWriter, Write};
        let mut writer = BufWriter::new(file.as_file_mut());
        serde_json::to_writer(&mut writer, stamps).map_err(io::Error::other)?;
        writer.flush()?;
    }
    file.persist(&path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
static JOURNAL_OPEN_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn prune_archived_tools(
    state_dir: &Path,
    limit: usize,
    keep_session: Option<&str>,
    report: &mut Report,
) {
    let mut stamps = load_cleanup_stamps(state_dir);
    let mut dirty = false;
    let limit = limit as u64;
    let mut seen = BTreeSet::new();
    for candidate in crate::application::session_candidates(state_dir) {
        seen.insert(candidate.id.clone());
        if Some(candidate.id.as_str()) == keep_session {
            continue;
        }
        let current = file_stamp(&candidate.path);
        if let Some(file) = current
            && stamps
                .sessions
                .get(&candidate.id)
                .is_some_and(|saved| saved.file == file && saved.archived_tool_bytes == limit)
        {
            continue;
        }
        #[cfg(test)]
        JOURNAL_OPEN_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let opened = IdleJournal::open(&candidate.path);
        match opened {
            Ok(Some(mut journal)) => match journal.prune_archived_tools(limit as usize) {
                Ok((pruned, saved)) => {
                    report.tools_pruned += pruned;
                    report.bytes_freed = report.bytes_freed.saturating_add(saved);
                    if let Some(file) = file_stamp(&candidate.path).or(current) {
                        stamps.sessions.insert(
                            candidate.id,
                            CleanedSession {
                                file,
                                archived_tool_bytes: limit,
                            },
                        );
                        dirty = true;
                    }
                }
                Err(_) => {
                    report.errors += 1;
                    dirty |= stamps.sessions.remove(&candidate.id).is_some();
                }
            },
            Ok(None) => {
                // A live journal was not cleaned. Leave it unstamped so a later
                // pass can prune it after the owner closes it.
                dirty |= stamps.sessions.remove(&candidate.id).is_some();
            }
            Err(_) => {
                report.errors += 1;
                dirty |= stamps.sessions.remove(&candidate.id).is_some();
            }
        }
    }
    let before = stamps.sessions.len();
    stamps.sessions.retain(|id, _| seen.contains(id));
    dirty |= stamps.sessions.len() != before;
    if dirty {
        let _ = save_cleanup_stamps(state_dir, &stamps);
    }
}

/// A directory named like one of Spore's eight-character session identifiers.
fn is_session_scratch(name: &str) -> bool {
    name.len() == 8 && name.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Remove one state-owned path, returning the bytes it held. A symlink is
/// removed as a link so cleanup never follows it outside the state directory.
pub(crate) fn remove_owned(path: &Path) -> io::Result<u64> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() {
        fs::remove_file(path)?;
        return Ok(0);
    }
    if metadata.is_file() {
        let size = metadata.len();
        fs::remove_file(path)?;
        return Ok(size);
    }
    if !metadata.is_dir() {
        return Ok(0);
    }
    let size = directory_bytes(path);
    fs::remove_dir_all(path)?;
    Ok(size)
}

/// Bounded size of a directory tree, used only for the report.
fn directory_bytes(root: &Path) -> u64 {
    const LIMIT: usize = 4_096;
    let mut total = 0u64;
    let mut pending = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            seen += 1;
            if seen > LIMIT {
                return total;
            }
            match entry.metadata() {
                Ok(metadata) if metadata.is_dir() => pending.push(entry.path()),
                Ok(metadata) => total = total.saturating_add(metadata.len()),
                Err(_) => {}
            }
        }
    }
    total
}

/// One cleanup summary line for the client.
pub fn summary(report: &Report) -> String {
    if !report.changed() {
        return "Storage clean: nothing to remove.".into();
    }
    let mut parts = Vec::new();
    if report.sessions_deleted > 0 {
        parts.push(format!("{} session(s)", report.sessions_deleted));
    }
    if report.shell_entries_deleted > 0 {
        parts.push(format!("{} scratch dir(s)", report.shell_entries_deleted));
    }
    if report.tools_pruned > 0 {
        parts.push(format!("{} archived tool output(s)", report.tools_pruned));
    }
    if report.scratch_abandoned > 0 {
        parts.push(format!(
            "{} abandoned sandbox dir(s)",
            report.scratch_abandoned
        ));
    }
    if report.project_tmp_entries_deleted > 0 {
        parts.push(format!(
            "{} project temporary file(s)",
            report.project_tmp_entries_deleted
        ));
    }
    let mut line = format!(
        "Storage clean: {} freed with {}.",
        bytes(report.bytes_freed),
        parts.join(", ")
    );
    if report.live_skipped > 0 {
        line.push_str(&format!(" Kept {} live session(s).", report.live_skipped));
    }
    if report.errors > 0 {
        line.push_str(&format!(" {} path(s) failed.", report.errors));
    }
    line
}

/// How often the server repeats the cleanup while it runs.
pub const CLEANUP_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// Repeat the cleanup on a timer until `stop` fires. Each pass runs in a
/// blocking task, so a slow disk never delays a request. A pass that is still
/// running when the next tick arrives is not started a second time. `current`
/// names the session this process owns at each tick, because `/resume` changes
/// it. `report` receives every pass that changed something or found a large
/// live tree.
pub async fn run_periodic_cleanup(
    state_dir: std::path::PathBuf,
    workspace: std::path::PathBuf,
    policy: Policy,
    current: tokio::sync::watch::Receiver<String>,
    interval: Duration,
    stop: tokio_util::sync::CancellationToken,
    report: impl Fn(&Report) + Send + Sync + 'static,
) {
    let report = std::sync::Arc::new(report);
    let mut timer = tokio::time::interval(interval);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick is immediate. The startup pass covers that moment.
    timer.tick().await;
    let mut running: Option<tokio::task::JoinHandle<()>> = None;
    loop {
        tokio::select! {
            () = stop.cancelled() => break,
            _ = timer.tick() => {}
        }
        if running.as_ref().is_some_and(|task| !task.is_finished()) {
            continue;
        }
        let directory = state_dir.clone();
        let workspace = workspace.clone();
        let session = current.borrow().clone();
        let sink = std::sync::Arc::clone(&report);
        running = Some(tokio::task::spawn_blocking(move || {
            let keep = (!session.is_empty()).then_some(session.as_str());
            let mut result = clean(&directory, &policy, keep);
            clean_project_tmp(&workspace, &mut result);
            if result.changed() || live_scratch_notice(&result).is_some() {
                sink(&result);
            }
        }));
    }
    // A pass that already started finishes before the cleanup task exits.
    if let Some(task) = running {
        let _ = task.await;
    }
}

/// Live scratch above this size is reported once for each cleanup pass.
pub const LIVE_SCRATCH_NOTICE_BYTES: u64 = 1024 * 1024 * 1024;

/// One line about the size of the scratch that live sessions own, or `None`
/// when it is small. The cleanup never removes this data. The line lets the user
/// see a build that grows inside a long session.
pub fn live_scratch_notice(report: &Report) -> Option<String> {
    (report.live_scratch_bytes >= LIVE_SCRATCH_NOTICE_BYTES).then(|| {
        format!(
            "Live sandbox data uses {}. It stays until its session ends.",
            bytes(report.live_scratch_bytes)
        )
    })
}

fn bytes(value: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut size = value as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit + 1 < UNITS.len() {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::state;
    use serde_json::json;
    use spore_agent::SessionStore;
    use std::path::PathBuf;

    fn state_dir(root: &Path) -> PathBuf {
        let state_dir = root.join("state");
        state::ensure_layout(&state_dir).unwrap();
        state_dir
    }

    fn session(state_dir: &Path, id: &str, records: &[Value]) -> PathBuf {
        let path = state::sessions_dir(state_dir).join(format!("{id}.jsonl"));
        let mut journal = crate::sessions::Session::create_new(&path).unwrap();
        for record in records {
            journal.append(record.clone()).unwrap();
        }
        path
    }

    fn age(path: &Path, days: u64) {
        let modified = SystemTime::now() - Duration::from_secs(days * 86_400);
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_times(
            fs::FileTimes::new()
                .set_accessed(modified)
                .set_modified(modified),
        )
        .unwrap();
    }

    fn old_policy() -> Policy {
        Policy {
            session_hours: 168,
            archived_tool_bytes: 0,
        }
    }

    #[test]
    fn a_recent_session_survives_while_an_old_one_is_deleted() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let fresh = session(
            &state_dir,
            "Fresh111",
            &[json!({"type":"message","message":{"role":"user","text":"hi"}})],
        );
        let stale = session(
            &state_dir,
            "Stale111",
            &[json!({"type":"message","message":{"role":"user","text":"bye"}})],
        );
        fs::create_dir_all(state::sessions_dir(&state_dir).join("Stale111")).unwrap();
        fs::write(
            state::sessions_dir(&state_dir)
                .join("Stale111")
                .join("keep.png"),
            b"image",
        )
        .unwrap();
        age(&stale, 30);
        let report = clean(&state_dir, &old_policy(), Some("Fresh111"));
        assert_eq!(report.sessions_deleted, 1);
        assert!(fresh.is_file());
        assert!(!stale.exists());
        assert!(!state::sessions_dir(&state_dir).join("Stale111").exists());
        assert!(report.bytes_freed > 0);
    }

    #[test]
    fn a_live_session_is_never_deleted() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let path = state::sessions_dir(&state_dir).join("Live1111.jsonl");
        let mut live = crate::sessions::Session::create_new(&path).unwrap();
        live.append(json!({"type":"message","message":{"role":"user","text":"hi"}}))
            .unwrap();
        age(&path, 30);
        let report = clean(&state_dir, &old_policy(), None);
        assert_eq!(report.sessions_deleted, 0);
        assert_eq!(report.live_skipped, 1);
        assert!(path.is_file());
    }

    #[test]
    fn a_favorite_page_does_not_exempt_an_idle_session() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let path = session(
            &state_dir,
            "Fav11111",
            &[
                json!({"type":"message","message":{"role":"user","text":"hi"}}),
                json!({"type":"page_favorite","prompt_id":1,"favorite":true}),
            ],
        );
        fs::create_dir_all(state::sessions_dir(&state_dir).join("Fav11111")).unwrap();
        fs::write(
            state::sessions_dir(&state_dir)
                .join("Fav11111")
                .join("keep.png"),
            b"image",
        )
        .unwrap();
        age(&path, 30);
        let report = clean(&state_dir, &old_policy(), None);
        assert_eq!(report.sessions_deleted, 1);
        assert!(!path.exists());
        assert!(!state::sessions_dir(&state_dir).join("Fav11111").exists());
    }

    #[test]
    fn archived_tool_output_is_capped_but_active_output_is_not() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let long = "x".repeat(64 * 1024);
        let path = session(
            &state_dir,
            "Prune111",
            &[
                json!({"type":"message","message":{"role":"user","text":"first"}}),
                json!({"type":"tool_outcome","id":"old","message":{"role":"tool","text":long,"tool_call_id":"old"}}),
                json!({"type":"message","message":{"role":"user","text":"second"}}),
                json!({"type":"context_checkpoint","through":1,"active_from":3,"summary":"so far"}),
                json!({"type":"tool_outcome","id":"new","message":{"role":"tool","text":long,"tool_call_id":"new"}}),
            ],
        );
        let report = clean(
            &state_dir,
            &Policy {
                session_hours: 168,
                archived_tool_bytes: 4_096,
            },
            None,
        );
        assert_eq!(report.tools_pruned, 1);
        let records = crate::sessions::read_live_records(&state_dir, "Prune111").unwrap();
        let archived = records[1]["message"]["text"].as_str().unwrap();
        let active = records[4]["message"]["text"].as_str().unwrap();
        assert!(archived.len() < 64 * 1024, "{}", archived.len());
        assert!(archived.contains("archived tool output pruned"));
        assert_eq!(active.len(), 64 * 1024);
        assert!(path.is_file());
    }

    #[test]
    fn session_scratch_leaves_with_its_session() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let shell = state::shell_dir(&state_dir);
        let path = session(
            &state_dir,
            "Scratch1",
            &[json!({"type":"message","message":{"role":"user","text":"hi"}})],
        );
        let owned = shell.join("Scratch1");
        fs::create_dir_all(owned.join("spore-sandbox-output-abc")).unwrap();
        fs::write(owned.join("spore-sandbox-output-abc/out"), b"output").unwrap();
        age(&path, 30);
        let report = clean(&state_dir, &old_policy(), None);
        assert_eq!(report.sessions_deleted, 1);
        assert!(!owned.exists(), "the session scratch directory is freed");
        assert!(report.bytes_freed >= 6);
    }

    #[test]
    fn a_live_session_keeps_its_scratch_and_orphans_are_swept() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let shell = state::shell_dir(&state_dir);
        let live = session(
            &state_dir,
            "Live2222",
            &[json!({"type":"message","message":{"role":"user","text":"hi"}})],
        );
        age(&live, 30);
        let kept = shell.join("Live2222");
        fs::create_dir_all(&kept).unwrap();
        let orphan = shell.join("Orphan22");
        fs::create_dir_all(&orphan).unwrap();
        let modified = SystemTime::now() - Duration::from_secs(30 * 86_400);
        for directory in [&kept, &orphan] {
            let handle = fs::File::open(directory).unwrap();
            handle
                .set_times(fs::FileTimes::new().set_modified(modified))
                .unwrap();
        }
        let report = clean(&state_dir, &old_policy(), Some("Live2222"));
        assert_eq!(report.sessions_deleted, 0, "the live session is skipped");
        assert!(kept.is_dir(), "a running session keeps its scratch");
        assert!(!orphan.exists(), "scratch without a journal is swept");
        assert_eq!(report.shell_entries_deleted, 1);
    }

    #[test]
    fn shell_scratch_is_removed_but_shared_caches_stay() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let shell = state::shell_dir(&state_dir);
        let scratch = shell.join("spore-output-abc");
        fs::create_dir_all(&scratch).unwrap();
        fs::write(scratch.join("log"), b"log").unwrap();
        fs::create_dir_all(shell.join(".cargo")).unwrap();
        fs::write(shell.join(".cargo/registry"), b"cache").unwrap();
        let modified = SystemTime::now() - Duration::from_secs(30 * 86_400);
        let directory = fs::File::open(&scratch).unwrap();
        directory
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        drop(directory);
        let report = clean(&state_dir, &old_policy(), None);
        assert_eq!(report.shell_entries_deleted, 1);
        assert!(!scratch.exists());
        assert!(shell.join(".cargo/registry").is_file());
    }

    /// Make `shell/<session>/spore-sandbox-output-<tag>` with one file in it and
    /// an age in hours. The session journal exists only when `journal` is true.
    fn output_dir(state_dir: &Path, session_id: &str, tag: &str, hours: u64) -> std::path::PathBuf {
        let path = state::shell_dir(state_dir)
            .join(session_id)
            .join(format!("spore-sandbox-output-{tag}"));
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("big"), vec![0_u8; 4096]).unwrap();
        let modified = SystemTime::now() - Duration::from_secs(hours * 3_600);
        let directory = fs::File::open(&path).unwrap();
        directory
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        path
    }

    fn sweep(state_dir: &Path, keep: Option<&str>) -> Report {
        let mut report = Report::default();
        delete_abandoned_scratch(
            state_dir,
            keep,
            SystemTime::now(),
            Duration::from_secs(ABANDONED_SCRATCH_HOURS * 3_600),
            &mut report,
        );
        report
    }

    fn dead_marker(path: &Path) {
        fs::write(
            path.join(spore_policy::scratch_owner::MARKER),
            br#"{"pid":4294967294,"start":1}"#,
        )
        .unwrap();
    }

    #[test]
    fn sbx_07_e4_a_directory_with_a_dead_owner_is_removed_at_once() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        session(
            &state_dir,
            "Live1111",
            &[json!({"type":"message","message":{"role":"user","text":"hi"}})],
        );
        // A fresh directory: age alone would keep it. The dead marker removes it.
        let path = output_dir(&state_dir, "Live1111", "dead", 0);
        dead_marker(&path);
        let report = sweep(&state_dir, None);
        assert!(!path.exists());
        assert_eq!(report.scratch_abandoned, 1);
        assert_eq!(report.errors, 0);
    }

    #[test]
    fn sbx_07_e5_a_live_owner_keeps_its_directory_however_old_it_is() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let path = output_dir(&state_dir, "Other111", "live", 24 * 30);
        spore_policy::scratch_owner::claim(&path).unwrap();
        let report = sweep(&state_dir, None);
        assert!(path.join("big").is_file(), "a live owner keeps the tree");
        assert_eq!(report.scratch_abandoned, 0);
        // E15: the size of live data is reported and never deleted.
        assert!(report.live_scratch_bytes >= 4096, "{report:?}");
    }

    #[test]
    fn sbx_07_a_directory_with_no_marker_follows_the_age_rule() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let young = output_dir(&state_dir, "Other111", "young", 11);
        let old = output_dir(&state_dir, "Other111", "old", 13);
        let report = sweep(&state_dir, None);
        assert!(young.exists(), "11 hours is below the 12 hour limit");
        assert!(!old.exists(), "13 hours is above it");
        assert_eq!(report.scratch_abandoned, 1);
    }

    #[test]
    fn sbx_07_the_session_this_process_owns_is_never_swept() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        // No marker and very old: only the keep rule protects it.
        let path = output_dir(&state_dir, "Mine1111", "mine", 24 * 30);
        let report = sweep(&state_dir, Some("Mine1111"));
        assert!(path.join("big").is_file());
        assert_eq!(report.scratch_abandoned, 0);
        assert!(report.live_scratch_bytes >= 4096);
    }

    #[test]
    fn sbx_07_e6_e7_a_read_only_tree_goes_and_a_link_is_not_followed() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("keep.txt"), "keep").unwrap();
        let path = output_dir(&state_dir, "Other111", "ro", 0);
        dead_marker(&path);
        fs::create_dir_all(path.join("cache/sub")).unwrap();
        fs::write(path.join("cache/sub/f"), "x").unwrap();
        std::os::unix::fs::symlink(outside.path(), path.join("link")).unwrap();
        fs::set_permissions(path.join("cache/sub/f"), fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(path.join("cache/sub"), fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(path.join("cache"), fs::Permissions::from_mode(0o555)).unwrap();
        let report = sweep(&state_dir, None);
        assert!(!path.exists(), "the read-only tree is removed");
        assert_eq!(report.errors, 0);
        assert_eq!(
            fs::read_to_string(outside.path().join("keep.txt")).unwrap(),
            "keep",
            "the target of a link inside the tree stays"
        );
    }

    #[test]
    fn sbx_07_e8_other_names_and_the_shared_caches_stay() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let session_root = state::shell_dir(&state_dir).join("Other111");
        let other = session_root.join("not-spore-output");
        let toolchains = session_root.join("toolchains");
        for path in [&other, &toolchains] {
            fs::create_dir_all(path).unwrap();
            fs::write(path.join("f"), "x").unwrap();
            let old = SystemTime::now() - Duration::from_secs(90 * 86_400);
            fs::File::open(path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(old))
                .unwrap();
        }
        let report = sweep(&state_dir, None);
        assert!(other.join("f").is_file() && toolchains.join("f").is_file());
        assert_eq!(report.scratch_abandoned, 0);
    }

    #[test]
    fn sbx_07_e9_a_failed_removal_is_counted_and_does_not_stop_the_pass() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let good = output_dir(&state_dir, "Other111", "good", 0);
        dead_marker(&good);
        // A session root with no write bit: the child cannot be unlinked there.
        let blocked = output_dir(&state_dir, "Block111", "blocked", 0);
        dead_marker(&blocked);
        let block_root = blocked.parent().unwrap().to_path_buf();
        fs::set_permissions(&block_root, fs::Permissions::from_mode(0o555)).unwrap();
        let report = sweep(&state_dir, None);
        fs::set_permissions(&block_root, fs::Permissions::from_mode(0o755)).unwrap();
        // Root can write anywhere, so the failure cannot be forced for root.
        if report.errors == 1 {
            assert!(blocked.exists());
        }
        assert!(!good.exists(), "the other directory is still removed");
    }

    #[test]
    fn sbx_07_e10_two_servers_never_remove_each_others_live_data() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let theirs = output_dir(&state_dir, "Peer1111", "peer", 24 * 30);
        spore_policy::scratch_owner::claim(&theirs).unwrap();
        // Run the pass as the other server twice, one after the other.
        for _ in 0..2 {
            let report = sweep(&state_dir, Some("Mine1111"));
            assert_eq!(report.scratch_abandoned, 0);
        }
        assert!(theirs.join("big").is_file());
    }

    #[test]
    fn sbx_07_a_stray_link_in_a_session_root_is_unlinked_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("keep.txt"), "keep").unwrap();
        let session_root = state::shell_dir(&state_dir).join("Other111");
        fs::create_dir_all(&session_root).unwrap();
        let link = session_root.join("spore-sandbox-output-link");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        sweep(&state_dir, None);
        assert!(fs::symlink_metadata(&link).is_err(), "the link is gone");
        assert!(outside.path().join("keep.txt").is_file());
    }

    fn timer_fixture() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (root, state_dir, count)
    }

    fn start_timer(
        state_dir: &Path,
        count: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
        session: &str,
    ) -> (
        tokio::task::JoinHandle<()>,
        tokio_util::sync::CancellationToken,
        tokio::sync::watch::Sender<String>,
    ) {
        let stop = tokio_util::sync::CancellationToken::new();
        let (sender, receiver) = tokio::sync::watch::channel(session.to_owned());
        let counter = std::sync::Arc::clone(count);
        let task = tokio::spawn(run_periodic_cleanup(
            state_dir.to_path_buf(),
            state_dir.parent().unwrap().to_path_buf(),
            old_policy(),
            receiver,
            Duration::from_secs(60),
            stop.clone(),
            move |_| {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            },
        ));
        (task, stop, sender)
    }

    /// Advance the paused clock by one interval. The timer task must first run
    /// to its `interval` await, or the advance passes before it registers.
    async fn tick() {
        settle().await;
        tokio::time::advance(Duration::from_secs(60)).await;
        settle().await;
    }

    /// Let the blocking pass finish. A blocking task runs on a real thread, so
    /// the paused clock cannot wait for it. Sleep in real time, with a bound.
    async fn settle() {
        // `spawn_blocking` work ends on a real thread. Yield so the runtime can
        // poll the timer task, and pause the real clock briefly between yields.
        for _ in 0..40 {
            tokio::task::yield_now().await;
            tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(5)))
                .await
                .unwrap();
        }
    }

    #[tokio::test(start_paused = true, flavor = "current_thread")]
    async fn sbx_07_e12_e13_the_timer_cleans_at_each_tick_and_stops_with_the_server() {
        let (_root, state_dir, count) = timer_fixture();
        let (task, stop, _session) = start_timer(&state_dir, &count, "Mine1111");
        // Nothing to remove yet: the timer stays quiet.
        tokio::time::advance(Duration::from_secs(61)).await;
        settle().await;
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 0);
        // An abandoned directory appears while the server runs.
        let path = output_dir(&state_dir, "Other111", "dead", 0);
        dead_marker(&path);
        tokio::time::advance(Duration::from_secs(60)).await;
        settle().await;
        assert!(!path.exists(), "the next tick removed it");
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
        // The timer ends with the server and leaves no task behind.
        stop.cancel();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the timer stops")
            .unwrap();
        let again = output_dir(&state_dir, "Other111", "later", 0);
        dead_marker(&again);
        tokio::time::advance(Duration::from_secs(600)).await;
        settle().await;
        assert!(again.exists(), "a stopped timer removes nothing");
    }

    #[tokio::test(start_paused = true, flavor = "current_thread")]
    async fn sbx_07_the_timer_follows_a_resume_to_the_new_session() {
        let (_root, state_dir, count) = timer_fixture();
        // No marker and very old: only the keep rule protects each directory.
        let first = output_dir(&state_dir, "First111", "a", 24 * 30);
        let second = output_dir(&state_dir, "Secnd111", "b", 24 * 30);
        let (task, stop, session) = start_timer(&state_dir, &count, "First111");
        tick().await;
        assert!(first.exists(), "the owned session is protected");
        assert!(!second.exists(), "the other one is abandoned");
        session.send("Secnd111".into()).unwrap();
        let third = output_dir(&state_dir, "Secnd111", "c", 24 * 30);
        let moved = output_dir(&state_dir, "First111", "d", 24 * 30);
        tick().await;
        assert!(third.exists(), "protection moved to the new session");
        assert!(!moved.exists(), "the old session is no longer protected");
        stop.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true, flavor = "current_thread")]
    async fn sbx_07_e14_a_slow_pass_does_not_start_a_second_pass() {
        let (_root, state_dir, _count) = timer_fixture();
        let stop = tokio_util::sync::CancellationToken::new();
        let (_sender, receiver) = tokio::sync::watch::channel("Mine1111".to_owned());
        let started = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let release = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        // A dead directory makes every pass report, and the sink blocks the pass
        // until the test releases it. That models a slow disk.
        let path = output_dir(&state_dir, "Other111", "dead", 0);
        dead_marker(&path);
        let (s, r) = (
            std::sync::Arc::clone(&started),
            std::sync::Arc::clone(&release),
        );
        let task = tokio::spawn(run_periodic_cleanup(
            state_dir.clone(),
            state_dir.parent().unwrap().to_path_buf(),
            old_policy(),
            receiver,
            Duration::from_secs(60),
            stop.clone(),
            move |_| {
                s.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                while !r.load(std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            },
        ));
        tick().await;
        assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 1);
        // Three more ticks pass while the first pass still runs.
        for _ in 0..3 {
            let again = output_dir(&state_dir, "Other111", "more", 0);
            dead_marker(&again);
            tick().await;
            assert!(again.exists(), "no second pass runs while one is active");
        }
        assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 1);
        // The timer task itself stayed responsive, so it can stop at once.
        stop.cancel();
        release.store(true, std::sync::atomic::Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the timer stops after the pass ends")
            .unwrap();
    }

    /// A private `/tmp` directory below `<base>/sandbox_<id>` with one file.
    fn session_tmp(base: &Path, id: &str, hours: u64) -> std::path::PathBuf {
        let path = base.join(format!("sandbox_{id}"));
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("obj.o"), vec![0_u8; 4096]).unwrap();
        let modified = SystemTime::now() - Duration::from_secs(hours * 3_600);
        fs::File::open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        path
    }

    fn sweep_tmp(state_dir: &Path, host: &Path, keep: Option<&str>) -> Report {
        let mut report = Report::default();
        delete_abandoned_session_tmp(
            state_dir,
            host,
            keep,
            SystemTime::now(),
            Duration::from_secs(ABANDONED_SCRATCH_HOURS * 3_600),
            &mut report,
        );
        report
    }

    #[test]
    fn sbx_01_e9_the_cleanup_removes_a_dead_session_tmp_in_both_places() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let host = tempfile::tempdir().unwrap();
        let on_disk = session_tmp(&host.path().join("spore"), "Dead1111", 0);
        let in_state = session_tmp(&state::shell_dir(&state_dir).join("tmp"), "Dead2222", 0);
        dead_marker(&on_disk);
        dead_marker(&in_state);
        let report = sweep_tmp(&state_dir, host.path(), None);
        assert!(!on_disk.exists() && !in_state.exists());
        assert_eq!(report.scratch_abandoned, 2);
    }

    #[test]
    fn sbx_01_e9_a_live_session_keeps_its_tmp_however_old_it_is() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let host = tempfile::tempdir().unwrap();
        let live = session_tmp(&host.path().join("spore"), "Live1111", 24 * 30);
        spore_policy::scratch_owner::claim(&live).unwrap();
        let mine = session_tmp(&host.path().join("spore"), "Mine1111", 24 * 30);
        let report = sweep_tmp(&state_dir, host.path(), Some("Mine1111"));
        assert!(live.join("obj.o").is_file(), "a live marker keeps the tree");
        assert!(mine.join("obj.o").is_file(), "the owned session stays");
        assert_eq!(report.scratch_abandoned, 0);
        assert!(report.live_scratch_bytes >= 8192, "{report:?}");
    }

    #[test]
    fn sbx_01_a_tmp_with_no_marker_follows_the_age_rule() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let host = tempfile::tempdir().unwrap();
        let young = session_tmp(&host.path().join("spore"), "Young111", 11);
        let old = session_tmp(&host.path().join("spore"), "Old11111", 13);
        sweep_tmp(&state_dir, host.path(), None);
        assert!(young.exists());
        assert!(!old.exists());
    }

    #[test]
    fn sbx_01_e11_a_read_only_tree_goes_and_other_names_stay() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let host = tempfile::tempdir().unwrap();
        let base = host.path().join("spore");
        let ro = session_tmp(&base, "Ro111111", 0);
        dead_marker(&ro);
        fs::create_dir_all(ro.join("pkg/mod")).unwrap();
        fs::write(ro.join("pkg/mod/f.go"), "x").unwrap();
        fs::set_permissions(ro.join("pkg/mod/f.go"), fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(ro.join("pkg/mod"), fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(ro.join("pkg"), fs::Permissions::from_mode(0o555)).unwrap();
        let stranger = base.join("not-a-session");
        fs::create_dir_all(&stranger).unwrap();
        fs::write(stranger.join("keep"), "x").unwrap();
        let report = sweep_tmp(&state_dir, host.path(), None);
        assert!(!ro.exists(), "the read-only tree is removed");
        assert!(stranger.join("keep").is_file(), "other names stay");
        assert_eq!(report.errors, 0);
    }

    #[test]
    fn sbx_01_a_link_in_place_of_the_base_is_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let host = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let victim = session_tmp(outside.path(), "Victim11", 24 * 30);
        std::os::unix::fs::symlink(outside.path(), host.path().join("spore")).unwrap();
        sweep_tmp(&state_dir, host.path(), None);
        assert!(
            victim.join("obj.o").is_file(),
            "the link target is untouched"
        );
    }

    #[test]
    fn project_tmp_removes_old_files_of_any_name_but_keeps_recent_files() {
        let root = tempfile::tempdir().unwrap();
        let tmp = root.path().join(".agent-work/tmp");
        fs::create_dir_all(tmp.join("nested")).unwrap();
        for name in ["report.txt", ".hidden", "nested/build.o"] {
            fs::write(tmp.join(name), "old").unwrap();
            age(&tmp.join(name), 1);
        }
        fs::write(tmp.join("nested/recent"), "new").unwrap();
        fs::write(root.path().join(".agent-work/checkpoint"), "keep").unwrap();
        let mut report = Report::default();
        clean_project_tmp(root.path(), &mut report);
        assert!(!tmp.join("report.txt").exists());
        assert!(!tmp.join(".hidden").exists());
        assert!(!tmp.join("nested/build.o").exists());
        assert!(tmp.join("nested/recent").is_file());
        assert!(root.path().join(".agent-work/checkpoint").is_file());
        assert!(tmp.is_dir());
        assert_eq!(report.project_tmp_entries_deleted, 3);
        assert_eq!(report.bytes_freed, 9);
        assert!(report.changed());
        assert!(summary(&report).contains("project temporary"));
        assert_eq!(report.errors, 0);
    }

    #[test]
    fn project_tmp_expires_at_twelve_hours_and_ignores_future_times() {
        let root = tempfile::tempdir().unwrap();
        let tmp = root.path().join(".agent-work/tmp");
        fs::create_dir_all(&tmp).unwrap();
        let now = UNIX_EPOCH + Duration::from_secs(2_000_000_000);
        for (name, modified, removed) in [
            ("boundary", now - Duration::from_secs(12 * 3_600), true),
            ("recent", now - Duration::from_secs(12 * 3_600 - 1), false),
            ("future", now + Duration::from_secs(1), false),
        ] {
            let path = tmp.join(name);
            fs::write(&path, "x").unwrap();
            fs::File::open(&path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(modified))
                .unwrap();
            let mut report = Report::default();
            clean_project_tmp_at(root.path(), now, &mut report);
            assert_eq!(!path.exists(), removed, "{name}");
            assert_eq!(report.errors, 0);
        }
        let mut report = Report::default();
        clean_project_tmp_at(root.path(), now, &mut report);
        assert!(!report.changed(), "repeating cleanup is harmless");
    }

    #[tokio::test(start_paused = true, flavor = "current_thread")]
    async fn project_tmp_is_cleaned_by_the_periodic_timer() {
        let (root, state_dir, count) = timer_fixture();
        let tmp = root.path().join(".agent-work/tmp");
        fs::create_dir_all(&tmp).unwrap();
        let file = tmp.join("arbitrary.log");
        fs::write(&file, "old").unwrap();
        age(&file, 1);
        let (task, stop, _sender) = start_timer(&state_dir, &count, "Mine1111");
        tick().await;
        assert!(!file.exists());
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
        stop.cancel();
        task.await.unwrap();
    }

    #[test]
    fn project_tmp_unlinks_old_and_dangling_links_without_touching_targets() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let tmp = root.path().join(".agent-work/tmp");
        fs::create_dir_all(&tmp).unwrap();
        fs::write(outside.path().join("keep"), "keep").unwrap();
        for target in [outside.path().to_path_buf(), outside.path().join("missing")] {
            let link = tmp.join("link");
            std::os::unix::fs::symlink(target, &link).unwrap();
            // A future sweep ages the link without changing its target's timestamps.
            let mut report = Report::default();
            clean_project_tmp_at(
                root.path(),
                SystemTime::now() + Duration::from_secs(86_400),
                &mut report,
            );
            assert!(fs::symlink_metadata(&link).is_err());
            assert_eq!(report.project_tmp_entries_deleted, 1);
            assert_eq!(report.bytes_freed, 0);
            assert_eq!(report.errors, 0);
            assert_eq!(
                fs::read_to_string(outside.path().join("keep")).unwrap(),
                "keep"
            );
        }
    }

    #[test]
    fn project_tmp_missing_paths_are_not_created() {
        let root = tempfile::tempdir().unwrap();
        let mut report = Report::default();
        clean_project_tmp(root.path(), &mut report);
        assert!(!root.path().join(".agent-work").exists());
        assert!(!report.changed());
        assert_eq!(report.errors, 0);
    }

    #[test]
    fn project_tmp_does_not_follow_links_at_any_level() {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim");
        fs::write(&victim, "keep").unwrap();
        age(&victim, 1);
        for level in [".agent-work", ".agent-work/tmp", ".agent-work/tmp/link"] {
            let root = tempfile::tempdir().unwrap();
            let link = root.path().join(level);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(outside.path(), &link).unwrap();
            // Link timestamps are not needed: even an old target must stay intact.
            let mut report = Report::default();
            clean_project_tmp(root.path(), &mut report);
            assert_eq!(fs::read_to_string(&victim).unwrap(), "keep");
            assert_eq!(report.errors, 0);
        }
    }

    #[test]
    fn sbx_07_clean_runs_the_pass_even_when_the_session_policy_is_zero() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let path = output_dir(&state_dir, "Other111", "dead", 0);
        dead_marker(&path);
        let report = clean(
            &state_dir,
            &Policy {
                session_hours: 0,
                archived_tool_bytes: 0,
            },
            None,
        );
        assert!(!path.exists());
        assert_eq!(report.scratch_abandoned, 1);
        assert!(summary(&report).contains("abandoned sandbox dir"));
    }

    #[test]
    fn a_zero_policy_removes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let path = session(
            &state_dir,
            "Old11111",
            &[json!({"type":"message","message":{"role":"user","text":"hi"}})],
        );
        age(&path, 365);
        let report = clean(
            &state_dir,
            &Policy {
                session_hours: 0,
                archived_tool_bytes: 0,
            },
            None,
        );
        assert_eq!(report.sessions_deleted, 0);
        assert!(path.is_file());
    }

    #[test]
    fn the_policy_reads_the_configuration() {
        let config = Config::default();
        let policy = Policy::from_config(&config);
        assert_eq!(policy.session_hours, 168);
        assert_eq!(policy.archived_tool_bytes, 32 * 1024);
    }

    #[test]
    fn cleanup_opens_a_changed_session_but_skips_an_unchanged_stamp() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        let path = session(
            &state_dir,
            "Stamp111",
            &[json!({"type":"message","message":{"role":"user","text":"hi"}})],
        );
        let policy = Policy {
            session_hours: 0,
            archived_tool_bytes: 4_096,
        };
        let before = JOURNAL_OPEN_COUNT.load(std::sync::atomic::Ordering::SeqCst);
        clean(&state_dir, &policy, None);
        assert_eq!(
            JOURNAL_OPEN_COUNT.load(std::sync::atomic::Ordering::SeqCst) - before,
            1
        );
        let before = JOURNAL_OPEN_COUNT.load(std::sync::atomic::Ordering::SeqCst);
        clean(&state_dir, &policy, None);
        assert_eq!(
            JOURNAL_OPEN_COUNT.load(std::sync::atomic::Ordering::SeqCst) - before,
            0,
            "an unchanged session is not reopened"
        );
        // A real append changes the session stamp and opens it again.
        let mut journal = crate::sessions::Session::open(&path).unwrap();
        journal
            .append(json!({"type":"message","message":{"role":"user","text":"next"}}))
            .unwrap();
        drop(journal);
        let before = JOURNAL_OPEN_COUNT.load(std::sync::atomic::Ordering::SeqCst);
        clean(&state_dir, &policy, None);
        assert_eq!(
            JOURNAL_OPEN_COUNT.load(std::sync::atomic::Ordering::SeqCst) - before,
            1,
            "a changed session is reopened"
        );
    }
}
