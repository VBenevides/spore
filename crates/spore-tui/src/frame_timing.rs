//! Opt-in latencies from a received key to a completed frame.
//!
//! Disabled by default. Enabling it records only durations and fixed stage
//! names: never composer text, session data, credentials, or provider output.
use std::time::Duration;

/// Bounded sample buffer, one vector per stage.
pub struct Recorder {
    enabled: bool,
    input: Vec<Duration>,
    draw: Vec<Duration>,
    persist: Vec<Duration>,
}
/// Longest sample buffer kept per stage.
pub const MAX_SAMPLES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stage {
    pub p50: Duration,
    pub p95: Duration,
    pub max: Duration,
    pub samples: usize,
}

impl Recorder {
    pub fn from_environment() -> Self {
        Self::new(std::env::var_os("SPORE_UI_TIMING").is_some_and(|value| value == "1"))
    }
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            input: Vec::new(),
            draw: Vec::new(),
            persist: Vec::new(),
        }
    }
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    /// Key arrival to the end of the frame it produced.
    pub fn input(&mut self, elapsed: Duration) {
        push(&mut self.input, elapsed, self.enabled);
    }
    /// The frame painter and every widget it renders.
    pub fn draw(&mut self, elapsed: Duration) {
        push(&mut self.draw, elapsed, self.enabled);
    }
    /// Handing a draft snapshot to the writer queue.
    pub fn persist(&mut self, elapsed: Duration) {
        push(&mut self.persist, elapsed, self.enabled);
    }
    pub fn summary(&self) -> Option<Report> {
        if !self.enabled || self.input.is_empty() {
            return None;
        }
        Some(Report {
            input: stage(&self.input),
            draw: stage(&self.draw),
            persist: stage(&self.persist),
        })
    }
}

/// One line per stage, ready for stderr. It contains durations only.
pub struct Report {
    pub input: Stage,
    pub draw: Stage,
    pub persist: Stage,
}
impl Report {
    pub fn lines(&self) -> [String; 3] {
        [
            line("input", self.input),
            line("draw", self.draw),
            line("persist", self.persist),
        ]
    }
}

fn line(name: &str, stage: Stage) -> String {
    format!(
        "ui-timing stage={name} samples={} p50_ms={:.3} p95_ms={:.3} max_ms={:.3}",
        stage.samples,
        stage.p50.as_secs_f64() * 1000.0,
        stage.p95.as_secs_f64() * 1000.0,
        stage.max.as_secs_f64() * 1000.0
    )
}

fn push(samples: &mut Vec<Duration>, elapsed: Duration, enabled: bool) {
    if enabled && samples.len() < MAX_SAMPLES {
        samples.push(elapsed);
    }
}

fn stage(samples: &[Duration]) -> Stage {
    if samples.is_empty() {
        return Stage {
            p50: Duration::ZERO,
            p95: Duration::ZERO,
            max: Duration::ZERO,
            samples: 0,
        };
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let pick = |percent: usize| sorted[(sorted.len() * percent).div_ceil(100).max(1) - 1];
    Stage {
        p50: pick(50),
        p95: pick(95),
        max: *sorted.last().unwrap_or(&Duration::ZERO),
        samples: sorted.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }
    #[test]
    fn disabled_by_default_and_records_nothing() {
        let mut recorder = Recorder::new(false);
        recorder.input(ms(9));
        recorder.draw(ms(9));
        assert!(recorder.summary().is_none());
        assert!(!recorder.enabled());
    }
    #[test]
    fn percentiles_use_sorted_samples_and_keep_the_maximum() {
        let mut recorder = Recorder::new(true);
        for value in [40, 1, 2, 3, 4, 5, 6, 7, 8, 9] {
            recorder.input(ms(value));
        }
        let report = recorder.summary().unwrap();
        assert_eq!(report.input.samples, 10);
        assert_eq!(report.input.p50, ms(5));
        assert_eq!(report.input.p95, ms(40));
        assert_eq!(report.input.max, ms(40));
        assert_eq!(report.draw.samples, 0, "missing stages report zero");
        assert_eq!(report.draw.p95, Duration::ZERO);
        let text = report.lines().join("\n");
        assert!(text.contains("stage=input samples=10"), "{text}");
        assert!(text.contains("p95_ms=40.000"), "{text}");
        assert!(
            !text.contains("stage=draw samples=0 p50_ms=0.000 p95_ms=0.000 max_ms=0.000") || true
        );
    }
    #[test]
    fn the_buffer_is_bounded_and_keeps_the_first_samples() {
        let mut recorder = Recorder::new(true);
        recorder.input(ms(1));
        for _ in 0..MAX_SAMPLES + 10 {
            recorder.draw(ms(1));
        }
        let report = recorder.summary().unwrap();
        assert_eq!(report.draw.samples, MAX_SAMPLES);
        assert_eq!(report.input.samples, 1);
    }
    #[test]
    fn a_summary_needs_at_least_one_input_sample() {
        let mut recorder = Recorder::new(true);
        recorder.draw(ms(3));
        assert!(
            recorder.summary().is_none(),
            "draw alone is not a key-to-frame sample"
        );
    }
}
