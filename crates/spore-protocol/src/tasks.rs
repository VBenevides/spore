use crate::ProtocolError;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Active,
    Completed,
    Dropped,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub title: String,
    pub status: Status,
    pub evidence: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Phase {
    pub name: String,
    pub tasks: Vec<Task>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Board {
    pub session_id: String,
    pub revision: u64,
    pub phases: Vec<Phase>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedPhase {
    pub name: String,
    pub tasks: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Init { phases: Vec<PlannedPhase> },
    Append { phase: String, tasks: Vec<String> },
    Start { task: String },
    Complete { task: String, evidence: String },
    Drop { task: String, reason: String },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub session: String,
    pub revision: u64,
    pub change: Change,
}
fn invalid() -> ProtocolError {
    ProtocolError::Invalid("invalid bounded task state".into())
}
fn text(value: &str, maximum: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= maximum
        && !value
            .chars()
            .any(|character| character.is_control() && character != '\n')
}
fn pending(titles: Vec<String>) -> Vec<Task> {
    titles
        .into_iter()
        .map(|title| Task {
            title,
            status: Status::Pending,
            evidence: None,
        })
        .collect()
}
/// Finished tasks carry evidence. Open tasks carry none.
fn evidence_matches(task: &Task) -> bool {
    match task.status {
        Status::Completed | Status::Dropped => task
            .evidence
            .as_ref()
            .is_some_and(|value| text(value, 2000)),
        Status::Pending | Status::Active => task.evidence.is_none(),
    }
}
/// Validate the tasks of one phase and return how many are active.
fn validate_phase_tasks<'a>(
    phase: &'a Phase,
    titles: &mut std::collections::BTreeSet<&'a String>,
) -> Result<usize, ProtocolError> {
    let mut active = 0;
    for task in &phase.tasks {
        if !text(&task.title, 200)
            || task.title.contains('\n')
            || !titles.insert(&task.title)
            || !evidence_matches(task)
        {
            return Err(invalid());
        }
        active += usize::from(task.status == Status::Active);
    }
    Ok(active)
}
impl Board {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if !crate::valid_display_session(&self.session_id) || self.phases.len() > 16 {
            return Err(invalid());
        }
        let mut phases = std::collections::BTreeSet::new();
        let mut tasks = std::collections::BTreeSet::new();
        let mut active = 0;
        for phase in &self.phases {
            if !text(&phase.name, 64)
                || phase.name.contains('\n')
                || !phases.insert(&phase.name)
                || phase.tasks.is_empty()
            {
                return Err(invalid());
            }
            active += validate_phase_tasks(phase, &mut tasks)?;
        }
        let open = self
            .phases
            .iter()
            .flat_map(|phase| &phase.tasks)
            .any(|task| matches!(task.status, Status::Active | Status::Pending));
        if tasks.len() > 128
            || active > 1
            || (open && active != 1)
            || (self.revision == 0 && !self.phases.is_empty())
        {
            return Err(invalid());
        }
        Ok(())
    }
    fn init(&mut self, phases: Vec<PlannedPhase>) -> Result<(), ProtocolError> {
        if !self.phases.is_empty() {
            return Err(ProtocolError::Invalid(
                "task initialization cannot overwrite saved work".into(),
            ));
        }
        self.phases = phases
            .into_iter()
            .map(|phase| Phase {
                name: phase.name,
                tasks: pending(phase.tasks),
            })
            .collect();
        if self.phases.is_empty() {
            return Err(invalid());
        }
        Ok(())
    }
    fn append(&mut self, phase: String, tasks: Vec<String>) -> Result<(), ProtocolError> {
        if tasks.is_empty() {
            return Err(invalid());
        }
        let added = pending(tasks);
        match self.phases.iter_mut().find(|item| item.name == phase) {
            Some(existing) => existing.tasks.extend(added),
            None => self.phases.push(Phase {
                name: phase,
                tasks: added,
            }),
        }
        Ok(())
    }
    fn start(&mut self, task: &str) -> Result<(), ProtocolError> {
        let startable = self
            .phases
            .iter()
            .flat_map(|phase| &phase.tasks)
            .any(|item| {
                item.title == task && matches!(item.status, Status::Pending | Status::Active)
            });
        if !startable {
            return Err(invalid());
        }
        for item in self.phases.iter_mut().flat_map(|phase| &mut phase.tasks) {
            if item.status == Status::Active {
                item.status = Status::Pending;
            }
            if item.title == task {
                item.status = Status::Active;
            }
        }
        Ok(())
    }
    /// Move one task from a state in `from` to a finished state with its evidence.
    fn finish(
        &mut self,
        task: &str,
        from: &[Status],
        status: Status,
        evidence: String,
    ) -> Result<(), ProtocolError> {
        let item = self
            .phases
            .iter_mut()
            .flat_map(|phase| &mut phase.tasks)
            .find(|item| item.title == task && from.contains(&item.status))
            .ok_or_else(invalid)?;
        item.status = status;
        item.evidence = Some(evidence);
        Ok(())
    }
    pub fn apply(&self, change: Change) -> Result<Self, ProtocolError> {
        self.validate()?;
        let mut next = self.clone();
        match change {
            Change::Init { phases } => next.init(phases)?,
            Change::Append { phase, tasks } => next.append(phase, tasks)?,
            Change::Start { task } => next.start(&task)?,
            Change::Complete { task, evidence } => {
                next.finish(&task, &[Status::Active], Status::Completed, evidence)?;
            }
            Change::Drop { task, reason } => {
                next.finish(
                    &task,
                    &[Status::Pending, Status::Active],
                    Status::Dropped,
                    reason,
                )?;
            }
        }
        if !next
            .phases
            .iter()
            .flat_map(|phase| &phase.tasks)
            .any(|task| task.status == Status::Active)
            && let Some(task) = next
                .phases
                .iter_mut()
                .flat_map(|phase| &mut phase.tasks)
                .find(|task| task.status == Status::Pending)
        {
            task.status = Status::Active;
        }
        next.revision = next.revision.checked_add(1).ok_or_else(invalid)?;
        next.validate()?;
        Ok(next)
    }
}
impl Update {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if !crate::valid_display_session(&self.session)
            || serde_json::to_vec(self).map_err(|_| invalid())?.len() > 32_768
        {
            return Err(invalid());
        }
        Ok(())
    }
}
