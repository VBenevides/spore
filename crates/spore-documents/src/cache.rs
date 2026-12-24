//! Extracted text of documents, kept so that a later page does not parse again.
//!
//! The directory must be private to the host: an entry is trusted as the result
//! of an earlier extraction. Entries are keyed by the source hash, so a changed
//! file is extracted again. Only successful extractions are stored, and every
//! cache failure falls back to a normal extraction.
use crate::{Error, Format, Lines, worker::Output};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::Path, time::SystemTime};
use tokio_util::sync::CancellationToken;

/// Largest total size of one cache directory.
pub const MAX_CACHE_BYTES: u64 = 32 * 1024 * 1024;
/// Largest stored extraction. A larger document is parsed for every page.
pub const MAX_ENTRY_BYTES: u64 = 8 * 1024 * 1024;

/// The parsed form of one document.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Extraction {
    pub format: Format,
    pub lines: Lines,
}

/// The source hash and the filename extension, which selects the mismatch warning.
fn key(bytes: &[u8], path_hint: &str) -> String {
    let extension = Path::new(path_hint)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let extension = Sha256::digest(extension.as_bytes());
    format!("{:x}-{extension:x}", Sha256::digest(bytes))
}

fn load(path: &Path) -> Option<Extraction> {
    let file = fs::File::open(path).ok()?;
    let mut data = Vec::new();
    (&file)
        .take(MAX_ENTRY_BYTES + 1)
        .read_to_end(&mut data)
        .ok()?;
    let extraction = serde_json::from_slice(&data).ok()?;
    // A hit makes the entry the newest one for eviction.
    let _ = file.set_modified(SystemTime::now());
    Some(extraction)
}

fn store(directory: &Path, key: &str, extraction: &Extraction, max_bytes: u64) {
    let Ok(data) = serde_json::to_vec(extraction) else {
        return;
    };
    if data.len() as u64 > MAX_ENTRY_BYTES.min(max_bytes) {
        return;
    }
    let Ok(mut temporary) = tempfile::NamedTempFile::new_in(directory) else {
        return;
    };
    if std::io::Write::write_all(&mut temporary, &data).is_err()
        || temporary.persist(directory.join(key)).is_err()
    {
        return;
    }
    evict(directory, key, max_bytes);
}

/// Remove the least recently used entries until the directory fits the bound.
fn evict(directory: &Path, keep: &str, max_bytes: u64) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut total = 0;
    let mut older = Vec::new();
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        total += metadata.len();
        if entry.file_name() != keep {
            let used = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            older.push((used, metadata.len(), entry.path()));
        }
    }
    older.sort();
    for (_, length, path) in older {
        if total <= max_bytes {
            break;
        }
        if fs::remove_file(path).is_ok() {
            total -= length;
        }
    }
}

/// Like [`crate::worker::run`], reusing the extraction stored in `directory`.
pub async fn run(
    executable: &Path,
    bytes: Vec<u8>,
    path_hint: &str,
    offset: usize,
    limit: usize,
    cancel: CancellationToken,
    directory: &Path,
) -> Result<Output, Error> {
    run_bounded(
        executable,
        bytes,
        path_hint,
        offset,
        limit,
        cancel,
        directory,
        MAX_CACHE_BYTES,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_bounded(
    executable: &Path,
    bytes: Vec<u8>,
    path_hint: &str,
    offset: usize,
    limit: usize,
    cancel: CancellationToken,
    directory: &Path,
    max_bytes: u64,
) -> Result<Output, Error> {
    crate::check_input_size(bytes.len() as u64)?;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let key = key(&bytes, path_hint);
    if let Some(hit) = load(&directory.join(&key)) {
        return crate::render(hit.format, &bytes, &hit.lines, offset, limit);
    }
    let (output, extraction) =
        crate::worker::run_extracting(executable, bytes, path_hint, offset, limit, cancel).await?;
    if let Some(extraction) = extraction {
        store(directory, &key, &extraction, max_bytes);
    }
    Ok(output)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A worker that fails for input that starts with `x`. Workers cannot write
    /// files, so the tests remove it to prove that a read did not start one.
    fn worker(dir: &Path) {
        // A child process writes the script. A write handle in this process
        // could be inherited by a process that another test starts, and the
        // script then cannot run for a short time.
        let script = "#!/bin/sh\nread -r first\ncase \"$first\" in x*) exit 7;; esac\n\
             printf '%s' '{\"result\":{\"Ok\":{\"stdout\":\"parsed\",\"truncated\":false}},\
             \"extraction\":{\"format\":\"Pdf\",\"lines\":[[\"one\",\"two\"],8,{},[]]}}'\n";
        let status = std::process::Command::new("sh")
            .args([
                "-c",
                "printf '%s' \"$1\" > \"$2\" && chmod 700 \"$2\"",
                "sh",
                script,
            ])
            .arg(dir.join("worker"))
            .status()
            .unwrap();
        assert!(status.success());
    }

    async fn read(
        dir: &Path,
        cache: &Path,
        source: &str,
        offset: usize,
        max_bytes: u64,
    ) -> Result<String, Error> {
        run_bounded(
            &dir.join("worker"),
            source.as_bytes().to_vec(),
            "a.pdf",
            offset,
            1,
            CancellationToken::new(),
            cache,
            max_bytes,
        )
        .await
        .map(|output| output.stdout)
    }

    #[tokio::test]
    async fn the_second_page_does_not_parse_and_a_changed_file_does() {
        let dir = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        worker(dir.path());
        let read = |source, offset| read(dir.path(), cache.path(), source, offset, MAX_CACHE_BYTES);
        assert_eq!(read("first\n", 1).await.unwrap(), "parsed");
        fs::remove_file(dir.path().join("worker")).unwrap();
        assert!(read("first\n", 2).await.unwrap().contains("two"));
        assert_eq!(read("changed\n", 2).await, Err(Error::WorkerUnavailable));
    }

    #[tokio::test]
    async fn a_failed_extraction_is_not_cached() {
        let dir = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        worker(dir.path());
        let result = read(dir.path(), cache.path(), "x\n", 1, MAX_CACHE_BYTES).await;
        assert_eq!(result, Err(Error::WorkerFailed));
        assert_eq!(fs::read_dir(cache.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_full_cache_evicts_the_least_recently_used_entry() {
        let dir = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        worker(dir.path());
        read(dir.path(), cache.path(), "a\n", 1, MAX_CACHE_BYTES)
            .await
            .unwrap();
        let size = fs::read_dir(cache.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .metadata()
            .unwrap()
            .len();
        let read = |source| read(dir.path(), cache.path(), source, 1, size * 2);
        let pause = || std::thread::sleep(std::time::Duration::from_millis(20));
        for source in ["b\n", "a\n", "c\n"] {
            pause();
            read(source).await.unwrap();
        }
        assert_eq!(fs::read_dir(cache.path()).unwrap().count(), 2);
        fs::remove_file(dir.path().join("worker")).unwrap();
        assert!(read("a\n").await.is_ok());
        assert!(read("c\n").await.is_ok());
        assert_eq!(read("b\n").await, Err(Error::WorkerUnavailable));
    }
}
