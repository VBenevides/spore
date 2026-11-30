use std::time::{Duration, Instant};

pub fn format_elapsed(duration: Duration) -> String {
    let seconds = duration.as_secs();
    format!(
        "{:02}h {:02}m {:02}s",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[derive(Default)]
pub struct Activity {
    started: Option<Instant>,
    offset: Duration,
    finished: Option<Duration>,
}
impl Activity {
    pub fn start(&mut self, now: Instant) {
        self.started = Some(now);
        self.offset = Duration::ZERO;
        self.finished = None;
    }
    pub fn sample(&mut self, elapsed: Duration, now: Instant) {
        if self.started.is_none() || self.finished.is_some() {
            return;
        }
        self.offset = self.elapsed(now).max(elapsed);
        self.started = Some(now);
    }
    pub fn finish(&mut self, now: Instant) {
        if self.started.is_some() {
            self.finished = Some(self.elapsed(now));
        }
    }
    pub fn elapsed(&self, now: Instant) -> Duration {
        self.finished.unwrap_or_else(|| {
            self.started
                .map(|s| self.offset.saturating_add(now.saturating_duration_since(s)))
                .unwrap_or_default()
        })
    }
    pub fn started(&self) -> bool {
        self.started.is_some()
    }
}
