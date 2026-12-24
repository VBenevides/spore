//! Opt-in timing counters for one process, enabled by `SPORE_UI_TIMING=1`.
//!
//! The report holds numbers only: no path, command or file content enters it.

use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering::Relaxed},
};
use std::time::{Duration, Instant};

/// Start of the report line. The client uses it to find the line on stderr.
const REPORT_PREFIX: &str = "server timing:";

static LOOP_LONGEST_US: AtomicU64 = AtomicU64::new(0);
static SCANS: AtomicU64 = AtomicU64::new(0);
static SCAN_TOTAL_US: AtomicU64 = AtomicU64::new(0);
static SCAN_LONGEST_US: AtomicU64 = AtomicU64::new(0);
static CACHE_HITS: AtomicU64 = AtomicU64::new(0);

pub fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("SPORE_UI_TIMING").is_some_and(|value| value == "1"))
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// Measures how long an event loop needs to wait for events again after one
/// woke it.
pub struct LoopTimer {
    base: Instant,
    /// Microseconds after `base`, plus one. Zero means that no wake is pending.
    woke: AtomicU64,
}

impl Default for LoopTimer {
    fn default() -> Self {
        Self {
            base: Instant::now(),
            woke: AtomicU64::new(0),
        }
    }
}

impl LoopTimer {
    /// Call on every poll of the wait. The last call before the loop continues
    /// marks the wake.
    pub fn poll(&self) {
        if enabled() {
            self.mark();
        }
    }

    fn mark(&self) {
        self.woke
            .store(micros(self.base.elapsed()).saturating_add(1), Relaxed);
    }

    /// Call before the loop waits again.
    pub fn finish(&self) {
        let woke = self.woke.swap(0, Relaxed);
        if woke != 0 {
            let delay = micros(self.base.elapsed()).saturating_sub(woke - 1);
            LOOP_LONGEST_US.fetch_max(delay, Relaxed);
        }
    }
}

/// Records one scan when dropped.
pub struct ScanTimer(Option<Instant>);

pub fn scan_timer() -> ScanTimer {
    ScanTimer(enabled().then(Instant::now))
}

impl Drop for ScanTimer {
    fn drop(&mut self) {
        if let Some(started) = self.0 {
            let elapsed = micros(started.elapsed());
            SCANS.fetch_add(1, Relaxed);
            SCAN_TOTAL_US.fetch_add(elapsed, Relaxed);
            SCAN_LONGEST_US.fetch_max(elapsed, Relaxed);
        }
    }
}

pub(crate) fn cache_hit() {
    if enabled() {
        CACHE_HITS.fetch_add(1, Relaxed);
    }
}

/// The report line, or `None` when timing is off.
pub fn report() -> Option<String> {
    let millis = |value: &AtomicU64| value.load(Relaxed) as f64 / 1000.0;
    enabled().then(|| {
        format!(
            "{REPORT_PREFIX} loop_longest_ms={:.1} secret_scans={} secret_scan_total_ms={:.1} secret_scan_longest_ms={:.1} content_cache_hits={}",
            millis(&LOOP_LONGEST_US),
            SCANS.load(Relaxed),
            millis(&SCAN_TOTAL_US),
            millis(&SCAN_LONGEST_US),
            CACHE_HITS.load(Relaxed),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_blocked_time_is_kept() {
        let timer = LoopTimer::default();
        timer.mark();
        std::thread::sleep(Duration::from_millis(50));
        timer.finish();
        timer.mark();
        timer.finish();
        assert!(LOOP_LONGEST_US.load(Relaxed) >= 50_000);
    }
}
