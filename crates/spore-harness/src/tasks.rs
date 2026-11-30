//! Durable task metadata is separate from conversation history and tool authority.
mod storage;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use spore_agent::Tool;
use spore_models::ToolDefinition;
use spore_policy::{ExecutionEnvironment, ExecutionError};
use spore_protocol::tasks::{Board, Update};
use std::{
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    board: Board,
    previous: Option<(u64, String)>,
}
pub(crate) struct Selected {
    saved: Saved,
    storage: storage::Storage,
    failed: bool,
}
struct Inner {
    selected: Mutex<Selected>,
    root: PathBuf,
    changed: watch::Sender<Board>,
}
#[derive(Clone)]
pub struct Tasks(Arc<Inner>);
impl Tasks {
    pub fn open(root: PathBuf, session: &str) -> io::Result<Self> {
        let (storage, saved) = storage::Storage::open(&root, session)?;
        let (changed, _) = watch::channel(saved.board.clone());
        Ok(Self(Arc::new(Inner {
            selected: Mutex::new(Selected {
                saved,
                storage,
                failed: false,
            }),
            root,
            changed,
        })))
    }
    pub fn subscribe(&self) -> watch::Receiver<Board> {
        self.0.changed.subscribe()
    }
    pub(crate) fn prepare(&self, session: &str) -> io::Result<Selected> {
        let (storage, saved) = storage::Storage::open(&self.0.root, session)?;
        Ok(Selected {
            saved,
            storage,
            failed: false,
        })
    }
    pub fn select(&self, session: &str) -> io::Result<()> {
        self.commit(self.prepare(session)?)
    }
    pub(crate) fn commit(&self, next: Selected) -> io::Result<()> {
        let mut selected = self
            .0
            .selected
            .lock()
            .map_err(|_| io::Error::other("task owner lock failed"))?;
        *selected = next;
        self.0.changed.send_replace(selected.saved.board.clone());
        Ok(())
    }
    pub fn read(&self, session: &str) -> io::Result<Board> {
        let selected = self
            .0
            .selected
            .lock()
            .map_err(|_| io::Error::other("task owner lock failed"))?;
        if selected.failed {
            return Err(io::Error::other(
                "task storage failed; reopen the session to inspect durable state",
            ));
        }
        if selected.saved.board.session_id != session {
            return Err(io::Error::other("stale task session identity"));
        }
        Ok(selected.saved.board.clone())
    }
    pub fn update(&self, update: Update) -> io::Result<Board> {
        update.validate().map_err(io::Error::other)?;
        let signature = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&update).map_err(io::Error::other)?)
        );
        let mut selected = self
            .0
            .selected
            .lock()
            .map_err(|_| io::Error::other("task owner lock failed"))?;
        if selected.failed {
            return Err(io::Error::other(
                "task storage failed; no further updates are safe",
            ));
        }
        if selected.saved.board.session_id != update.session {
            return Err(io::Error::other("stale task session identity"));
        }
        if selected.saved.previous.as_ref() == Some(&(update.revision, signature.clone())) {
            return Ok(selected.saved.board.clone());
        }
        if update.revision != selected.saved.board.revision {
            return Err(io::Error::other(
                "task revision changed; read the current board before retrying",
            ));
        }
        let board = selected
            .saved
            .board
            .apply(update.change)
            .map_err(io::Error::other)?;
        let saved = Saved {
            board: board.clone(),
            previous: Some((update.revision, signature)),
        };
        if let Err(error) = selected.storage.save(&saved) {
            selected.failed = true;
            return Err(error);
        }
        selected.saved = saved;
        self.0.changed.send_replace(board.clone());
        Ok(board)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    session: String,
    revision: Option<u64>,
    change: Option<spore_protocol::tasks::Change>,
}
#[async_trait]
impl Tool for Tasks {
    fn definition(&self) -> ToolDefinition {
        let session = self.0.changed.borrow().session_id.clone();
        ToolDefinition {
            name: "todo".into(),
            description: format!(
                "Read or update the durable phased task board for session {session}. Supply session only to read. To update, supply the last revision and a change. Operations: init(phases of name/tasks), append(phase/tasks), start(task), complete(task/evidence), drop(task/reason). Task titles are unique identities. One task is active. Completed evidence is retained. Metadata cannot grant execution authority."
            ),
            parameters: json!({"type":"object","additionalProperties":false,"required":["session"],"properties":{"session":{"type":"string"},"revision":{"type":"integer","minimum":0},"change":{"type":"object","description":"Strict tagged change: op=init|append|start|complete|drop with the documented operation fields."}}}),
        }
    }
    fn read_only(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        arguments: Value,
        _: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        if cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        let args: Arguments = serde_json::from_value(arguments)
            .map_err(|error| ExecutionError::Denied(error.to_string()))?;
        let board = match (args.revision, args.change) {
            (None, None) => self.read(&args.session)?,
            (Some(revision), Some(change)) => self.update(Update {
                session: args.session,
                revision,
                change,
            })?,
            _ => {
                return Err(ExecutionError::Denied(
                    "task updates require both revision and change".into(),
                ));
            }
        };
        serde_json::to_string(&board).map_err(|error| ExecutionError::Failed(error.to_string()))
    }
}
