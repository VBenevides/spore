//! Bounded, durable goal control. A goal stops before it can loop, and success needs durable output.
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub const GOAL_VERSION: u32 = 1;
pub const MAX_TOKENS: u64 = 50_000_000;
pub const MAX_RETRIES: u32 = 3;
pub const MAX_OBJECTIVE_CHARS: usize = 2_000;
pub const MAX_OUTPUTS: usize = 32;
pub const MAX_OUTPUT_CHARS: usize = 512;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    Paused,
    Completed,
    Stopped,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "SavedBudget")]
pub struct Budget {
    pub max_tokens: u64,
    pub max_retries: u32,
}

// Read existing goal files without enforcing their removed time/turn limits.
// Only the old default token budget is upgraded; custom limits are preserved.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedBudget {
    #[serde(default)]
    max_turns: Option<u32>,
    #[serde(default)]
    max_seconds: Option<u64>,
    max_tokens: u64,
    max_retries: u32,
}
impl From<SavedBudget> for Budget {
    fn from(saved: SavedBudget) -> Self {
        let legacy = saved.max_turns.is_some() || saved.max_seconds.is_some();
        Self {
            max_tokens: if legacy && saved.max_tokens == 2_000_000 {
                MAX_TOKENS
            } else {
                saved.max_tokens
            },
            max_retries: saved.max_retries,
        }
    }
}
impl Default for Budget {
    fn default() -> Self {
        Self {
            max_tokens: MAX_TOKENS,
            max_retries: 1,
        }
    }
}
impl Budget {
    fn validate(&self) -> io::Result<()> {
        if self.max_tokens == 0 || self.max_tokens > MAX_TOKENS || self.max_retries > MAX_RETRIES {
            return Err(invalid("goal budget is outside the allowed bounds"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Goal {
    pub id: String,
    pub objective: String,
    pub status: Status,
    pub budget: Budget,
    pub turns: u32,
    pub tokens: u64,
    pub retries: u32,
    pub started_at: u64,
    pub task_digest: Option<String>,
    /// Durable outputs that prove the result. Completion needs at least one.
    pub outputs: Vec<String>,
    pub stop_reason: Option<String>,
    /// Set when an uncertain mutation stops the goal. The goal then refuses to resume.
    pub resume_forbidden: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u32,
    goal: Option<Goal>,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn private_directory(path: &Path) -> io::Result<()> {
    if !path.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(path)?;
        }
        #[cfg(not(unix))]
        fs::create_dir_all(path)?;
    }
    Ok(())
}

/// One durable goal per state directory. Writes are atomic and owner-only.
pub struct Goals {
    path: PathBuf,
}
impl Goals {
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            path: state_dir.join("goal.json"),
        }
    }
    /// One durable goal per session. The session identity is part of the path,
    /// so another session cannot read, pause, or complete this goal.
    pub fn for_session(state_dir: PathBuf, session: &str) -> io::Result<Self> {
        if session.is_empty()
            || session.len() > 128
            || !session.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
            })
        {
            return Err(invalid("goal session identity is invalid"));
        }
        Ok(Self {
            path: state_dir.join("goals").join(format!("{session}.json")),
        })
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    fn read(&self) -> io::Result<Saved> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let file = match options.open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Saved {
                    version: GOAL_VERSION,
                    goal: None,
                });
            }
            Err(error) => return Err(error),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if file.metadata()?.permissions().mode() & 0o077 != 0 {
                return Err(invalid("goal file must be owner-only"));
            }
        }
        if file.metadata()?.len() > 262_144 {
            return Err(invalid("goal file is too large"));
        }
        let mut bytes = Vec::new();
        file.take(262_145).read_to_end(&mut bytes)?;
        let saved: Saved = serde_json::from_slice(&bytes)
            .map_err(|_| invalid("goal file has an invalid schema"))?;
        if saved.version != GOAL_VERSION {
            return Err(invalid("goal file version is not supported"));
        }
        Ok(saved)
    }
    fn write(&self, saved: &Saved) -> io::Result<()> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| invalid("goal path needs a parent"))?;
        private_directory(parent)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary.write_all(
            &serde_json::to_vec(saved).map_err(|_| invalid("goal serialization failed"))?,
        )?;
        temporary.as_file().sync_all()?;
        temporary.persist(&self.path).map_err(|error| error.error)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    }
    pub fn load(&self) -> io::Result<Option<Goal>> {
        Ok(self.read()?.goal)
    }
    /// Start one goal. An active or paused goal must be stopped before a new one starts.
    pub fn start(
        &self,
        objective: &str,
        budget: Budget,
        task_digest: Option<String>,
    ) -> io::Result<Goal> {
        let objective = objective.trim();
        if objective.is_empty()
            || objective.chars().count() > MAX_OBJECTIVE_CHARS
            || objective.chars().all(char::is_control)
        {
            return Err(invalid("goal objective must contain 1 to 2000 characters"));
        }
        budget.validate()?;
        let mut saved = self.read()?;
        if saved
            .goal
            .as_ref()
            .is_some_and(|goal| matches!(goal.status, Status::Active | Status::Paused))
        {
            return Err(invalid(
                "a goal is already open; stop it before starting another",
            ));
        }
        let goal = Goal {
            id: format!("goal-{:016x}", rand::random::<u64>()),
            objective: objective.into(),
            status: Status::Active,
            budget,
            turns: 0,
            tokens: 0,
            retries: 0,
            started_at: now(),
            task_digest,
            outputs: Vec::new(),
            stop_reason: None,
            resume_forbidden: false,
        };
        saved.goal = Some(goal.clone());
        self.write(&saved)?;
        Ok(goal)
    }
    fn update(&self, change: impl FnOnce(&mut Goal) -> io::Result<()>) -> io::Result<Goal> {
        let mut saved = self.read()?;
        let goal = saved
            .goal
            .as_mut()
            .ok_or_else(|| invalid("no goal is recorded"))?;
        change(goal)?;
        let goal = goal.clone();
        self.write(&saved)?;
        Ok(goal)
    }
    /// Record one completed turn and enforce every bound before the next turn starts.
    pub fn record_turn(&self, tokens: u64) -> io::Result<Goal> {
        self.update(|goal| {
            if goal.status != Status::Active {
                return Err(invalid("goal is not active"));
            }
            goal.turns = goal.turns.saturating_add(1);
            goal.tokens = goal.tokens.saturating_add(tokens);
            let reason = if goal.tokens >= goal.budget.max_tokens {
                Some("token budget exhausted")
            } else {
                None
            };
            if let Some(reason) = reason {
                goal.status = Status::Stopped;
                goal.stop_reason = Some(reason.into());
            }
            Ok(())
        })
    }
    /// Complete a goal only with durable outputs. Duplicate completion is refused.
    pub fn complete(&self, outputs: &[String]) -> io::Result<Goal> {
        self.update(|goal| {
            if goal.status != Status::Active {
                return Err(invalid("goal is not active"));
            }
            if outputs.is_empty() || outputs.len() > MAX_OUTPUTS {
                return Err(invalid("goal completion needs 1 to 32 durable outputs"));
            }
            for output in outputs {
                if output.trim().is_empty()
                    || output.len() > MAX_OUTPUT_CHARS
                    || output.contains(['\r', '\n'])
                {
                    return Err(invalid("goal output is invalid"));
                }
            }
            goal.outputs = outputs.to_vec();
            goal.status = Status::Completed;
            goal.stop_reason = None;
            Ok(())
        })
    }
    pub fn pause(&self) -> io::Result<Goal> {
        self.update(|goal| {
            if goal.status != Status::Active {
                return Err(invalid("goal is not active"));
            }
            goal.status = Status::Paused;
            Ok(())
        })
    }
    /// Resume is refused after an uncertain effect, which needs explicit user action.
    pub fn resume(&self) -> io::Result<Goal> {
        self.update(|goal| {
            if !matches!(goal.status, Status::Paused | Status::Stopped) {
                return Err(invalid("goal is not paused or stopped"));
            }
            if goal.resume_forbidden {
                return Err(invalid(
                    "goal stopped after an uncertain effect; a decision is required",
                ));
            }
            if goal.stop_reason.as_deref() == Some("task list changed") {
                return Err(invalid("goal task list changed; start a new goal"));
            }
            // An explicit resume may retry a blocker, but must not reset or
            // bypass the cumulative budgets that stopped the goal.
            let exhausted = if goal.tokens >= goal.budget.max_tokens {
                Some(format!(
                    "token budget exhausted ({}/{})",
                    goal.tokens, goal.budget.max_tokens
                ))
            } else if goal.stop_reason.as_deref() == Some("retry budget exhausted") {
                Some(format!(
                    "retry budget exhausted ({}/{})",
                    goal.retries, goal.budget.max_retries
                ))
            } else {
                None
            };
            if let Some(reason) = exhausted {
                return Err(invalid(&format!(
                    "goal {reason}; use /goal set <objective> to start a new bounded run"
                )));
            }
            goal.status = Status::Active;
            goal.stop_reason = None;
            Ok(())
        })
    }
    /// Stop the goal for a stated reason. Cancellation uses the same path.
    pub fn stop(&self, reason: &str) -> io::Result<Goal> {
        if reason.trim().is_empty() || reason.len() > 200 {
            return Err(invalid("goal stop reason must contain 1 to 200 characters"));
        }
        self.update(|goal| {
            if matches!(goal.status, Status::Completed | Status::Stopped) {
                return Err(invalid("goal is already finished"));
            }
            goal.status = Status::Stopped;
            goal.stop_reason = Some(reason.trim().into());
            Ok(())
        })
    }
    /// An uncertain mutation stops the goal and forbids an automatic resume.
    pub fn stop_uncertain(&self, reason: &str) -> io::Result<Goal> {
        let goal = self.stop(reason)?;
        self.update(|goal| {
            goal.resume_forbidden = true;
            Ok(())
        })
        .map(|_| Goal {
            resume_forbidden: true,
            ..goal
        })
    }
    /// Count one bounded retry. The retry budget is separate from the token budget.
    pub fn record_retry(&self) -> io::Result<Goal> {
        self.update(|goal| {
            if goal.status != Status::Active {
                return Err(invalid("goal is not active"));
            }
            if goal.retries >= goal.budget.max_retries {
                goal.status = Status::Stopped;
                goal.stop_reason = Some("retry budget exhausted".into());
                return Ok(());
            }
            goal.retries = goal.retries.saturating_add(1);
            Ok(())
        })
    }
    /// A changed task list stops the goal. The controller never rewrites tasks.
    pub fn check_tasks(&self, digest: &str) -> io::Result<Goal> {
        self.update(|goal| {
            if goal.status != Status::Active {
                return Ok(());
            }
            if goal.task_digest.as_deref() != Some(digest) {
                goal.status = Status::Stopped;
                goal.stop_reason = Some("task list changed".into());
            }
            Ok(())
        })
    }
    /// Clear the durable goal record. Clearing an absent goal is a no-op success.
    pub fn clear(&self) -> io::Result<()> {
        let mut saved = self.read()?;
        if saved.goal.is_none() {
            return Ok(());
        }
        saved.goal = None;
        self.write(&saved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_time_and_turn_limits_no_longer_block_resume_or_continuation() {
        let root = tempfile::tempdir().unwrap();
        let goals = Goals::new(root.path().to_path_buf());
        goals
            .start("finish the work", Budget::default(), None)
            .unwrap();
        let started_at = now().saturating_sub(100_000);
        let mut saved = goals.read().unwrap();
        let goal = saved.goal.as_mut().unwrap();
        goal.started_at = started_at;
        goal.turns = 500;
        goal.tokens = 2_986;
        goal.status = Status::Stopped;
        goal.stop_reason = Some("time budget exhausted".into());
        let mut legacy = serde_json::to_value(&saved).unwrap();
        legacy["goal"]["budget"] = serde_json::json!({
            "max_turns":40, "max_seconds":3600,
            "max_tokens":2_000_000, "max_retries":1
        });
        // Model the persisted v1 file, using the same private atomic writer.
        let mut file = tempfile::NamedTempFile::new_in(root.path()).unwrap();
        file.write_all(&serde_json::to_vec(&legacy).unwrap())
            .unwrap();
        file.persist(goals.path()).unwrap();
        assert_eq!(goals.load().unwrap().unwrap().budget.max_tokens, 50_000_000);
        let resumed = goals.resume().unwrap();
        assert_eq!(resumed.status, Status::Active);
        assert_eq!(resumed.turns, 500);
        assert_eq!(resumed.started_at, started_at);
        assert_eq!(goals.record_turn(1).unwrap().status, Status::Active);
        let budget = serde_json::to_value(goals.load().unwrap().unwrap().budget).unwrap();
        assert!(budget.get("max_turns").is_none());
        assert!(budget.get("max_seconds").is_none());
        let custom: Budget = serde_json::from_value(serde_json::json!({
            "max_turns":40, "max_seconds":3600,
            "max_tokens":100, "max_retries":1
        }))
        .unwrap();
        assert_eq!(custom.max_tokens, 100);
    }

    #[test]
    fn separate_sessions_do_not_share_a_goal() {
        let root = tempfile::tempdir().unwrap();
        let first = Goals::for_session(root.path().to_path_buf(), "session-a").unwrap();
        let second = Goals::for_session(root.path().to_path_buf(), "session-b").unwrap();

        first.start("first", Budget::default(), None).unwrap();
        assert_eq!(second.load().unwrap(), None);
        second.start("second", Budget::default(), None).unwrap();

        assert_eq!(first.load().unwrap().unwrap().objective, "first");
        assert_eq!(second.load().unwrap().unwrap().objective, "second");
        assert_ne!(first.path(), second.path());
    }

    #[test]
    fn goals_clear_and_validate_objectives() {
        let root = tempfile::tempdir().unwrap();
        let goals = Goals::new(root.path().to_path_buf());
        assert_eq!(goals.load().unwrap(), None);
        goals.clear().unwrap();
        let goal = goals
            .start("fix the build", Budget::default(), None)
            .unwrap();
        assert_eq!(goal.objective, "fix the build");
        assert_eq!(goals.load().unwrap(), Some(goal));
        goals.clear().unwrap();
        assert_eq!(goals.load().unwrap(), None);
        goals.clear().unwrap();

        for objective in [
            "",
            "   ",
            "\u{1}\u{2}",
            &"x".repeat(MAX_OBJECTIVE_CHARS + 1),
        ] {
            assert!(goals.start(objective, Budget::default(), None).is_err());
        }
    }
}
