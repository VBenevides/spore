//! User shell work has its own lifecycle and no conversation journal.
use serde_json::Value;
use spore_agent::{Agent, AgentError, AgentEvent, SessionStore, Turn};
use spore_protocol::EventKind;
use std::{io, sync::Arc};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct ExecStore(Vec<Value>);
impl SessionStore for ExecStore {
    fn append(&mut self, value: Value) -> io::Result<()> {
        self.0.push(value);
        Ok(())
    }
    fn records(&self) -> &[Value] {
        &self.0
    }
}

pub async fn run(
    id: String,
    agent: Arc<Agent>,
    command: &str,
    events: mpsc::Sender<EventKind>,
    cancel: CancellationToken,
) -> Result<String, AgentError> {
    events
        .send(EventKind::ExecStarted {
            id: id.clone(),
            command: command.into(),
        })
        .await
        .map_err(|_| spore_models::ModelError::Cancelled)?;
    let (tx, mut rx) = mpsc::channel(32);
    let mut store = ExecStore::default();
    let mut history = Vec::new();
    let run = agent.exec(
        command,
        Turn {
            system: "",
            prompt: "",
            history: &mut history,
            store: &mut store,
        },
        &tx,
        cancel,
    );
    tokio::pin!(run);
    let outcome = loop {
        tokio::select! {
            outcome = &mut run => break outcome,
            Some(event) = rx.recv() => {
                if let AgentEvent::ApprovalRequested { request } = event {
                    let kind = match serde_json::from_value(request) {
                        Ok(request) => EventKind::ToolApprovalRequested { request },
                        Err(_) => EventKind::Notice { message: "approval request was malformed".into() },
                    };
                    events.send(kind).await.map_err(|_| spore_models::ModelError::Cancelled)?;
                }
            }
        }
    };
    let (output, is_error) = match &outcome {
        Ok(output) => (output.clone(), false),
        Err(error) => (error.to_string(), true),
    };
    events
        .send(EventKind::ExecFinished {
            id,
            output,
            is_error,
        })
        .await
        .map_err(|_| spore_models::ModelError::Cancelled)?;
    outcome
}
