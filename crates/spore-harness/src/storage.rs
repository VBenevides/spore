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
use serde::Serialize;
use serde_json::Value;
use std::{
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
    pub tools_pruned: usize,
    pub bytes_freed: u64,
    pub errors: usize,
}

impl Report {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    fn changed(&self) -> bool {
        self.sessions_deleted > 0 || self.shell_entries_deleted > 0 || self.tools_pruned > 0
    }
}

/// Delete idle sessions and their scratch directories, then prune archived tool
/// output text. `keep_session` is the session this process owns.
pub fn clean(state_dir: &Path, policy: &Policy, keep_session: Option<&str>) -> Report {
    let mut report = Report::default();
    crate::trash::purge(state_dir, keep_session, SystemTime::now(), &mut report);
    if policy.session_hours > 0 {
        let retention = Duration::from_secs(policy.session_hours.saturating_mul(3_600));
        let Some(age) = SystemTime::now().checked_sub(retention) else {
            return report;
        };
        delete_idle_sessions(state_dir, age, keep_session, &mut report);
        delete_shell_scratch(state_dir, age, &mut report);
    }
    if policy.archived_tool_bytes > 0 {
        let limit = usize::try_from(policy.archived_tool_bytes).unwrap_or(usize::MAX);
        prune_archived_tools(state_dir, limit, keep_session, &mut report);
    }
    report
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

fn prune_archived_tools(
    state_dir: &Path,
    limit: usize,
    keep_session: Option<&str>,
    report: &mut Report,
) {
    for candidate in crate::application::session_candidates(state_dir) {
        if Some(candidate.id.as_str()) == keep_session {
            continue;
        }
        let Ok(Some(mut journal)) = IdleJournal::open(&candidate.path) else {
            continue;
        };
        match journal.prune_archived_tools(limit) {
            Ok((pruned, saved)) => {
                report.tools_pruned += pruned;
                report.bytes_freed = report.bytes_freed.saturating_add(saved);
            }
            Err(_) => report.errors += 1,
        }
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

    #[test]
    fn sbx_04_e3_a_live_session_keeps_an_old_nested_sandbox_output_directory() {
        // The sandbox output directory of a session sits one level below the
        // session scratch root. `delete_shell_scratch` reads only the entries of
        // `shell/`, so a nested `spore-sandbox-output-*` of a session that still
        // has its journal is never visited, however old it is. This test
        // records that behavior. It does not claim it is wanted. SBX-07 changes
        // the cleanup and must then change this assertion.
        let root = tempfile::tempdir().unwrap();
        let state_dir = state_dir(root.path());
        session(
            &state_dir,
            "Live1111",
            &[json!({"type":"message","message":{"role":"user","text":"hi"}})],
        );
        let nested = state::shell_dir(&state_dir)
            .join("Live1111")
            .join("spore-sandbox-output-abc");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("big"), vec![0_u8; 4096]).unwrap();
        // A second, abandoned top-level directory shows what the cleanup removes.
        let abandoned = state::shell_dir(&state_dir).join("spore-output-old");
        fs::create_dir_all(&abandoned).unwrap();
        for path in [&nested, &abandoned] {
            let modified = SystemTime::now() - Duration::from_secs(30 * 86_400);
            let directory = fs::File::open(path).unwrap();
            directory
                .set_times(fs::FileTimes::new().set_modified(modified))
                .unwrap();
        }
        // The session is a keeper only when the caller names it, or when it is
        // recent. Name it so the journal stays.
        let report = clean(&state_dir, &old_policy(), Some("Live1111"));
        assert!(!abandoned.exists(), "a top-level spore- directory goes");
        // SBX-07 inverts this: a nested output directory that no live
        // environment owns must be removed once it is old enough.
        assert!(nested.join("big").is_file(), "the nested directory stays");
        assert_eq!(report.shell_entries_deleted, 1);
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
}
