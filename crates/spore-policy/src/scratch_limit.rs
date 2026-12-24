//! Disk use of the private scratch of one session.
//!
//! A shell command can fill the disk of the host. Bubblewrap has no disk quota,
//! so the host measures the allocated size of the session directories during an
//! operation and stops the operation when the total passes a limit. The check is
//! periodic, so a fast writer can pass the limit between two checks. The setting
//! text states that delay.
use std::{
    collections::HashSet,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Smallest limit, in mebibytes. A lower value stops a shell from starting.
pub const MIN_MB: u64 = 64;
/// Largest limit, in mebibytes (16 TiB).
pub const MAX_MB: u64 = 16 * 1024 * 1024;
/// Time between two measurements during an operation.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(2);
/// Longest time that one measurement may take. A tree that is slower than this
/// is reported as it stands, and the next check measures again.
pub const MEASURE_BUDGET: Duration = Duration::from_secs(1);

/// The limit as the stored setting gives it. `0` means no limit.
pub fn from_setting(megabytes: u64) -> Option<u64> {
    (megabytes > 0).then_some(megabytes.saturating_mul(1024 * 1024))
}

/// Check a stored value before any command runs.
pub fn validate(megabytes: u64) -> Result<(), String> {
    if megabytes == 0 || (MIN_MB..=MAX_MB).contains(&megabytes) {
        Ok(())
    } else {
        Err(format!(
            "scratch limit must be 0 or {MIN_MB}..{MAX_MB} mebibytes"
        ))
    }
}

/// Allocated bytes of the trees below `roots`.
///
/// - Allocated blocks count, not the apparent length, so a sparse file counts
///   only the blocks that it uses.
/// - A file with several hard links counts once, found by device and inode.
/// - A symbolic link counts as the link, and nothing is followed.
/// - A file that a process deleted but still holds open is not counted. The
///   kernel keeps its blocks, and no path names them.
///
/// The walk stops at `budget` and sets the second value to `false`.
pub fn allocated_bytes(roots: &[PathBuf], budget: Duration) -> (u64, bool) {
    let started = Instant::now();
    let mut seen = HashSet::<(u64, u64)>::new();
    let mut total = 0u64;
    let mut pending: Vec<PathBuf> = roots.to_vec();
    let mut visited = 0usize;
    while let Some(path) = pending.pop() {
        visited += 1;
        // Read the clock only now and then, so a small tree pays no cost.
        if visited.is_multiple_of(256) && started.elapsed() > budget {
            return (total, false);
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            total = total.saturating_add(meta.blocks().saturating_mul(512));
            if let Ok(entries) = fs::read_dir(&path) {
                pending.extend(entries.filter_map(Result::ok).map(|entry| entry.path()));
            }
            continue;
        }
        if meta.nlink() > 1 && !seen.insert((meta.dev(), meta.ino())) {
            continue;
        }
        total = total.saturating_add(meta.blocks().saturating_mul(512));
    }
    (total, true)
}

/// What a watcher found when the limit was passed.
#[derive(Debug, PartialEq, Eq)]
pub struct Exceeded {
    pub limit_bytes: u64,
    pub used_bytes: u64,
}

impl Exceeded {
    /// The error text. It names the limit and the directory, never a file.
    pub fn message(&self, directory: &Path) -> String {
        format!(
            "session scratch passed its limit: {} used of {} allowed in {}. \
             The check runs every {} seconds, so a fast writer can pass the limit \
             before the command ends. Free the space or raise `sandbox_scratch_mb`.",
            human(self.used_bytes),
            human(self.limit_bytes),
            directory.display(),
            CHECK_INTERVAL.as_secs(),
        )
    }
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Measure once and compare with the limit.
pub fn check(roots: &[PathBuf], limit_bytes: u64) -> Option<Exceeded> {
    let (used, _complete) = allocated_bytes(roots, MEASURE_BUDGET);
    (used > limit_bytes).then_some(Exceeded {
        limit_bytes,
        used_bytes: used,
    })
}

/// Watch `roots` until `done` fires, and cancel `stop` when the limit is passed.
/// The watcher ends when `done` fires, so it never outlives its operation.
pub async fn watch(
    roots: Vec<PathBuf>,
    limit_bytes: u64,
    interval: Duration,
    done: tokio_util::sync::CancellationToken,
    stop: tokio_util::sync::CancellationToken,
    found: std::sync::Arc<std::sync::Mutex<Option<Exceeded>>>,
) {
    let mut timer = tokio::time::interval(interval);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    timer.tick().await;
    loop {
        tokio::select! {
            () = done.cancelled() => return,
            _ = timer.tick() => {}
        }
        let measured = {
            let roots = roots.clone();
            tokio::task::spawn_blocking(move || check(&roots, limit_bytes)).await
        };
        if let Ok(Some(exceeded)) = measured {
            if let Ok(mut slot) = found.lock() {
                *slot = Some(exceeded);
            }
            stop.cancel();
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn big_file(path: &Path, bytes: usize) {
        let mut file = fs::File::create(path).unwrap();
        file.write_all(&vec![1_u8; bytes]).unwrap();
        file.sync_all().unwrap();
    }

    #[test]
    fn a_normal_file_counts_by_its_allocated_blocks() {
        let root = tempfile::tempdir().unwrap();
        big_file(&root.path().join("a"), 1_000_000);
        let (used, complete) = allocated_bytes(&[root.path().into()], MEASURE_BUDGET);
        assert!(complete);
        assert!((1_000_000..1_100_000).contains(&used), "{used}");
    }

    #[test]
    fn a_sparse_file_counts_only_the_blocks_it_uses() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("sparse");
        let file = fs::File::create(&path).unwrap();
        file.set_len(1 << 30).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), 1 << 30);
        let (used, _) = allocated_bytes(&[root.path().into()], MEASURE_BUDGET);
        assert!(used < 1_000_000, "a 1 GiB hole counted {used} bytes");
    }

    #[test]
    fn two_hard_links_to_one_file_count_once() {
        let root = tempfile::tempdir().unwrap();
        big_file(&root.path().join("one"), 1_000_000);
        let (single, _) = allocated_bytes(&[root.path().into()], MEASURE_BUDGET);
        fs::hard_link(root.path().join("one"), root.path().join("two")).unwrap();
        fs::hard_link(root.path().join("one"), root.path().join("three")).unwrap();
        let (linked, _) = allocated_bytes(&[root.path().into()], MEASURE_BUDGET);
        assert_eq!(single, linked, "extra links add nothing");
    }

    #[test]
    fn a_symbolic_link_is_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        big_file(&outside.path().join("huge"), 5_000_000);
        std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
        let (used, _) = allocated_bytes(&[root.path().into()], MEASURE_BUDGET);
        assert!(used < 100_000, "the link target counted: {used}");
    }

    #[test]
    fn a_deleted_file_that_is_still_open_is_not_counted() {
        // This records a limit of the method. The kernel keeps the blocks of an
        // unlinked file that a process holds open, and no path names them.
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("gone");
        let mut file = fs::File::create(&path).unwrap();
        file.write_all(&vec![1_u8; 2_000_000]).unwrap();
        file.sync_all().unwrap();
        fs::remove_file(&path).unwrap();
        let (used, _) = allocated_bytes(&[root.path().into()], MEASURE_BUDGET);
        assert!(used < 100_000, "an unlinked file counted {used}");
        drop(file);
    }

    #[test]
    fn a_tree_with_many_small_files_ends_inside_the_budget() {
        let root = tempfile::tempdir().unwrap();
        for dir in 0..100 {
            let directory = root.path().join(format!("d{dir}"));
            fs::create_dir(&directory).unwrap();
            for file in 0..1000 {
                fs::write(directory.join(format!("f{file}")), b"x").unwrap();
            }
        }
        let started = Instant::now();
        let (used, complete) = allocated_bytes(&[root.path().into()], Duration::from_secs(10));
        assert!(complete, "100000 files fit in ten seconds");
        assert!(used > 0);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_zero_budget_stops_the_walk_and_says_it_is_partial() {
        let root = tempfile::tempdir().unwrap();
        for index in 0..1000 {
            fs::write(root.path().join(format!("f{index}")), b"x").unwrap();
        }
        let (_, complete) = allocated_bytes(&[root.path().into()], Duration::ZERO);
        assert!(!complete, "the walk reports that it stopped early");
    }

    #[test]
    fn the_setting_maps_zero_to_no_limit_and_rejects_bad_values() {
        assert_eq!(from_setting(0), None);
        assert_eq!(from_setting(10240), Some(10240 * 1024 * 1024));
        assert!(validate(0).is_ok() && validate(MIN_MB).is_ok() && validate(MAX_MB).is_ok());
        for bad in [1, MIN_MB - 1, MAX_MB + 1, u64::MAX] {
            let error = validate(bad).unwrap_err();
            assert!(error.contains("scratch limit"), "{error}");
        }
    }

    #[test]
    fn the_message_names_the_limit_the_directory_and_the_delay_but_no_file() {
        let exceeded = Exceeded {
            limit_bytes: 10 * 1024 * 1024 * 1024,
            used_bytes: 12 * 1024 * 1024 * 1024,
        };
        let text = exceeded.message(Path::new("/tmp/spore/sandbox_Abc12345"));
        assert!(
            text.contains("10.0 GiB") && text.contains("12.0 GiB"),
            "{text}"
        );
        assert!(text.contains("/tmp/spore/sandbox_Abc12345"), "{text}");
        assert!(text.contains("every 2 seconds"), "{text}");
        assert!(text.contains("sandbox_scratch_mb"), "{text}");
    }

    #[tokio::test]
    async fn the_watcher_stops_the_operation_when_the_limit_is_passed_and_ends_with_it() {
        let root = tempfile::tempdir().unwrap();
        let done = tokio_util::sync::CancellationToken::new();
        let stop = tokio_util::sync::CancellationToken::new();
        let found = std::sync::Arc::new(std::sync::Mutex::new(None));
        let task = tokio::spawn(watch(
            vec![root.path().to_path_buf()],
            1_000_000,
            Duration::from_millis(20),
            done.clone(),
            stop.clone(),
            found.clone(),
        ));
        // Below the limit: several checks pass and nothing stops.
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(!stop.is_cancelled());
        big_file(&root.path().join("big"), 3_000_000);
        tokio::time::timeout(Duration::from_secs(5), stop.cancelled())
            .await
            .expect("the limit was passed and the watcher stopped the operation");
        let report = found.lock().unwrap().take().expect("a report");
        assert!(report.used_bytes > report.limit_bytes);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_finished_operation_stops_its_watcher() {
        let root = tempfile::tempdir().unwrap();
        let done = tokio_util::sync::CancellationToken::new();
        let stop = tokio_util::sync::CancellationToken::new();
        let found = std::sync::Arc::new(std::sync::Mutex::new(None));
        let task = tokio::spawn(watch(
            vec![root.path().to_path_buf()],
            1_000_000,
            Duration::from_millis(20),
            done.clone(),
            stop.clone(),
            found,
        ));
        tokio::time::sleep(Duration::from_millis(60)).await;
        done.cancel();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the watcher ends with its operation")
            .unwrap();
        assert!(!stop.is_cancelled());
    }
}
