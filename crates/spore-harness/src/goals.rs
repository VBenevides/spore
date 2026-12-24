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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GoalTemplate {
    pub name: String,
    pub title: String,
    pub objective: String,
    pub budget: Budget,
    /// Built-in templates cannot be edited or deleted.
    pub builtin: bool,
}

const BUILTINS: [(&str, &str, &str); 7] = [
    (
        "solve",
        "Solve the TODO",
        "Use /skill:todo-solver to complete every pending item in the active TODO file until every item is complete or blocked. Do not wait for user decisions. When a decision is required, choose the smallest safe default, record every decision and its reason in the active TODO.md, and continue. A blocked item does not stop independent items. Use GOAL_COMPLETE only when every item is complete, or GOAL_BLOCKED when no executable item remains and unresolved blockers prevent completion. For context pressure, save a checkpoint and continue across compaction without either terminal marker.",
    ),
    (
        "quality",
        "Pass the quality gate",
        "Check whether /skill:ouro-quality is available and was loaded. Use it when available. Report any skill-loading failure. Run the Ouro quality gate with the complete stage (ouro quality --stage complete) and continue authorized remediation until PASS. A PASS result is not sufficient by itself: require bugs = 0, vulnerabilities = 0, and security issues = 0. Code smells do not block completion. Do not suppress warnings, weaken gates, change thresholds, or exclude code. If the skill or the ouro executable is unavailable, report the blocker and do not claim completion. Use only Ouro for this quality goal; do not substitute another workflow. A failed report publication blocks completion. Do not claim unverified results.",
    ),
    (
        "security-analysis",
        "Analyze security",
        "Use /skill:engineering-audit focus=security depth=deep for a security analysis. Check that it is available and was loaded. If unavailable, report it without claiming the skill ran; missing checklist coverage blocks completion. Build a reusable flow graph from entry points. Inventory all files and review file by file, tracing callers, callees, data flow, normal and error paths. Follow the delegated-review and single-reviewer fallback rules. Assess every applicable check, not representative samples. Keep a durable coverage ledger with files, checklist IDs, evidence, exclusions, unresolved findings, and the next batch to resume across turns. Use /skill:todo-planner to write .agent-work/todo-planner/SECURITY_ANALYSIS_TODO.md in its format. List every open point that needs fixing, why it matters, how to test it, and how to validate its performance impact when it applies. Record questions there; do not wait for answers. Repeat complete passes until a full pass finds no new evidence-backed findings. Do not modify product code. Do not report GOAL_COMPLETE while coverage or confirmation is pending. If access, permissions, or the cumulative goal token budget prevent progress, report the blocker and remaining work, not success. Context pressure is not a blocker: checkpoint and let the host compact and continue.",
    ),
    (
        "performance-analysis",
        "Analyze performance",
        "Use /skill:engineering-audit focus=performance depth=deep for a performance analysis. Check that it is available and was loaded. If unavailable, report it without claiming the skill ran; missing checklist coverage blocks completion. Build a reusable flow graph from entry points. Inventory all files and review file by file, tracing callers, callees, data flow, normal and error paths. Follow the delegated-review and single-reviewer fallback rules. Assess every applicable check, not representative samples. Keep a durable coverage ledger with files, checklist IDs, evidence, exclusions, unresolved findings, and the next batch to resume across turns. Use /skill:todo-planner to write .agent-work/todo-planner/PERFORMANCE_ANALYSIS_TODO.md in its format. List every open point that needs fixing, why it matters, how to test it, and how to validate its performance impact when it applies. Record questions there; do not wait for answers. Repeat complete passes until a full pass finds no new evidence-backed findings. Do not modify product code. Do not report GOAL_COMPLETE while coverage or confirmation is pending. If access, permissions, or the cumulative goal token budget prevent progress, report the blocker and remaining work, not success. Context pressure is not a blocker: checkpoint and let the host compact and continue.",
    ),
    (
        "architecture-analysis",
        "Analyze architecture",
        "Use /skill:engineering-audit focus=architecture depth=deep for an architecture analysis. Check that it is available and was loaded. If unavailable, report it without claiming the skill ran; missing checklist coverage blocks completion. Build a reusable flow graph from entry points. Inventory all files and review file by file, tracing callers, callees, data flow, normal and error paths. Follow the delegated-review and single-reviewer fallback rules. Assess every applicable check, not representative samples. Keep a durable coverage ledger with files, checklist IDs, evidence, exclusions, unresolved findings, and the next batch to resume across turns. Use /skill:todo-planner to write .agent-work/todo-planner/ARCHITECTURE_ANALYSIS_TODO.md in its format. List every open point that needs fixing, why it matters, how to test it, and how to validate its performance impact when it applies. Record questions there; do not wait for answers. Repeat complete passes until a full pass finds no new evidence-backed findings. Do not modify product code. Do not report GOAL_COMPLETE while coverage or confirmation is pending. If access, permissions, or the cumulative goal token budget prevent progress, report the blocker and remaining work, not success. Context pressure is not a blocker: checkpoint and let the host compact and continue.",
    ),
    (
        "full-analysis",
        "Analyze everything",
        "Use /skill:engineering-audit focus=all depth=deep for a full-scope review, or the user's explicit focus. Check that it is available and was loaded. If unavailable, report it without claiming the skill ran; missing checklist coverage blocks completion. Build a reusable flow graph from entry points. Inventory all files and review file by file, tracing callers, callees, data flow, normal and error paths. Follow the delegated-review and single-reviewer fallback rules. Assess every applicable check, not representative samples. Keep a durable coverage ledger with files, paths, checklist IDs, evidence, exclusions, unresolved findings, and the next batch to resume across turns. Use /skill:todo-planner to write .agent-work/todo-planner/FULL_ANALYSIS_TODO.md in its format. List every open point that needs fixing, why it matters, how to test it, and how to validate its performance impact when it applies. Record questions there; do not wait for answers. Repeat complete passes until a full pass finds no new evidence-backed findings. The first pass alone is not sufficient. Deduplicate known findings. After changes, recheck affected paths and restart the confirmation pass. Do not report GOAL_COMPLETE while coverage or confirmation is pending. If access, permissions, or the cumulative goal token budget prevent progress, report the blocker and remaining work, not success. Context pressure is not a blocker: checkpoint and let the host compact and continue. Identify hot paths and optimization opportunities, then implement safe, evidence-backed optimizations. These product code changes are explicitly authorized. Preserve behavior and security controls. Run affected tests and measure performance before and after each optimization when feasible. Report measurement limits and do not claim unverified gains. Use compact checkpoints and complete pass reports. Optimize after initial coverage. No new findings does not mean no unresolved findings. Code smells do not block completion.",
    ),
    (
        "document",
        "Update the documentation",
        "Use /skill:update-changelog and /skill:update-docs for documentation maintenance. Analyze the code and the current changes, then create or update the required documentation and changelog entries. Keep docs/, README.md, and the other Markdown files of the project up to date. Do not invent behavior or claim unverified results.",
    ),
];

fn builtin_templates() -> Vec<GoalTemplate> {
    BUILTINS
        .into_iter()
        .map(|(name, title, objective)| GoalTemplate {
            name: name.into(),
            title: title.into(),
            objective: objective.into(),
            budget: Budget::default(),
            builtin: true,
        })
        .collect()
}

/// Named reusable objectives. Built-ins are code constants; custom entries live
/// in one owner-only file below the private state directory.
pub struct GoalTemplates {
    path: PathBuf,
}

impl GoalTemplates {
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            path: state_dir.join("goal_templates.json"),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read_custom(&self) -> io::Result<Vec<GoalTemplate>> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let file = match options.open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(error) => return Err(error),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if file.metadata()?.permissions().mode() & 0o077 != 0 {
                return Err(invalid("goal template file must be owner-only"));
            }
        }
        if file.metadata()?.len() > 262_144 {
            return Err(invalid("goal template file is too large"));
        }
        let mut bytes = Vec::new();
        file.take(262_145).read_to_end(&mut bytes)?;
        let mut templates: Vec<GoalTemplate> = serde_json::from_slice(&bytes)
            .map_err(|_| invalid("goal template file has an invalid schema"))?;
        for template in &mut templates {
            template.builtin = false;
        }
        Ok(templates)
    }

    fn write_custom(&self, templates: &[GoalTemplate]) -> io::Result<()> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| invalid("goal template path needs a parent"))?;
        private_directory(parent)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary.write_all(
            &serde_json::to_vec(templates)
                .map_err(|_| invalid("goal template serialization failed"))?,
        )?;
        temporary.as_file().sync_all()?;
        temporary.persist(&self.path).map_err(|error| error.error)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    }

    pub fn list(&self) -> io::Result<Vec<GoalTemplate>> {
        let mut templates = builtin_templates();
        let mut custom = self.read_custom()?;
        custom.sort_by(|left, right| left.name.cmp(&right.name));
        templates.extend(custom);
        Ok(templates)
    }

    pub fn get(&self, name: &str) -> io::Result<Option<GoalTemplate>> {
        Ok(self.list()?.into_iter().find(|goal| goal.name == name))
    }

    pub fn save(
        &self,
        name: &str,
        title: &str,
        objective: &str,
        budget: Budget,
    ) -> io::Result<GoalTemplate> {
        let name = validate_template_name(name)?;
        let objective = validate_objective(objective)?;
        let title = validate_title(title)?;
        budget.validate()?;
        if self.get(&name)?.is_some() {
            return Err(invalid("a goal with this name already exists"));
        }
        let mut custom = self.read_custom()?;
        let template = GoalTemplate {
            name: name.clone(),
            title,
            objective,
            budget,
            builtin: false,
        };
        custom.push(template.clone());
        self.write_custom(&custom)?;
        Ok(template)
    }

    /// Replace the objective text of one custom template. Built-in templates
    /// and unknown names are refused.
    pub fn update(&self, name: &str, objective: &str) -> io::Result<GoalTemplate> {
        let name = validate_template_name(name)?;
        let objective = validate_objective(objective)?;
        if builtin_templates().iter().any(|goal| goal.name == name) {
            return Err(invalid("built-in goals cannot be edited"));
        }
        let mut custom = self.read_custom()?;
        let template = custom
            .iter_mut()
            .find(|goal| goal.name == name)
            .ok_or_else(|| invalid("no custom goal with this name exists"))?;
        template.objective = objective;
        let updated = template.clone();
        self.write_custom(&custom)?;
        Ok(updated)
    }

    pub fn delete(&self, name: &str) -> io::Result<()> {
        if builtin_templates().iter().any(|goal| goal.name == name) {
            return Err(invalid("built-in goals cannot be deleted"));
        }
        let mut custom = self.read_custom()?;
        let before = custom.len();
        custom.retain(|goal| goal.name != name);
        if custom.len() == before {
            return Err(invalid("no custom goal with this name exists"));
        }
        self.write_custom(&custom)
    }
}

fn validate_template_name(name: &str) -> io::Result<String> {
    let name = name.trim();
    if name.is_empty()
        || name.len() > 64
        || !name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        return Err(invalid(
            "goal name must use 1-64 letters, digits, '-' or '_'",
        ));
    }
    Ok(name.to_ascii_lowercase())
}

fn validate_objective(objective: &str) -> io::Result<String> {
    let objective = objective.trim();
    if objective.is_empty() || objective.chars().count() > MAX_OBJECTIVE_CHARS {
        return Err(invalid("goal objective must contain 1 to 2000 characters"));
    }
    Ok(objective.into())
}

fn validate_title(title: &str) -> io::Result<String> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 80 {
        return Err(invalid("goal title must contain 1 to 80 characters"));
    }
    Ok(title.into())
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
            match fs::DirBuilder::new().mode(0o700).create(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {}
                Err(error) => return Err(error),
            }
        }
        #[cfg(not(unix))]
        fs::create_dir_all(path)?;
    }
    Ok(())
}

/// A new goal and the previous record captured before its atomic replacement.
#[derive(Debug, Serialize)]
pub struct GoalChange {
    #[serde(flatten)]
    pub goal: Goal,
    pub previous_goal: Option<Goal>,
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
    /// Serialize mutations on a stable sidecar, not the atomically replaced
    /// record inode. Closing this descriptor releases ownership after errors.
    fn mutation_lock(&self) -> io::Result<File> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| invalid("goal path needs a parent"))?;
        private_directory(parent)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(self.path.with_extension("lock"))?;
        if !file.metadata()?.is_file() {
            return Err(invalid("goal lock must be a regular file"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = file.metadata()?;
            // SAFETY: geteuid has no preconditions.
            if metadata.mode() & 0o077 != 0
                || metadata.uid() != unsafe { libc::geteuid() }
                || metadata.nlink() != 1
            {
                return Err(invalid("goal lock must be private and owned"));
            }
        }
        file.lock()?;
        Ok(file)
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
        self.start_inner(objective, budget, task_digest, false)
            .map(|change| change.goal)
    }
    /// Explicitly replace a goal, retaining its old status in the reply.
    /// Validation and the atomic write must succeed before the replacement is reported.
    pub fn replace(
        &self,
        objective: &str,
        budget: Budget,
        task_digest: Option<String>,
    ) -> io::Result<GoalChange> {
        self.start_inner(objective, budget, task_digest, true)
    }
    fn start_inner(
        &self,
        objective: &str,
        budget: Budget,
        task_digest: Option<String>,
        replace: bool,
    ) -> io::Result<GoalChange> {
        let objective = objective.trim();
        if objective.is_empty()
            || objective.chars().count() > MAX_OBJECTIVE_CHARS
            || objective.chars().all(char::is_control)
        {
            return Err(invalid("goal objective must contain 1 to 2000 characters"));
        }
        budget.validate()?;
        let _lock = self.mutation_lock()?;
        let mut saved = self.read()?;
        if !replace
            && saved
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
        let previous_goal = saved.goal.replace(goal.clone());
        self.write(&saved)?;
        Ok(GoalChange {
            goal,
            previous_goal,
        })
    }
    fn update(&self, change: impl FnOnce(&mut Goal) -> io::Result<()>) -> io::Result<Goal> {
        let _lock = self.mutation_lock()?;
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
        self.stop_inner(reason, false)
    }
    fn stop_inner(&self, reason: &str, resume_forbidden: bool) -> io::Result<Goal> {
        if reason.trim().is_empty() || reason.len() > 200 {
            return Err(invalid("goal stop reason must contain 1 to 200 characters"));
        }
        self.update(|goal| {
            if matches!(goal.status, Status::Completed | Status::Stopped) {
                return Err(invalid("goal is already finished"));
            }
            goal.status = Status::Stopped;
            goal.stop_reason = Some(reason.trim().into());
            goal.resume_forbidden |= resume_forbidden;
            Ok(())
        })
    }
    /// An uncertain mutation stops the goal and forbids an automatic resume.
    pub fn stop_uncertain(&self, reason: &str) -> io::Result<Goal> {
        self.stop_inner(reason, true)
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
        let _lock = self.mutation_lock()?;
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

    #[cfg(unix)]
    #[test]
    fn failed_goal_write_preserves_record_and_releases_mutation_lock() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let goals = Goals::new(root.path().to_path_buf());
        goals
            .start("previous record", Budget::default(), None)
            .unwrap();
        let previous = fs::read(goals.path()).unwrap();
        // Permission-based failure injection requires a non-root test process.
        if unsafe { libc::geteuid() } != 0 {
            let result = goals.update(|goal| {
                goal.turns += 1;
                fs::set_permissions(root.path(), fs::Permissions::from_mode(0o500))?;
                Ok(())
            });
            fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
            assert!(result.is_err());
            assert_eq!(fs::read(goals.path()).unwrap(), previous);
        }
        assert_eq!(goals.record_turn(2).unwrap().turns, 1);
        assert!(goals.complete(&[]).is_err());
        assert_eq!(goals.record_turn(2).unwrap().turns, 2);
        goals.clear().unwrap();
        assert!(goals.pause().is_err());
        goals.start("next record", Budget::default(), None).unwrap();
    }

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
    fn goal_templates_keep_builtins_and_custom_entries_separate() {
        let root = tempfile::tempdir().unwrap();
        let templates = GoalTemplates::new(root.path().to_path_buf());
        let names: Vec<_> = templates
            .list()
            .unwrap()
            .into_iter()
            .map(|goal| goal.name)
            .collect();
        assert_eq!(
            names,
            vec![
                "solve",
                "quality",
                "security-analysis",
                "performance-analysis",
                "architecture-analysis",
                "full-analysis",
                "document"
            ]
        );
        assert!(
            templates
                .get("solve")
                .unwrap()
                .unwrap()
                .objective
                .contains("/skill:todo-solver")
        );

        let solve = templates.get("solve").unwrap().unwrap();
        for rule in [
            "A blocked item does not stop independent items",
            "no executable item remains",
            "save a checkpoint and continue across compaction without either terminal marker",
        ] {
            assert!(solve.objective.contains(rule), "{rule}");
        }
        let skill = include_str!("../../../skills/todo-solver/SKILL.md");
        assert!(skill.contains("Context-window pressure is not a blocker"));
        assert!(skill.contains("emit neither terminal marker"));

        let saved = templates
            .save(
                "ship",
                "Ship the change",
                "Finish the release checklist.",
                Budget::default(),
            )
            .unwrap();
        assert!(!saved.builtin);
        assert!(
            templates
                .save("ship", "Duplicate", "Must be refused.", Budget::default())
                .is_err()
        );
        assert!(
            templates
                .save(
                    "quality",
                    "Duplicate builtin",
                    "Must be refused.",
                    Budget::default()
                )
                .is_err()
        );
        assert!(templates.delete("quality").is_err());
        let updated = templates.update("ship", "Ship the docs too.").unwrap();
        assert_eq!(updated.title, "Ship the change");
        assert_eq!(updated.objective, "Ship the docs too.");
        assert!(templates.update("quality", "Refused.").is_err());
        assert!(templates.update("missing", "Refused.").is_err());
        templates.delete("ship").unwrap();
        assert!(templates.get("ship").unwrap().is_none());
    }

    #[test]
    fn focused_analyses_use_their_focus_and_change_no_product_code() {
        let root = tempfile::tempdir().unwrap();
        let templates = GoalTemplates::new(root.path().to_path_buf());
        for focus in ["security", "performance", "architecture"] {
            let goal = templates
                .get(&format!("{focus}-analysis"))
                .unwrap()
                .unwrap();
            let skill = format!("/skill:engineering-audit focus={focus} depth=deep");
            assert!(goal.objective.contains(&skill), "{focus}");
            assert!(goal.objective.contains("Do not modify product code"));
            assert!(goal.objective.contains("/skill:todo-planner"));
            let todo = format!("{}_ANALYSIS_TODO.md", focus.to_uppercase());
            assert!(goal.objective.contains(&todo), "{focus}");
            assert!(goal.objective.chars().count() <= MAX_OBJECTIVE_CHARS);
        }
    }

    #[test]
    fn review_repeats_full_coverage_until_no_new_findings() {
        let root = tempfile::tempdir().unwrap();
        let review = GoalTemplates::new(root.path().to_path_buf())
            .get("full-analysis")
            .unwrap()
            .unwrap();
        for requirement in [
            "full-scope review, or the user's explicit focus",
            "review file by file",
            "tracing callers, callees, data flow, normal and error paths",
            "every applicable check",
            "durable coverage ledger",
            "next batch to resume across turns",
            "/skill:todo-planner",
            "FULL_ANALYSIS_TODO.md",
            "every open point that needs fixing",
            "why it matters",
            "how to test it",
            "how to validate its performance impact",
            "full pass finds no new evidence-backed findings",
            "first pass alone is not sufficient",
            "Deduplicate known findings",
            "restart the confirmation pass",
            "Do not report GOAL_COMPLETE while coverage or confirmation is pending",
            "report the blocker and remaining work, not success",
            "cumulative goal token budget",
            "Context pressure is not a blocker: checkpoint and let the host compact and continue",
            "No new findings does not mean no unresolved findings",
        ] {
            assert!(review.objective.contains(requirement), "{requirement}");
        }
        let skill = include_str!("../../../skills/engineering-audit/SKILL.md");
        for requirement in [
            "override representative sampling",
            "otherwise use `focus=all`",
            "every in-scope file",
            "every applicable checklist ID",
            "Resume pending coverage across turns",
            "full confirmation pass finds no new evidence-backed findings",
            "Remediation still requires separate authorization",
            "context-window pressure are unfinished work, not blockers",
            "The host compacts context automatically",
            "No model-callable compaction tool is required",
            "Resume from the checkpoint after compaction",
            "emit neither terminal marker",
            "cumulative goal token budget",
            "Do not predict a compaction failure from task size",
            "Host budgets and safety controls remain authoritative",
        ] {
            assert!(skill.contains(requirement), "{requirement}");
        }
    }

    #[test]
    fn review_uses_flow_maps_and_optional_read_only_reviewers() {
        let root = tempfile::tempdir().unwrap();
        let review = GoalTemplates::new(root.path().to_path_buf())
            .get("full-analysis")
            .unwrap()
            .unwrap();
        for requirement in [
            "reusable flow graph from entry points",
            "delegated-review and single-reviewer fallback rules",
            "compact checkpoints and complete pass reports",
            "Optimize after initial coverage",
        ] {
            assert!(review.objective.contains(requirement), "{requirement}");
        }
        let skill = include_str!("../../../skills/engineering-audit/references/review-workflow.md");
        for requirement in [
            "link shared dependencies instead of duplicating nodes",
            "Reconcile the graph with the full inventory",
            "Cached conclusions do not replace fresh confirmation inspection",
            "use one reviewer: the current agent executes the same branches sequentially",
            "Do not enable delegation, change configuration, increase limits",
            "Split the work into disjoint flows first",
            "concurrent children (default 2, plus the coordinator) within remaining budgets",
            "Do not assume the child inherits activated skills or references",
            "Children must not edit product code, the shared map, ledger, or reports",
            "Reject stale or unsupported conclusions",
            "Inspect cross-branch contracts centrally",
            "Do not apply child workspace changes",
            "Finish initial coverage before implementing authorized optimizations",
        ] {
            assert!(skill.contains(requirement), "{requirement}");
        }
        assert!(review.objective.chars().count() <= MAX_OBJECTIVE_CHARS);
    }

    #[test]
    fn review_authorizes_verified_hot_path_optimizations() {
        let root = tempfile::tempdir().unwrap();
        let templates = GoalTemplates::new(root.path().to_path_buf());
        let review = templates.get("full-analysis").unwrap().unwrap();
        assert!(review.builtin);
        assert!(review.objective.contains("/skill:engineering-audit"));
        assert!(review.objective.contains("is available and was loaded"));
        assert!(review.objective.contains("without claiming the skill ran"));
        assert!(
            review
                .objective
                .contains("Identify hot paths and optimization opportunities")
        );
        assert!(
            review
                .objective
                .contains("implement safe, evidence-backed optimizations")
        );
        assert!(review.objective.contains("explicitly authorized"));
        assert!(
            review
                .objective
                .contains("Preserve behavior and security controls")
        );
        assert!(
            review
                .objective
                .contains("measure performance before and after")
        );
        assert!(review.objective.contains("do not claim unverified gains"));
        assert!(
            review
                .objective
                .contains("Code smells do not block completion")
        );
        assert!(!review.objective.contains("Do not modify product code"));
        assert!(review.objective.chars().count() <= MAX_OBJECTIVE_CHARS);
    }

    #[test]
    fn quality_does_not_limit_code_smells_but_keeps_security_thresholds() {
        let root = tempfile::tempdir().unwrap();
        let quality = GoalTemplates::new(root.path().to_path_buf())
            .get("quality")
            .unwrap()
            .unwrap();
        assert!(!quality.objective.contains("engineering-audit"));
        assert!(
            quality
                .objective
                .contains("Use only Ouro for this quality goal")
        );
        assert!(
            quality
                .objective
                .contains("do not substitute another workflow")
        );
        assert!(quality.objective.contains(
            "If the skill or the ouro executable is unavailable, report the blocker and do not claim completion"
        ));
        assert!(quality.objective.contains("ouro quality --stage complete"));
        assert!(quality.objective.chars().count() <= MAX_OBJECTIVE_CHARS);
        assert!(quality.objective.contains("/skill:ouro-quality"));
        assert!(quality.objective.contains("is available and was loaded"));
        assert!(
            quality
                .objective
                .contains("Report any skill-loading failure")
        );
        assert!(quality.objective.contains("bugs = 0"));
        assert!(quality.objective.contains("vulnerabilities = 0"));
        assert!(quality.objective.contains("security issues = 0"));
        assert!(
            quality
                .objective
                .contains("Code smells do not block completion")
        );
        assert!(!quality.objective.contains("code smells <="));
        assert!(
            quality
                .objective
                .contains("Do not suppress warnings, weaken gates")
        );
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
