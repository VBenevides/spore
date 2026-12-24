use crate::{ExecutionError, ExecutionProfile, ReadRange, VerifiedEditEntry, direct::resolve_path};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

struct Unlock(fs::File);
impl Drop for Unlock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
fn denied(message: &str) -> ExecutionError {
    ExecutionError::Denied(message.into())
}
pub(crate) fn validate_path(profile: &ExecutionProfile, path: &str) -> Result<(), ExecutionError> {
    let candidate = if Path::new(path).is_absolute() {
        path.into()
    } else {
        profile.workspace.join(path)
    };
    for component in candidate.ancestors() {
        if fs::symlink_metadata(component)?.file_type().is_symlink() {
            return Err(denied("verified edits reject symlink paths"));
        }
    }
    Ok(())
}

struct VerifiedFile {
    file: fs::File,
    _lock: Unlock,
    original: String,
    resolved: std::path::PathBuf,
    #[cfg(unix)]
    identity: (u64, u64),
}

fn validate_version_and_range(
    expected: &str,
    start: usize,
    end: usize,
    ranges: &[ReadRange],
) -> Result<(), ExecutionError> {
    if expected.len() != 64
        || !expected
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || start == 0
        || start > end.saturating_add(1)
        || ranges
            .iter()
            .any(|range| range.start == 0 || range.start > range.end.saturating_add(1))
    {
        return Err(denied("invalid verified edit or read range"));
    }
    Ok(())
}

/// A match is authorized when it fits inside one range the model actually read.
fn authorized(first: usize, last: usize, ranges: &[ReadRange], start: usize, end: usize) -> bool {
    if ranges.is_empty() {
        first >= start && last <= end
    } else {
        ranges
            .iter()
            .any(|range| first >= range.start && last <= range.end)
    }
}

fn authorized_ranges(ranges: &[ReadRange], start: usize, end: usize) -> String {
    if ranges.is_empty() {
        return format!("Read-Range: {start}-{end}");
    }
    let mut text = if ranges.len() == 1 {
        "Read-Range: ".to_owned()
    } else {
        "Read-Ranges: ".to_owned()
    };
    text.push_str(
        &ranges
            .iter()
            .map(|range| format!("{}-{}", range.start, range.end))
            .collect::<Vec<_>>()
            .join(", "),
    );
    text
}

fn open_verified(
    profile: &ExecutionProfile,
    path: &str,
    expected: &str,
) -> Result<VerifiedFile, ExecutionError> {
    validate_path(profile, path)?;
    let resolved = resolve_path(profile, path, true)?;
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(&resolved)?;
    crate::direct::deny_opened(&file, profile, true)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(denied("verified edit requires a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o222 == 0 {
            return Err(denied("verified edit requires a writable file"));
        }
    }
    file.try_lock()
        .map_err(|_| denied("file is busy; reread before editing"))?;
    // Explicit unlock also releases a briefly inherited fork descriptor's lock.
    let lock = Unlock(file.try_clone()?);
    let mut original = String::new();
    file.read_to_string(&mut original)?;
    if spore_documents::looks_like_document(original.as_bytes(), path) {
        return Err(denied(
            "extracted documents do not authorize verified edits; use an explicitly authorized whole-file write",
        ));
    }
    if format!("{:x}", Sha256::digest(original.as_bytes())) != expected {
        return Err(denied(&format!(
            "file version changed; reread {path:?} before editing"
        )));
    }
    Ok(VerifiedFile {
        file,
        _lock: lock,
        original,
        resolved,
        #[cfg(unix)]
        identity: {
            use std::os::unix::fs::MetadataExt;
            (metadata.dev(), metadata.ino())
        },
    })
}

impl VerifiedFile {
    /// Refuse to write if the file was replaced or changed after the version check.
    fn recheck(&mut self) -> Result<(), ExecutionError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let current = fs::symlink_metadata(&self.resolved)?;
            if !current.is_file() || (current.dev(), current.ino()) != self.identity {
                return Err(denied("file identity changed; reread before editing"));
            }
        }
        self.file.seek(SeekFrom::Start(0))?;
        let mut check = String::with_capacity(self.original.len());
        self.file.read_to_string(&mut check)?;
        if check != self.original {
            return Err(denied("file changed during edit validation"));
        }
        Ok(())
    }

    /// Write the edited body in place. The original stays recoverable first: a private
    /// durable backup is written next to the file, and any failed write is rolled back and
    /// read back for verification. The backup is removed only after success or a verified
    /// rollback. If rollback fails, the backup path is reported and the backup is kept.
    fn commit(self, edited: &str) -> Result<(), ExecutionError> {
        self.commit_with(edited, |file, bytes| file.write_all(bytes))
    }

    fn commit_with(
        mut self,
        edited: &str,
        write: impl FnOnce(&mut fs::File, &[u8]) -> std::io::Result<()>,
    ) -> Result<(), ExecutionError> {
        let backup = self.write_backup();
        let result = (|| {
            self.file.seek(SeekFrom::Start(0))?;
            write(&mut self.file, edited.as_bytes())?;
            self.file.set_len(edited.len() as u64)?;
            self.file.sync_all()
        })();
        let outcome = match result {
            Ok(()) => Ok(()),
            Err(error) => match self.rollback() {
                Ok(()) => Err(ExecutionError::Failed(format!(
                    "edit failed and the original file was restored: {error}"
                ))),
                Err(rollback) => {
                    let kept = backup
                        .as_ref()
                        .map(|path| format!(" Recovery copy: {}", path.display()))
                        .unwrap_or_default();
                    // Keep the backup for manual recovery.
                    return Err(ExecutionError::Failed(format!(
                        "edit failed ({error}) and restoring the original failed ({rollback}).{kept}"
                    )));
                }
            },
        };
        if let Some(path) = backup {
            let _ = fs::remove_file(path);
        }
        let _ = self.file.unlock();
        outcome
    }

    /// Restore the original bytes and verify them by reading them back.
    fn rollback(&mut self) -> std::io::Result<()> {
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(self.original.as_bytes())?;
        self.file.set_len(self.original.len() as u64)?;
        self.file.sync_all()?;
        self.file.seek(SeekFrom::Start(0))?;
        let mut check = Vec::with_capacity(self.original.len());
        self.file.read_to_end(&mut check)?;
        if check != self.original.as_bytes() {
            return Err(std::io::Error::other("restored bytes differ"));
        }
        Ok(())
    }

    /// Durable private copy of the original for recovery after abrupt termination. A
    /// directory that refuses a new file leaves only the in-process rollback.
    fn write_backup(&self) -> Option<std::path::PathBuf> {
        let parent = self.resolved_parent()?;
        let name = self.resolved_name()?;
        let path = parent.join(format!(".{name}.spore-edit-backup"));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options.open(&path).ok()?;
        if file
            .write_all(self.original.as_bytes())
            .and_then(|()| file.sync_all())
            .is_err()
        {
            drop(file);
            let _ = fs::remove_file(&path);
            return None;
        }
        Some(path)
    }
    fn resolved_parent(&self) -> Option<&Path> {
        self.resolved.parent()
    }
    fn resolved_name(&self) -> Option<String> {
        Some(self.resolved.file_name()?.to_string_lossy().into_owned())
    }
}

/// One-based inclusive line span for a non-empty match at a byte index.
fn line_span(original: &str, index: usize, length: usize) -> (usize, usize) {
    debug_assert!(length > 0);
    let first = original[..index]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        + 1;
    let matched = &original[index..index + length];
    let newlines = matched.bytes().filter(|byte| *byte == b'\n').count();
    let last = first + newlines - usize::from(matched.ends_with('\n'));
    (first, last)
}

fn suggested_read_range(first: usize, last: usize) -> (usize, usize) {
    (first.saturating_sub(5).max(1), last.saturating_add(5))
}

/// Most lines the not-found hint shows.
const HINT_LINES: usize = 20;
/// Most characters of one line the hint compares or shows.
const HINT_WIDTH: usize = 200;
/// Most file lines the hint scans. This bounds the time on huge files.
const HINT_SCAN_LINES: usize = 200_000;
/// A line is "nearby" when this share (out of 1000) of its characters match.
const HINT_MIN_CLOSENESS: usize = 600;

fn clip(text: &str) -> String {
    let mut shown: String = text.chars().take(HINT_WIDTH).collect();
    if text.chars().nth(HINT_WIDTH).is_some() {
        shown.push('…');
    }
    shown
}

/// Share (out of 1000) of characters that two trimmed lines have in common at
/// their start and end. It costs O(width), so a large file stays cheap.
fn closeness(left: &str, right: &str) -> usize {
    let left: Vec<char> = left.trim().chars().take(HINT_WIDTH).collect();
    let right: Vec<char> = right.trim().chars().take(HINT_WIDTH).collect();
    let longest = left.len().max(right.len());
    if longest == 0 {
        return 0;
    }
    let prefix = left.iter().zip(&right).take_while(|(a, b)| a == b).count();
    let rest = left.len().min(right.len()) - prefix;
    let suffix = left
        .iter()
        .rev()
        .zip(right.iter().rev())
        .take(rest)
        .take_while(|(a, b)| a == b)
        .count();
    (prefix + suffix) * 1000 / longest
}

/// Describe the file text nearest to a failed `old_text`. The hint only reads
/// the file that the verified edit already opened. It shows lines inside the
/// authorized read range and never changes the file.
fn nearest_text_hint(
    original: &str,
    old: &str,
    path: &str,
    ranges: &[ReadRange],
    start: usize,
    end: usize,
) -> Option<String> {
    let wanted: Vec<&str> = old.lines().collect();
    let anchor = wanted.iter().position(|line| !line.trim().is_empty())?;
    let file: Vec<&str> = original.lines().take(HINT_SCAN_LINES).collect();
    let mut inside: Option<(usize, usize)> = None;
    let mut outside: Option<(usize, usize)> = None;
    for (index, line) in file.iter().enumerate() {
        let score = closeness(wanted[anchor], line);
        if score < HINT_MIN_CLOSENESS {
            continue;
        }
        let slot = if authorized(index + 1, index + 1, ranges, start, end) {
            &mut inside
        } else {
            &mut outside
        };
        if slot.is_none_or(|(best, _)| score > best) {
            *slot = Some((score, index));
        }
    }
    let Some((_, index)) = inside else {
        let (_, index) = outside?;
        let (from, to) = suggested_read_range(index + 1, index + 1);
        return Some(format!(
            "the nearest text is at line {}, outside the authorized read range ({}); read {from}-{to} of {path:?} and retry",
            index + 1,
            authorized_ranges(ranges, start, end)
        ));
    };
    let begin = index.saturating_sub(anchor);
    let shown_end = (begin + wanted.len().min(HINT_LINES)).min(file.len());
    let mut text = format!("nearest text in {path:?}:");
    for (number, line) in file.iter().enumerate().take(shown_end).skip(begin) {
        if !authorized(number + 1, number + 1, ranges, start, end) {
            break;
        }
        text.push_str(&format!("\n{:>6} | {}", number + 1, clip(line)));
    }
    let difference =
        wanted
            .iter()
            .enumerate()
            .find_map(|(offset, line)| match file.get(begin + offset) {
                Some(have) if have == line => None,
                other => Some((offset, other.copied())),
            });
    text.push('\n');
    match difference {
        Some((offset, Some(have))) => {
            let number = begin + offset + 1;
            if !authorized(number, number, ranges, start, end) {
                text.push_str(&format!(
                    "the first difference is at line {number}, outside the authorized read range"
                ));
            } else if have.trim() == wanted[offset].trim() {
                text.push_str(&format!(
                    "first difference at line {number}: only leading or trailing whitespace differs (old_text has {:?}, the file has {:?})",
                    clip(wanted[offset]),
                    clip(have)
                ));
            } else {
                text.push_str(&format!(
                    "first difference at line {number}: old_text has {:?} but the file has {:?}",
                    clip(wanted[offset]),
                    clip(have)
                ));
            }
        }
        Some((_, None)) => text.push_str(&format!(
            "the file ends at line {} but old_text continues",
            file.len()
        )),
        None => text.push_str(
            "every line of old_text matches; the line endings or the final newline differ",
        ),
    }
    Some(text)
}

fn not_found(hint: Option<String>, head: &str) -> ExecutionError {
    denied(&match hint {
        Some(hint) => format!("{head}\n{hint}"),
        None => head.to_owned(),
    })
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply(
    profile: &ExecutionProfile,
    path: &str,
    old: &str,
    new: &str,
    expected: &str,
    start: usize,
    end: usize,
    ranges: &[ReadRange],
) -> Result<(usize, usize), ExecutionError> {
    apply_with_preview(profile, path, old, new, expected, start, end, ranges).map(|(span, _)| span)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_with_preview(
    profile: &ExecutionProfile,
    path: &str,
    old: &str,
    new: &str,
    expected: &str,
    start: usize,
    end: usize,
    ranges: &[ReadRange],
) -> Result<((usize, usize), String), ExecutionError> {
    let prepared = prepare_single(profile, path, old, new, expected, start, end, ranges)?;
    let spans = prepared.spans.clone();
    let preview = prepared.commit()?;
    Ok((spans[0], preview))
}

/// Carry only complete, unchanged lines to the version produced by this edit.
/// New or joined boundary lines need a displayed preview or a fresh read.
fn carried_ranges(
    original: &str,
    edited: &str,
    replacements: &[(usize, usize, usize)],
    ranges: &[ReadRange],
    start: usize,
    end: usize,
) -> String {
    let mut delta = 0isize;
    let mut line_delta = 0isize;
    let changes = replacements
        .iter()
        .map(|&(from, to, len)| {
            let mapped = from.checked_add_signed(delta).expect("valid edit offset");
            let old_lines = original[from..to].bytes().filter(|b| *b == b'\n').count();
            let new_lines = edited[mapped..mapped + len]
                .bytes()
                .filter(|b| *b == b'\n')
                .count();
            delta += len as isize - (to - from) as isize;
            line_delta += new_lines as isize - old_lines as isize;
            (from, to, delta, line_delta)
        })
        .collect::<Vec<_>>();
    let mut carried = Vec::<(usize, usize)>::new();
    let mut from = 0;
    for (index, line) in original.split_inclusive('\n').enumerate() {
        let to = from + line.len();
        let number = index + 1;
        if authorized(number, number, ranges, start, end)
            && !changes.iter().any(|&(a, b, _, _)| a < to && b > from)
        {
            let (_, _, bytes, lines) = changes
                .iter()
                .rev()
                .find(|c| c.1 <= from)
                .copied()
                .unwrap_or((0, 0, 0, 0));
            let mapped = from.checked_add_signed(bytes).expect("valid edit offset");
            let mapped_end = to.checked_add_signed(bytes).expect("valid edit offset");
            if (mapped == 0 || edited.as_bytes()[mapped - 1] == b'\n')
                && (mapped_end == edited.len() || edited.as_bytes()[mapped_end - 1] == b'\n')
            {
                let number = number.checked_add_signed(lines).expect("valid edit line");
                if let Some(last) = carried.last_mut()
                    && number == last.1 + 1
                {
                    last.1 = number;
                } else {
                    carried.push((number, number));
                }
            }
        }
        from = to;
    }
    carried
        .into_iter()
        .map(|(a, b)| format!("\nCarried-Range: {a}-{b}"))
        .collect()
}

/// Validate and lock all files before the first write. A later write failure can
/// leave earlier files committed. Report those paths instead of claiming atomicity.
pub(crate) fn apply_files(
    profile: &ExecutionProfile,
    files: &[crate::Operation],
    cancelled: impl Fn() -> bool,
) -> Result<crate::ExecutionOutput, ExecutionError> {
    use crate::Operation;
    if files.is_empty() || files.len() > 16 {
        return Err(denied("files must contain between 1 and 16 entries"));
    }
    let mut count = 0;
    let mut paths = std::collections::HashSet::new();
    // Validate the operation kinds and aliases before acquiring any locks.
    for file in files {
        let (path, hunks) = match file {
            Operation::VerifiedEdit { path, .. } => (path, 1),
            Operation::VerifiedEditBatch { path, edits, .. } => (path, edits.len()),
            _ => return Err(denied("files accepts only verified edits")),
        };
        count += hunks;
        if count > 64 {
            return Err(denied("files exceeds 64 edit hunks"));
        }
        validate_path(profile, path)?;
        if !paths.insert(resolve_path(profile, path, true)?) {
            return Err(denied("files contains duplicate paths"));
        }
    }
    let mut prepared = Vec::new();
    for file in files {
        if cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        let (path, edit) = match file {
            Operation::VerifiedEdit {
                path,
                old_text,
                new_text,
                expected_sha256,
                read_start,
                read_end,
                read_ranges,
            } => (
                path,
                prepare_single(
                    profile,
                    path,
                    old_text,
                    new_text,
                    expected_sha256,
                    *read_start,
                    *read_end,
                    read_ranges,
                ),
            ),
            Operation::VerifiedEditBatch {
                path,
                edits,
                expected_sha256,
                read_start,
                read_end,
                read_ranges,
            } => (
                path,
                prepare_batch(
                    profile,
                    path,
                    edits,
                    expected_sha256,
                    *read_start,
                    *read_end,
                    read_ranges,
                ),
            ),
            _ => unreachable!("validated edit kinds"),
        };
        let edit =
            edit.map_err(|error| denied(&format!("Preflight failed for {path:?}: {error}")))?;
        prepared.push((path, edit));
    }
    // Catch changes during preflight before any write, then recheck each commit.
    for (path, edit) in &mut prepared {
        edit.verified
            .recheck()
            .map_err(|error| denied(&format!("Preflight failed for {path:?}: {error}")))?;
    }
    let mut stdout = String::new();
    for (index, (path, edit)) in prepared.into_iter().enumerate() {
        if cancelled() {
            return Ok(crate::ExecutionOutput {
                stdout: format!("Batch-Partial: true\n{stdout}"),
                stderr: format!(
                    "Batch cancelled before {path:?}. Earlier File entries were applied. Later entries were not attempted. Reread affected paths."
                ),
                exit_code: 130,
                truncated: false,
            });
        }
        match edit.commit() {
            Ok(preview) => stdout.push_str(&format!(
                "\nFile-Index: {index}\nFile: {}\n{preview}\n",
                serde_json::to_string(path).expect("path JSON")
            )),
            Err(error) => {
                return Ok(crate::ExecutionOutput {
                    stdout: format!("Batch-Partial: true\n{stdout}"),
                    stderr: format!(
                        "Batch stopped at {path:?}: {error}. Earlier File entries were applied. Later entries were not attempted. Reread affected paths before retrying."
                    ),
                    exit_code: 1,
                    truncated: false,
                });
            }
        }
    }
    Ok(crate::ExecutionOutput {
        stdout,
        stderr: String::new(),
        exit_code: 0,
        truncated: false,
    })
}

#[cfg(test)]
mod file_batch_tests {
    use super::*;
    use crate::Operation;
    use std::cell::Cell;

    #[test]
    fn interrupted_batches_report_the_committed_prefix() {
        for cancel in [true, false] {
            let root = tempfile::tempdir().unwrap();
            for name in ["a", "b"] {
                fs::write(root.path().join(name), "old\n").unwrap();
            }
            let profile = ExecutionProfile {
                workspace: root.path().into(),
                ..Default::default()
            };
            let files = ["a", "b"].map(|name| Operation::VerifiedEdit {
                path: name.into(),
                old_text: "old".into(),
                new_text: "new".into(),
                expected_sha256: format!("{:x}", Sha256::digest(b"old\n")),
                read_start: 1,
                read_end: 1,
                read_ranges: vec![],
            });
            let calls = Cell::new(0);
            let output = apply_files(&profile, &files, || {
                calls.set(calls.get() + 1);
                if calls.get() == 4 {
                    if cancel {
                        return true;
                    }
                    fs::write(root.path().join("b"), "external\n").unwrap();
                }
                false
            })
            .unwrap();
            assert_eq!(output.exit_code, if cancel { 130 } else { 1 });
            assert!(output.stdout.contains("Batch-Partial: true"));
            assert!(output.stdout.contains("File-Index: 0"));
            assert!(!output.stdout.contains("File-Index: 1"));
            assert_eq!(fs::read_to_string(root.path().join("a")).unwrap(), "new\n");
            assert_eq!(
                fs::read_to_string(root.path().join("b")).unwrap(),
                if cancel { "old\n" } else { "external\n" }
            );
        }
    }

    #[test]
    fn cancelled_preflight_writes_nothing() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("a"), "old\n").unwrap();
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        let operation = Operation::VerifiedEdit {
            path: "a".into(),
            old_text: "old".into(),
            new_text: "new".into(),
            expected_sha256: format!("{:x}", Sha256::digest(b"old\n")),
            read_start: 1,
            read_end: 1,
            read_ranges: vec![],
        };
        assert!(matches!(
            apply_files(&profile, &[operation], || true),
            Err(ExecutionError::Cancelled)
        ));
        assert_eq!(fs::read_to_string(root.path().join("a")).unwrap(), "old\n");
    }
}

struct PreparedEdit {
    verified: VerifiedFile,
    edited: String,
    spans: Vec<(usize, usize)>,
    preview: String,
}

impl PreparedEdit {
    fn commit(mut self) -> Result<String, ExecutionError> {
        self.verified.recheck()?;
        self.verified.commit(&self.edited)?;
        Ok(self.preview)
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_single(
    profile: &ExecutionProfile,
    path: &str,
    old: &str,
    new: &str,
    expected: &str,
    start: usize,
    end: usize,
    ranges: &[ReadRange],
) -> Result<PreparedEdit, ExecutionError> {
    validate_version_and_range(expected, start, end, ranges)?;
    let verified = open_verified(profile, path, expected)?;
    let original = &verified.original;
    let (index, match_end, span) = if old.is_empty() {
        if !original.is_empty() {
            return Err(denied("empty old_text requires an empty file"));
        }
        if start != 1 || end != 0 {
            return Err(denied("empty old_text requires a read range of 1-0"));
        }
        (0, 0, (1, 1))
    } else {
        let mut matches = original.match_indices(old);
        let (index, _) = matches.next().ok_or_else(|| {
            not_found(
                nearest_text_hint(original, old, path, ranges, start, end),
                "edit text was not found",
            )
        })?;
        if matches.next().is_some() {
            return Err(denied("edit match must occur exactly once"));
        }
        let (first, last) = line_span(original, index, old.len());
        if !authorized(first, last, ranges, start, end) {
            let (suggested_start, suggested_end) = suggested_read_range(first, last);
            return Err(denied(&format!(
                "edit is outside the last authorized read range ({}; match lines {first}-{last}); read {suggested_start}-{suggested_end} of {path:?} and retry",
                authorized_ranges(ranges, start, end)
            )));
        }
        (index, index + old.len(), (first, last))
    };
    let mut edited = String::with_capacity(original.len().saturating_add(new.len()));
    edited.push_str(&original[..index]);
    edited.push_str(new);
    edited.push_str(&original[match_end..]);
    let mut preview = changed_preview(&edited, &[(index, index + new.len())]);
    preview.push_str(&carried_ranges(
        original,
        &edited,
        &[(index, match_end, new.len())],
        ranges,
        start,
        end,
    ));
    Ok(PreparedEdit {
        verified,
        edited,
        spans: vec![span],
        preview,
    })
}

fn check_batch_size(edits: &[VerifiedEditEntry]) -> Result<(), ExecutionError> {
    let count = edits.len();
    if count == 0 {
        return Err(denied("a verified edit batch requires at least one edit"));
    }
    for (index, edit) in edits.iter().enumerate() {
        if edit.old_text.is_empty() {
            return Err(denied(&format!(
                "edit {} of {count} has empty old_text; fill an empty file with a single verified edit",
                index + 1
            )));
        }
    }
    Ok(())
}

/// Where one edit of a batch is looked up.
struct Located<'a> {
    original: &'a str,
    path: &'a str,
    number: usize,
    count: usize,
}

/// Find the single match of one edit. Returns the byte offset and the line span.
fn locate_edit(
    at: &Located<'_>,
    edit: &VerifiedEditEntry,
    ranges: &[ReadRange],
    start: usize,
    end: usize,
) -> Result<(usize, usize, usize), ExecutionError> {
    let Located {
        original,
        path,
        number,
        count,
    } = *at;
    let found = original
        .match_indices(edit.old_text.as_str())
        .collect::<Vec<_>>();
    match found.as_slice() {
        [] => Err(not_found(
            nearest_text_hint(original, &edit.old_text, path, ranges, start, end),
            &format!(
                "edit {number} of {count} old_text was not found in {path:?}; reread the file and retry"
            ),
        )),
        [(index, _)] => {
            let (first, last) = line_span(original, *index, edit.old_text.len());
            if !authorized(first, last, ranges, start, end) {
                let (suggested_start, suggested_end) = suggested_read_range(first, last);
                return Err(denied(&format!(
                    "edit {number} of {count} is outside the last authorized read range ({}; match lines {first}-{last}); read {suggested_start}-{suggested_end} of {path:?} and retry",
                    authorized_ranges(ranges, start, end)
                )));
            }
            Ok((*index, first, last))
        }
        _ => {
            let spans = found
                .iter()
                .map(|(index, _)| {
                    let (first, last) = line_span(original, *index, edit.old_text.len());
                    format!("{first}-{last}")
                })
                .collect::<Vec<_>>()
                .join(", ");
            Err(denied(&format!(
                "edit {number} of {count} old_text matches {} times in {path:?} (lines {spans}); include more surrounding context and retry",
                found.len()
            )))
        }
    }
}

/// Apply every exact match to a new body and write it once, or leave the file untouched.
#[cfg(test)]
pub(crate) fn apply_batch(
    profile: &ExecutionProfile,
    path: &str,
    edits: &[VerifiedEditEntry],
    expected: &str,
    start: usize,
    end: usize,
    ranges: &[ReadRange],
) -> Result<Vec<(usize, usize)>, ExecutionError> {
    apply_batch_with_preview(profile, path, edits, expected, start, end, ranges)
        .map(|(spans, _)| spans)
}

pub(crate) fn apply_batch_with_preview(
    profile: &ExecutionProfile,
    path: &str,
    edits: &[VerifiedEditEntry],
    expected: &str,
    start: usize,
    end: usize,
    ranges: &[ReadRange],
) -> Result<(Vec<(usize, usize)>, String), ExecutionError> {
    let prepared = prepare_batch(profile, path, edits, expected, start, end, ranges)?;
    let spans = prepared.spans.clone();
    Ok((spans, prepared.commit()?))
}

fn prepare_batch(
    profile: &ExecutionProfile,
    path: &str,
    edits: &[VerifiedEditEntry],
    expected: &str,
    start: usize,
    end: usize,
    ranges: &[ReadRange],
) -> Result<PreparedEdit, ExecutionError> {
    let count = edits.len();
    check_batch_size(edits)?;
    validate_version_and_range(expected, start, end, ranges)?;
    let verified = open_verified(profile, path, expected)?;
    let original = &verified.original;

    // (byte start, byte end, edit index, first line, last line)
    let mut matches = Vec::with_capacity(count);
    for (edit_index, edit) in edits.iter().enumerate() {
        let located = Located {
            original,
            path,
            number: edit_index + 1,
            count,
        };
        let (first_byte, first, last) = locate_edit(&located, edit, ranges, start, end)?;
        matches.push((
            first_byte,
            first_byte + edit.old_text.len(),
            edit_index,
            first,
            last,
        ));
    }
    matches.sort_by_key(|entry| entry.0);
    for pair in matches.windows(2) {
        let (left, right) = (&pair[0], &pair[1]);
        if right.0 < left.1 {
            return Err(denied(&format!(
                "edit {} of {count} overlaps edit {} of {count} (match lines {}-{} and {}-{}); merge the overlapping edits into one and retry",
                right.2 + 1,
                left.2 + 1,
                left.3,
                left.4,
                right.3,
                right.4
            )));
        }
    }

    let mut edited = String::with_capacity(original.len());
    let mut cursor = 0;
    let mut changed = Vec::with_capacity(count);
    for &(match_start, match_end, edit_index, _, _) in &matches {
        edited.push_str(&original[cursor..match_start]);
        let begin = edited.len();
        edited.push_str(&edits[edit_index].new_text);
        changed.push((begin, edited.len()));
        cursor = match_end;
    }
    edited.push_str(&original[cursor..]);
    let mut spans = matches
        .iter()
        .map(|entry| (entry.2, (entry.3, entry.4)))
        .collect::<Vec<_>>();
    spans.sort_by_key(|entry| entry.0);
    let spans = spans.into_iter().map(|entry| entry.1).collect::<Vec<_>>();
    let replacements = matches
        .iter()
        .map(|&(from, to, i, _, _)| (from, to, edits[i].new_text.len()))
        .collect::<Vec<_>>();
    let mut preview = changed_preview(&edited, &changed);
    preview.push_str(&carried_ranges(
        original,
        &edited,
        &replacements,
        ranges,
        start,
        end,
    ));
    Ok(PreparedEdit {
        verified,
        edited,
        spans,
        preview,
    })
}

// Includes headers, numbered lines, and the omission notice in the byte budget.
const PREVIEW_BYTES: usize = 12 * 1024;

/// Render only complete lines from post-edit byte regions. Deletions show the
/// surviving boundary line (or the last line at EOF), never a phantom EOF line.
fn changed_preview(edited: &str, changed: &[(usize, usize)]) -> String {
    let mut output = format!("Version: {:x}", Sha256::digest(edited.as_bytes()));
    if edited.is_empty() {
        output.push_str("\nChanged-Range: 1-0");
        return output;
    }
    let line_count = edited.lines().count();
    let mut ranges = Vec::<(usize, usize)>::new();
    for &(start, end) in changed {
        let (first, last) = if start == end {
            let line =
                (edited[..start].bytes().filter(|b| *b == b'\n').count() + 1).min(line_count);
            (line, line)
        } else {
            line_span(edited, start, end - start)
        };
        if let Some(previous) = ranges.last_mut()
            && first <= previous.1.saturating_add(1)
        {
            previous.1 = previous.1.max(last);
        } else {
            ranges.push((first, last));
        }
    }
    const OMITTED: &str = "\nPreview omitted: remaining changed lines exceed the byte limit.";
    let mut lines = edited.lines().enumerate();
    for (first, last) in ranges {
        let mut body = String::new();
        let mut visible_last = None;
        let mut omitted = false;
        for (index, line) in lines.by_ref() {
            let number = index + 1;
            if number < first {
                continue;
            }
            let header = format!("\nChanged-Range: {first}-{number}");
            // Check lengths before formatting potentially huge file lines.
            let prefix = format!("\n{number}: ");
            if output.len() + header.len() + body.len() + prefix.len() + line.len() + OMITTED.len()
                > PREVIEW_BYTES
            {
                omitted = true;
                break;
            }
            body.push_str(&prefix);
            body.push_str(line);
            visible_last = Some(number);
            if number == last {
                break;
            }
        }
        if let Some(last) = visible_last {
            output.push_str(&format!("\nChanged-Range: {first}-{last}"));
            output.push_str(&body);
        }
        if omitted {
            output.push_str(OMITTED);
            break;
        }
    }
    output
}

#[cfg(test)]
mod lock_tests {
    use super::*;

    #[test]
    fn previews_use_shifted_post_edit_lines_and_unicode() {
        let original = "head\nold\nmiddle\nremove\ntail\n";
        let (root, path, verified) = open_fixture(original);
        drop(verified);
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        // Reverse request order also verifies that preview regions are file ordered.
        let edits = vec![
            VerifiedEditEntry {
                old_text: "remove\n".into(),
                new_text: String::new(),
            },
            VerifiedEditEntry {
                old_text: "old".into(),
                new_text: "α\n🦀".into(),
            },
        ];
        let digest = format!("{:x}", Sha256::digest(original.as_bytes()));
        let (spans, preview) =
            apply_batch_with_preview(&profile, "file", &edits, &digest, 1, 5, &[]).unwrap();
        let edited = "head\nα\n🦀\nmiddle\ntail\n";
        assert_eq!(fs::read_to_string(path).unwrap(), edited);
        assert_eq!(spans, vec![(4, 4), (2, 2)]);
        assert_eq!(
            preview,
            format!(
                "Version: {:x}\nChanged-Range: 2-3\n2: α\n3: 🦀\nChanged-Range: 5-5\n5: tail\nCarried-Range: 1-1\nCarried-Range: 4-5",
                Sha256::digest(edited.as_bytes())
            )
        );
    }

    #[test]
    fn preview_deletion_at_eof_and_empty_result() {
        assert!(changed_preview("one\n", &[(4, 4)]).ends_with("Changed-Range: 1-1\n1: one"));
        assert!(changed_preview("", &[(0, 0)]).ends_with("Changed-Range: 1-0"));
        assert!(changed_preview("joined", &[(3, 3)]).ends_with("Changed-Range: 1-1\n1: joined"));
    }

    #[test]
    fn preview_budget_never_advertises_omitted_lines() {
        let edited = format!("visible\n{}\nlast", "🦀".repeat(PREVIEW_BYTES));
        let preview = changed_preview(&edited, &[(0, edited.len())]);
        assert!(preview.len() <= PREVIEW_BYTES);
        assert!(preview.contains("Changed-Range: 1-1\n1: visible"));
        assert!(!preview.contains("\n2:"));
        assert!(preview.contains("Preview omitted:"));
        let edited = "x\n".repeat(PREVIEW_BYTES);
        let preview = changed_preview(&edited, &[(0, edited.len())]);
        assert!(preview.len() <= PREVIEW_BYTES);
        assert!(preview.contains("Preview omitted:"));
    }

    #[test]
    fn single_preview_fills_an_empty_file() {
        let (root, path, verified) = open_fixture("");
        drop(verified);
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        let digest = format!("{:x}", Sha256::digest(b""));
        let (span, preview) =
            apply_with_preview(&profile, "file", "", "hello\n", &digest, 1, 0, &[]).unwrap();
        assert_eq!(span, (1, 1));
        assert_eq!(fs::read_to_string(path).unwrap(), "hello\n");
        assert!(preview.ends_with("Changed-Range: 1-1\n1: hello"));
    }
    #[test]
    fn explicit_unlock_releases_a_lock_with_an_inherited_descriptor() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        fs::write(&path, "fixture").unwrap();
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        file.try_lock().unwrap();
        let guard = Unlock(file.try_clone().unwrap());
        let inherited = file.try_clone().unwrap();
        let other = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        assert!(other.try_lock().is_err());
        drop(guard);
        other.try_lock().unwrap();
        other.unlock().unwrap();
        drop(inherited);
    }

    fn open_fixture(content: &str) -> (tempfile::TempDir, std::path::PathBuf, VerifiedFile) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        fs::write(&path, content).unwrap();
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        let digest = format!("{:x}", Sha256::digest(content.as_bytes()));
        let verified = open_verified(&profile, "file", &digest).unwrap();
        (root, path, verified)
    }

    #[test]
    fn edits_can_exceed_the_former_file_and_text_limits() {
        let (root, path, verified) = open_fixture("old");
        drop(verified);
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        let large = "x".repeat(16 * 1024 * 1024 + 1);
        let digest = format!("{:x}", Sha256::digest(b"old"));
        apply(&profile, "file", "old", &large, &digest, 1, 1, &[]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), large);
        let digest = format!("{:x}", Sha256::digest(large.as_bytes()));
        let mut verified = open_verified(&profile, "file", &digest).unwrap();
        verified.recheck().unwrap();
        let error = verified
            .commit_with("short", |file, bytes| {
                file.write_all(bytes)?;
                Err(std::io::Error::from_raw_os_error(libc::ENOSPC))
            })
            .unwrap_err();
        assert!(error.to_string().contains("original file was restored"));
        assert_eq!(fs::read_to_string(&path).unwrap(), large);
        assert!(!root.path().join(".file.spore-edit-backup").exists());
    }

    #[test]
    fn batches_can_exceed_the_former_count_and_text_limits() {
        let original = (0..65).map(|i| format!("line {i}\n")).collect::<String>();
        let (root, path, verified) = open_fixture(&original);
        drop(verified);
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        let edits = (0..65)
            .map(|i| VerifiedEditEntry {
                old_text: format!("line {i}\n"),
                new_text: "x".repeat(17 * 1024),
            })
            .collect::<Vec<_>>();
        let digest = format!("{:x}", Sha256::digest(original.as_bytes()));
        let spans = apply_batch(&profile, "file", &edits, &digest, 1, 65, &[]).unwrap();
        assert_eq!(spans.len(), 65);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "x".repeat(65 * 17 * 1024)
        );
        assert!(check_batch_size(&[]).is_err());
        assert!(
            check_batch_size(&[VerifiedEditEntry {
                old_text: String::new(),
                new_text: "new".into(),
            }])
            .is_err()
        );
    }

    #[test]
    fn a_short_write_restores_the_original_and_removes_the_backup() {
        let (root, path, verified) = open_fixture("old contents that are long\n");
        let error = verified
            .commit_with("new contents\n", |file, bytes| {
                file.write_all(&bytes[..4])?;
                Err(std::io::Error::from_raw_os_error(libc::ENOSPC))
            })
            .unwrap_err();
        assert!(error.to_string().contains("original file was restored"));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "old contents that are long\n"
        );
        assert!(!root.path().join(".file.spore-edit-backup").exists());
    }

    #[test]
    fn a_failed_restore_keeps_a_verified_recovery_copy() {
        let (root, path, mut verified) = open_fixture("original\n");
        // A read-only descriptor makes both the write and the rollback fail.
        verified.file = fs::File::open(&path).unwrap();
        let error = verified
            .commit_with("changed\n", |file, bytes| file.write_all(bytes))
            .unwrap_err();
        let text = error.to_string();
        assert!(text.contains("Recovery copy"), "{text}");
        let backup = root.path().join(".file.spore-edit-backup");
        assert_eq!(fs::read_to_string(backup).unwrap(), "original\n");
    }

    #[test]
    fn success_replaces_the_body_keeps_permissions_and_leaves_no_backup() {
        let (root, path, verified) = open_fixture("one\ntwo\nthree\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        }
        verified.commit("x\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "x\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o640
            );
        }
        assert!(!root.path().join(".file.spore-edit-backup").exists());
    }

    #[test]
    fn an_abrupt_stop_leaves_the_backup_with_the_original_bytes() {
        let (root, _path, verified) = open_fixture("keep me\n");
        let backup = verified.write_backup().unwrap();
        assert_eq!(fs::read_to_string(&backup).unwrap(), "keep me\n");
        assert_eq!(backup, root.path().join(".file.spore-edit-backup"));
        // A second edit never overwrites an unrecovered backup.
        assert!(verified.write_backup().is_none());
    }
}
