use crate::{ExecutionError, ExecutionProfile, ReadRange, VerifiedEditEntry, direct::resolve_path};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

const MAX_EDIT_BYTES: usize = 1_048_576;
const MAX_BATCH_EDITS: usize = 64;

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
    #[cfg(unix)]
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
    if !metadata.is_file() || metadata.len() > MAX_EDIT_BYTES as u64 {
        return Err(denied("verified edit requires a bounded regular file"));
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
    let mut original = String::with_capacity(metadata.len().min(MAX_EDIT_BYTES as u64) as usize);
    std::io::Read::by_ref(&mut file)
        .take(MAX_EDIT_BYTES.saturating_add(1) as u64)
        .read_to_string(&mut original)?;
    if original.len() > MAX_EDIT_BYTES
        || format!("{:x}", Sha256::digest(original.as_bytes())) != expected
    {
        return Err(denied(&format!(
            "file version changed; reread {path:?} before editing"
        )));
    }
    Ok(VerifiedFile {
        file,
        _lock: lock,
        original,
        #[cfg(unix)]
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
        std::io::Read::by_ref(&mut self.file)
            .take(MAX_EDIT_BYTES.saturating_add(1) as u64)
            .read_to_string(&mut check)?;
        if check != self.original {
            return Err(denied("file changed during edit validation"));
        }
        Ok(())
    }

    /// Write the complete edited body once so a failure leaves the file untouched.
    fn commit(mut self, edited: &str) -> Result<(), ExecutionError> {
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(edited.as_bytes())?;
        self.file.set_len(edited.len() as u64)?;
        self.file.sync_all()?;
        self.file.unlock()?;
        Ok(())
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
    if old.len().saturating_add(new.len()) > MAX_EDIT_BYTES {
        return Err(denied("invalid verified edit or read range"));
    }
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
    if edited.len() > MAX_EDIT_BYTES {
        return Err(denied("edited file exceeds 1 MiB"));
    }
    verified.recheck()?;
    verified.commit(&edited)?;
    Ok(span)
}

fn check_batch_size(edits: &[VerifiedEditEntry]) -> Result<(), ExecutionError> {
    let count = edits.len();
    if count == 0 {
        return Err(denied("a verified edit batch requires at least one edit"));
    }
    if count > MAX_BATCH_EDITS {
        return Err(denied(&format!(
            "verified edit batch has {count} edits; the maximum is {MAX_BATCH_EDITS}"
        )));
    }
    let mut total = 0usize;
    for (index, edit) in edits.iter().enumerate() {
        if edit.old_text.is_empty() {
            return Err(denied(&format!(
                "edit {} of {count} has empty old_text; fill an empty file with a single verified edit",
                index + 1
            )));
        }
        total = total
            .saturating_add(edit.old_text.len())
            .saturating_add(edit.new_text.len());
    }
    if total > MAX_EDIT_BYTES {
        return Err(denied(&format!(
            "verified edit batch text is {total} bytes; total old and new text is limited to 1 MiB"
        )));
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
    if edited.len() > MAX_EDIT_BYTES {
        return Err(denied("edited file exceeds 1 MiB"));
    }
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
}
