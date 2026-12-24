//! A bounded active-turn mailbox. Only the journal-owning loop applies input.
use crate::{AgentError, SessionStore};
use serde_json::Value;
use spore_models::Message;
use std::{collections::BTreeMap, sync::Mutex};

#[derive(Clone, Debug)]
pub struct Input {
    pub id: String,
    pub text: String,
}
#[derive(Default)]
struct State {
    turn: Option<String>,
    inputs: BTreeMap<String, (String, bool)>,
    order: Vec<String>,
}
#[derive(Default)]
pub struct Steering {
    state: Mutex<State>,
}
impl Steering {
    pub fn begin(&self, turn: &str) -> Result<(), AgentError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| AgentError::Stopped("steering mailbox lock failed".into()))?;
        if state.turn.is_some() {
            return Err(AgentError::Stopped(
                "steering mailbox already has an active turn".into(),
            ));
        }
        *state = State {
            turn: Some(turn.into()),
            ..Default::default()
        };
        Ok(())
    }
    pub fn queue(&self, turn: &str, input: Input) -> Result<bool, AgentError> {
        if input.id.is_empty()
            || input.id.len() > 64
            || !input
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
            || input.text.trim().is_empty()
            || input.text.len() > 8192
        {
            return Err(AgentError::Stopped("invalid bounded steering input".into()));
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| AgentError::Stopped("steering mailbox lock failed".into()))?;
        if state.turn.as_deref() != Some(turn) {
            return Err(AgentError::Stopped("stale steering turn identity".into()));
        }
        if let Some((text, applied)) = state.inputs.get(&input.id) {
            if text != &input.text {
                return Err(AgentError::Stopped(
                    "steering identity reused with different text".into(),
                ));
            }
            return Ok(*applied);
        }
        if state.inputs.len() >= 8 {
            return Err(AgentError::Stopped(
                "steering limit of eight inputs reached".into(),
            ));
        }
        state.order.push(input.id.clone());
        state.inputs.insert(input.id, (input.text, false));
        Ok(false)
    }
    pub fn finish(&self) -> Result<Vec<String>, AgentError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| AgentError::Stopped("steering mailbox lock failed".into()))?;
        let rejected = state
            .order
            .iter()
            .filter(|id| !state.inputs[*id].1)
            .cloned()
            .collect();
        *state = State::default();
        Ok(rejected)
    }
    pub(crate) fn pending(&self) -> Result<bool, AgentError> {
        let state = self
            .state
            .lock()
            .map_err(|_| AgentError::Stopped("steering mailbox lock failed".into()))?;
        Ok(state.inputs.values().any(|(_, applied)| !applied))
    }
    pub(crate) fn apply(
        &self,
        prompt_id: u64,
        store: &mut dyn SessionStore,
        history: &mut [Message],
    ) -> Result<Vec<Input>, AgentError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| AgentError::Stopped("steering mailbox lock failed".into()))?;
        let ids = state
            .order
            .iter()
            .filter(|id| !state.inputs[*id].1)
            .cloned()
            .collect::<Vec<_>>();
        let mut applied = Vec::new();
        for id in ids {
            let input = Input {
                text: state.inputs[&id].0.clone(),
                id,
            };
            let message = history
                .iter_mut()
                .rfind(|message| message.role == "user")
                .ok_or_else(|| AgentError::Stopped("steering lacks a current prompt".into()))?;
            store.append(serde_json::json!({"type":"steering","prompt_id":prompt_id,"id":input.id,"text":input.text}))?;
            append(message, &input.text);
            state
                .inputs
                .get_mut(&input.id)
                .expect("owned steering input")
                .1 = true;
            applied.push(input);
        }
        Ok(applied)
    }
}
pub fn append(message: &mut Message, text: &str) {
    message
        .text
        .push_str("\n\n[Additional input from the user during this interaction]\n");
    message.text.push_str(text);
}
pub fn validate_records(records: &[Value]) -> std::io::Result<()> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Record {
        #[serde(rename = "type")]
        kind: String,
        prompt_id: u64,
        id: String,
        text: String,
    }
    let mut prompt = None;
    let mut ended = false;
    let mut ids = std::collections::BTreeSet::new();
    for (index, record) in records.iter().enumerate() {
        if crate::journal::kind(record) == Some("message")
            && crate::journal::role(record) == Some("user")
        {
            prompt = Some(index as u64 + 1);
            ended = false;
            ids.clear();
        }
        if crate::journal::kind(record) == Some("interaction_timing") {
            ended = true;
        }
        if crate::journal::kind(record) != Some("steering") {
            continue;
        }
        let record: Record =
            serde_json::from_value(record.clone()).map_err(std::io::Error::other)?;
        if record.kind != "steering"
            || ended
            || Some(record.prompt_id) != prompt
            || record.id.is_empty()
            || record.id.len() > 64
            || !record
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
            || !ids.insert(record.id)
            || ids.len() > 8
            || record.text.trim().is_empty()
            || record.text.len() > 8192
        {
            return Err(std::io::Error::other(
                "invalid steering record; original journal retained",
            ));
        }
    }
    Ok(())
}
