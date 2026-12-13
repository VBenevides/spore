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
    validate_version_and_range(expected, start, end, ranges)?;
    let mut verified = open_verified(profile, path, expected)?;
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
        let (index, _) = matches
            .next()
            .ok_or_else(|| denied("edit text was not found"))?;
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
    verified.recheck()?;
    verified.commit(&edited)?;
    Ok(span)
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
        [] => Err(denied(&format!(
            "edit {number} of {count} old_text was not found in {path:?}; reread the file and retry"
        ))),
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
pub(crate) fn apply_batch(
    profile: &ExecutionProfile,
    path: &str,
    edits: &[VerifiedEditEntry],
    expected: &str,
    start: usize,
    end: usize,
    ranges: &[ReadRange],
) -> Result<Vec<(usize, usize)>, ExecutionError> {
    let count = edits.len();
    check_batch_size(edits)?;
    validate_version_and_range(expected, start, end, ranges)?;
    let mut verified = open_verified(profile, path, expected)?;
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
    for &(match_start, match_end, edit_index, _, _) in &matches {
        edited.push_str(&original[cursor..match_start]);
        edited.push_str(&edits[edit_index].new_text);
        cursor = match_end;
    }
    edited.push_str(&original[cursor..]);
    let mut spans = matches
        .iter()
        .map(|entry| (entry.2, (entry.3, entry.4)))
        .collect::<Vec<_>>();
    spans.sort_by_key(|entry| entry.0);
    let spans = spans.into_iter().map(|entry| entry.1).collect::<Vec<_>>();
    verified.recheck()?;
    verified.commit(&edited)?;
    Ok(spans)
}

#[cfg(test)]
mod lock_tests {
    use super::*;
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
