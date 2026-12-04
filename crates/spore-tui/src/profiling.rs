//! Local startup timing history. Records contain only times and fixed labels.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LIMIT: usize = 20;
const SERVER_STEPS: &[&str] = &[
    "Server configuration",
    "Initial state preparation",
    "Initial backend attempt and fallback",
    "State and guard preparation",
    "Model route selection",
    "Session open",
    "Execution environment",
    "Provider setup",
    "History load",
    "Tools and modules",
    "Workspace context",
    "Initial server snapshot",
];
pub const WARNING_AFTER: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Outcome {
    Ready,
    Failed,
    Cancelled,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    started_ms: u64,
    elapsed_ms: u64,
    warning_ms: Option<u64>,
    outcome: Outcome,
    launch_ms: Option<u64>,
    wait_ms: Option<u64>,
    server_steps: Vec<(String, u64)>,
}

fn millis(duration: Duration) -> u64 {
    duration.as_millis() as u64
}

fn seconds(ms: u64) -> String {
    format!("{:.3} s", ms as f64 / 1_000.0)
}

impl Profile {
    pub fn label(&self) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let age = millis(now).saturating_sub(self.started_ms) / 1000;
        let timestamp = match age {
            0..60 => format!("{age}s ago"),
            60..3600 => format!("{}m ago", age / 60),
            3600..86400 => format!("{}h ago", age / 3600),
            _ => format!("{}d ago", age / 86400),
        };
        let outcome = match (self.outcome, self.warning_ms) {
            (Outcome::Ready, Some(_)) => "Ready after warning",
            (Outcome::Ready, None) => "Ready",
            (Outcome::Failed, _) => "Failed",
            (Outcome::Cancelled, _) => "Cancelled",
        };
        format!("{timestamp} | {} | {outcome}", seconds(self.elapsed_ms))
    }

    pub fn details(&self) -> Vec<String> {
        let mut rows = vec![self.label()];
        if let Some(ms) = self.warning_ms {
            rows.push(format!("Warning at +{}", seconds(ms)));
        }
        if let Some(ms) = self.launch_ms {
            rows.push(format!("Client launch: {}", seconds(ms)));
        }
        if let Some(ms) = self.wait_ms {
            rows.push(format!("Client initialize wait: {}", seconds(ms)));
        }
        rows.push("Server steps (overlap client wait):".into());
        let slowest = self.server_steps.iter().max_by_key(|(_, ms)| *ms);
        for (name, ms) in &self.server_steps {
            if SERVER_STEPS.contains(&name.as_str()) {
                let marker = if slowest.is_some_and(|(step, _)| step == name) {
                    " *"
                } else {
                    ""
                };
                rows.push(format!("{name}: {}{marker}", seconds(*ms)));
            }
        }
        if self.server_steps.is_empty() {
            rows.push("No server timings received".into());
        }
        rows
    }
}

pub struct Startup {
    start: Instant,
    started_ms: u64,
    launch_ms: Option<u64>,
    requested: Option<Instant>,
    warning_ms: Option<u64>,
    finished: bool,
    directory: Option<PathBuf>,
}

impl Startup {
    pub fn new(start: Instant, directory: Option<PathBuf>) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Self {
            start,
            started_ms: millis(now.saturating_sub(start.elapsed())),
            launch_ms: None,
            requested: None,
            warning_ms: None,
            finished: false,
            directory,
        }
    }

    pub fn launched(&mut self) {
        self.launch_ms = Some(millis(self.start.elapsed()));
    }

    pub fn requested(&mut self) {
        self.requested = Some(Instant::now());
    }

    pub fn deadline(&self) -> Option<Instant> {
        (!self.finished && self.warning_ms.is_none()).then_some(self.start + WARNING_AFTER)
    }

    pub fn warn(&mut self, now: Instant) -> bool {
        if self.deadline().is_some_and(|deadline| now >= deadline) {
            self.warning_ms = Some(millis(now.duration_since(self.start)));
            return true;
        }
        false
    }

    pub fn finish(&mut self, outcome: Outcome, snapshot: &serde_json::Value) -> Option<Profile> {
        if std::mem::replace(&mut self.finished, true) {
            return None;
        }
        let server_steps = snapshot["startup_steps"]
            .as_array()
            .into_iter()
            .flatten()
            .take(SERVER_STEPS.len())
            .filter_map(|pair| {
                let name = pair[0].as_str()?;
                let ms = pair[1].as_u64()?;
                SERVER_STEPS.contains(&name).then(|| (name.into(), ms))
            })
            .collect();
        Some(Profile {
            started_ms: self.started_ms,
            elapsed_ms: millis(self.start.elapsed()),
            warning_ms: self.warning_ms,
            outcome,
            launch_ms: self.launch_ms,
            wait_ms: self.requested.map(|instant| millis(instant.elapsed())),
            server_steps,
        })
    }

    pub fn save_outcome(&mut self, outcome: Outcome) {
        if let Some(profile) = self.finish(outcome, &serde_json::Value::Null)
            && let Some(directory) = self.directory()
        {
            let _ = save(directory, &profile);
        }
    }

    pub fn directory(&self) -> Option<&Path> {
        self.directory.as_deref()
    }
}

impl Drop for Startup {
    fn drop(&mut self) {
        self.save_outcome(Outcome::Failed);
    }
}

fn records(directory: &Path) -> Vec<PathBuf> {
    let directory = directory.join("startup-profiles");
    if !fs::symlink_metadata(&directory).is_ok_and(|metadata| metadata.is_dir()) {
        return Vec::new();
    }
    let mut entries: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_name().to_string_lossy().starts_with("startup-")
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
        .map(|entry| entry.path())
        .collect();
    entries.sort_unstable_by(|a, b| b.cmp(a));
    entries
}

pub fn load(directory: &Path) -> Vec<Profile> {
    records(directory)
        .into_iter()
        .filter_map(|path| {
            let file = fs::File::open(path).ok()?;
            serde_json::from_reader(file.take(8192)).ok()
        })
        .take(LIMIT)
        .collect()
}

pub fn save(directory: &Path, profile: &Profile) -> io::Result<()> {
    let directory = directory.join("startup-profiles");
    fs::create_dir_all(&directory)?;
    if !fs::symlink_metadata(&directory)?.is_dir() {
        return Err(io::Error::other("invalid startup profile directory"));
    }
    let mut file = tempfile::Builder::new()
        .prefix(".profile-")
        .tempfile_in(&directory)?;
    serde_json::to_writer(&mut file, profile)?;
    file.flush()?;
    let suffix = file.path().file_name().expect("temporary file name");
    let target = directory.join(format!(
        "startup-{:020}-{}",
        profile.started_ms,
        suffix.to_string_lossy()
    ));
    file.persist_noclobber(target)?;
    if let Some(parent) = directory.parent() {
        for old in records(parent).into_iter().skip(LIMIT) {
            let _ = fs::remove_file(old);
        }
    }
    Ok(())
}
