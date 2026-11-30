//! Questions carry user answers only. They cannot mint execution grants.
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use spore_agent::Tool;
use spore_models::ToolDefinition;
use spore_policy::{ExecutionEnvironment, ExecutionError};
use spore_protocol::{Question, QuestionAnswer};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

static NEXT: AtomicU64 = AtomicU64::new(1);
struct Pending {
    question: Question,
    answer: oneshot::Sender<QuestionAnswer>,
}
struct State {
    session: String,
    pending: Option<Pending>,
}
struct Inner {
    state: Mutex<State>,
    changed: watch::Sender<(String, Option<Question>)>,
}
#[derive(Clone)]
pub struct Questions(Arc<Inner>);
struct Cleanup {
    questions: Questions,
    id: String,
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Ok(mut state) = self.questions.0.state.lock()
            && state
                .pending
                .as_ref()
                .is_some_and(|pending| pending.question.id == self.id)
        {
            state.pending.take();
            self.questions
                .0
                .changed
                .send_replace((state.session.clone(), None));
        }
    }
}
impl Questions {
    pub fn new(session: &str) -> Self {
        let (changed, _) = watch::channel((session.into(), None));
        Self(Arc::new(Inner {
            state: Mutex::new(State {
                session: session.into(),
                pending: None,
            }),
            changed,
        }))
    }
    pub fn subscribe(&self) -> watch::Receiver<(String, Option<Question>)> {
        self.0.changed.subscribe()
    }
    pub fn select(&self, session: &str) -> Result<(), ExecutionError> {
        let mut state = self
            .0
            .state
            .lock()
            .map_err(|_| ExecutionError::Failed("question owner lock failed".into()))?;
        let had_question = state.pending.take().is_some();
        state.session = session.into();
        if had_question {
            self.0.changed.send_replace((session.into(), None));
        }
        Ok(())
    }
    pub fn close(&self) -> Result<(), ExecutionError> {
        let mut state = self
            .0
            .state
            .lock()
            .map_err(|_| ExecutionError::Failed("question owner lock failed".into()))?;
        if state.pending.take().is_some() {
            self.0.changed.send_replace((state.session.clone(), None));
        }
        Ok(())
    }
    pub fn answer(&self, answer: QuestionAnswer) -> Result<(), ExecutionError> {
        answer
            .validate()
            .map_err(|error| ExecutionError::Denied(error.to_string()))?;
        let mut state = self
            .0
            .state
            .lock()
            .map_err(|_| ExecutionError::Failed("question owner lock failed".into()))?;
        let pending = state
            .pending
            .as_ref()
            .ok_or_else(|| ExecutionError::Denied("no question is pending".into()))?;
        if answer.session != state.session || answer.question_id != pending.question.id {
            return Err(ExecutionError::Denied("stale question identity".into()));
        }
        if !answer.cancel
            && (answer.selections.is_empty() && answer.custom.is_none()
                || (!pending.question.multiple
                    && answer.selections.len() + usize::from(answer.custom.is_some()) != 1)
                || (answer.custom.is_some() && !pending.question.allow_custom)
                || answer
                    .selections
                    .iter()
                    .any(|index| *index >= pending.question.options.len()))
        {
            return Err(ExecutionError::Denied(
                "answer does not match the question choices".into(),
            ));
        }
        let pending = state.pending.take().expect("validated pending question");
        self.0.changed.send_replace((state.session.clone(), None));
        pending
            .answer
            .send(answer)
            .map_err(|_| ExecutionError::Denied("question is no longer active".into()))
    }
    async fn ask(
        &self,
        args: Arguments,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        if cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        let _legacy_allow_custom = args.allow_custom;
        let (answer, receive) = oneshot::channel();
        let question = {
            let mut state = self
                .0
                .state
                .lock()
                .map_err(|_| ExecutionError::Failed("question owner lock failed".into()))?;
            if state.pending.is_some() {
                return Err(ExecutionError::Denied("another question is pending".into()));
            }
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|error| ExecutionError::Failed(error.to_string()))?
                .as_nanos();
            let question = Question {
                id: format!(
                    "q-{}-{timestamp}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ),
                session_id: state.session.clone(),
                text: args.question,
                options: args.options,
                multiple: args.multiple,
                // The custom/free-text answer is always the final option.
                allow_custom: true,
            };
            question
                .validate()
                .map_err(|error| ExecutionError::Denied(error.to_string()))?;
            state.pending = Some(Pending {
                question: question.clone(),
                answer,
            });
            self.0
                .changed
                .send_replace((state.session.clone(), Some(question.clone())));
            question
        };
        let _cleanup = Cleanup {
            questions: self.clone(),
            id: question.id,
        };
        let answer = tokio::select! {
            result = receive => result.map_err(|_| ExecutionError::Cancelled)?,
            _ = cancel.cancelled() => return Err(ExecutionError::Cancelled),
            _ = tokio::time::sleep(std::time::Duration::from_secs(300)) => return Err(ExecutionError::Failed("question timed out after 300 seconds".into())),
        };
        let selected = answer
            .selections
            .iter()
            .map(|index| {
                question
                    .options
                    .get(*index)
                    .ok_or_else(|| ExecutionError::Denied("answer index out of range".into()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(
            json!({"cancelled":answer.cancel,"selected":selected,"custom":answer.custom})
                .to_string(),
        )
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    question: String,
    options: Vec<String>,
    #[serde(default)]
    multiple: bool,
    // Legacy clients may still send this; custom answers are always allowed.
    #[serde(default)]
    allow_custom: bool,
}
#[async_trait]
impl Tool for Questions {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition { name: "ask_user_question".into(), description: "Ask the user to select explicit choices or give a free-form custom answer. A custom answer is always offered as the final option. One pending question, with a five-minute deadline. Answers do not grant execution permission.".into(), parameters: json!({"type":"object","additionalProperties":false,"required":["question","options"],"properties":{"question":{"type":"string","maxLength":2000},"options":{"type":"array","minItems":1,"maxItems":8,"items":{"type":"string","maxLength":256}},"multiple":{"type":"boolean"}}}) }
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
        let arguments = serde_json::from_value(arguments)
            .map_err(|error| ExecutionError::Denied(error.to_string()))?;
        self.ask(arguments, cancel).await
    }
}
