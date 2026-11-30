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
            for task in &phase.tasks {
                if !text(&task.title, 200)
                    || task.title.contains('\n')
                    || !tasks.insert(&task.title)
                {
                    return Err(invalid());
                }
                match task.status {
                    Status::Active => active += 1,
                    Status::Completed | Status::Dropped
                        if task
                            .evidence
                            .as_ref()
                            .is_none_or(|value| !text(value, 2000)) =>
                    {
                        return Err(invalid());
                    }
                    _ => {}
                }
                if matches!(task.status, Status::Pending | Status::Active)
                    && task.evidence.is_some()
                {
                    return Err(invalid());
                }
            }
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
    pub fn apply(&self, change: Change) -> Result<Self, ProtocolError> {
        self.validate()?;
        let mut next = self.clone();
        match change {
            Change::Init { phases } => {
                if !self.phases.is_empty() {
                    return Err(ProtocolError::Invalid(
                        "task initialization cannot overwrite saved work".into(),
                    ));
                }
                next.phases = phases
                    .into_iter()
                    .map(|phase| Phase {
                        name: phase.name,
                        tasks: phase
                            .tasks
                            .into_iter()
                            .map(|title| Task {
                                title,
                                status: Status::Pending,
                                evidence: None,
                            })
                            .collect(),
                    })
                    .collect();
                if next.phases.is_empty() {
                    return Err(invalid());
                }
            }
            Change::Append { phase, tasks } => {
                if tasks.is_empty() {
                    return Err(invalid());
                }
                let added = tasks
                    .into_iter()
                    .map(|title| Task {
                        title,
                        status: Status::Pending,
                        evidence: None,
                    })
                    .collect::<Vec<_>>();
                if let Some(phase) = next.phases.iter_mut().find(|item| item.name == phase) {
                    phase.tasks.extend(added);
                } else {
                    next.phases.push(Phase {
                        name: phase,
                        tasks: added,
                    });
                }
            }
            Change::Start { task } => {
                if !next
                    .phases
                    .iter()
                    .flat_map(|phase| &phase.tasks)
                    .any(|item| {
                        item.title == task
                            && matches!(item.status, Status::Pending | Status::Active)
                    })
                {
                    return Err(invalid());
                }
                for item in next.phases.iter_mut().flat_map(|phase| &mut phase.tasks) {
                    if item.status == Status::Active {
                        item.status = Status::Pending;
                    }
                    if item.title == task {
                        item.status = Status::Active;
                    }
                }
            }
            Change::Complete { task, evidence } => {
                let item = next
                    .phases
                    .iter_mut()
                    .flat_map(|phase| &mut phase.tasks)
                    .find(|item| item.title == task && item.status == Status::Active)
                    .ok_or_else(invalid)?;
                item.status = Status::Completed;
                item.evidence = Some(evidence);
            }
            Change::Drop { task, reason } => {
                let item = next
                    .phases
                    .iter_mut()
                    .flat_map(|phase| &mut phase.tasks)
                    .find(|item| {
                        item.title == task
                            && matches!(item.status, Status::Pending | Status::Active)
                    })
                    .ok_or_else(invalid)?;
                item.status = Status::Dropped;
                item.evidence = Some(reason);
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
