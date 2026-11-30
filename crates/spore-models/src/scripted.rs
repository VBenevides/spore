//! Deterministic provider fixture. It never opens a network connection.
use crate::{ModelError, ModelEvent, ModelInfo, Provider, Reply, Request};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, sync::Mutex, time::Duration};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    #[serde(default)]
    pub reply: Reply,
    #[serde(default)]
    pub deltas: Vec<String>,
    #[serde(default)]
    pub reasoning: String,
    #[serde(default)]
    pub error: Option<String>,
    /// Panic inside the provider call. Fixture-only: it exercises the server's
    /// panic barrier, so no reply is produced for this step.
    #[serde(default)]
    pub panic: Option<String>,
    #[serde(default)]
    pub delay_ms: u64,
}

pub struct ScriptedProvider {
    steps: Mutex<VecDeque<Step>>,
    requests: Mutex<Vec<Request>>,
}
impl ScriptedProvider {
    pub fn new(steps: Vec<Step>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
            requests: Mutex::new(vec![]),
        }
    }
    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().expect("script lock").clone()
    }
    pub fn assert_finished(&self) -> Result<(), ModelError> {
        let remaining = self.steps.lock().expect("script lock").len();
        if remaining == 0 {
            Ok(())
        } else {
            Err(ModelError::Invalid(format!(
                "{remaining} script steps remain"
            )))
        }
    }
}
#[async_trait]
impl Provider for ScriptedProvider {
    fn model(&self) -> ModelInfo {
        ModelInfo::default()
    }
    async fn stream(
        &self,
        request: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        self.requests.lock().expect("request lock").push(request);
        let mut step = self
            .steps
            .lock()
            .expect("script lock")
            .pop_front()
            .ok_or_else(|| {
                ModelError::Invalid("unexpected provider call; script exhausted".into())
            })?;
        if let Some(message) = step.panic {
            panic!("scripted provider panic: {message}");
        }
        tokio::select! {
            _ = cancel.cancelled() => return Err(ModelError::Cancelled),
            _ = tokio::time::sleep(Duration::from_millis(step.delay_ms)) => {}
        }
        if let Some(error) = step.error {
            return Err(ModelError::Provider(error));
        }
        tokio::select! {
            _ = cancel.cancelled() => return Err(ModelError::Cancelled),
            result = events.send(ModelEvent::FirstResponse) => { result.map_err(|_| ModelError::Cancelled)?; }
        }
        if !step.reasoning.is_empty() {
            tokio::select! {
                _ = cancel.cancelled() => return Err(ModelError::Cancelled),
                result = events.send(ModelEvent::ReasoningDelta(step.reasoning.clone())) => { result.map_err(|_| ModelError::Cancelled)?; }
            }
            step.reply.reasoning = step.reasoning.clone();
        }
        for delta in step.deltas {
            tokio::select! {
                _ = cancel.cancelled() => return Err(ModelError::Cancelled),
                result = events.send(ModelEvent::TextDelta(delta)) => { result.map_err(|_| ModelError::Cancelled)?; }
            }
        }
        Ok(step.reply)
    }
}
