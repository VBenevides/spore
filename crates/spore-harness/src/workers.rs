//! Session-scoped code workers. One persistent sandboxed runtime per worker name.
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use spore_agent::Tool;
use spore_models::ToolDefinition;
use spore_policy::{
    ExecutionEnvironment, ExecutionError,
    session::{self, CodeSession, Runtime},
};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

pub const MAX_WORKERS: usize = 8;
pub const MAX_WORKER_NAME_CHARS: usize = 32;

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_WORKER_NAME_CHARS
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

struct Entry {
    runtime: Runtime,
    session: Arc<dyn CodeSession>,
    cancel: CancellationToken,
}

/// Owns the live runtimes of one server process. A worker name selects one runtime.
pub struct Workers {
    environment: Arc<dyn ExecutionEnvironment>,
    entries: Mutex<HashMap<String, Entry>>,
    lifecycle: Mutex<()>,
}

impl Workers {
    pub fn new(environment: Arc<dyn ExecutionEnvironment>) -> Self {
        Self {
            environment,
            entries: Mutex::new(HashMap::new()),
            lifecycle: Mutex::new(()),
        }
    }

    async fn session(
        &self,
        name: &str,
        runtime: Runtime,
    ) -> Result<(Arc<dyn CodeSession>, CancellationToken), ExecutionError> {
        let _lifecycle = self.lifecycle.lock().await;
        {
            // The lock protects the map only. A sandbox start happens without it.
            let entries = self.entries.lock().await;
            if let Some(entry) = entries.get(name) {
                if entry.runtime != runtime {
                    return Err(ExecutionError::Denied(format!(
                        "worker {name} already uses the {} runtime",
                        entry.runtime.name()
                    )));
                }
                return Ok((entry.session.clone(), entry.cancel.clone()));
            }
            if entries.len() >= MAX_WORKERS {
                return Err(ExecutionError::Denied(format!(
                    "at most {MAX_WORKERS} code workers may be live at once"
                )));
            }
        }
        let session: Arc<dyn CodeSession> =
            Arc::from(self.environment.code_session(runtime).await.map_err(
                |error| match error {
                    ExecutionError::Denied(message) => ExecutionError::Denied(message),
                    other => ExecutionError::Failed(format!("code worker start failed: {other}")),
                },
            )?);
        let cancel = CancellationToken::new();
        self.entries.lock().await.insert(
            name.to_owned(),
            Entry {
                runtime,
                session: session.clone(),
                cancel: cancel.clone(),
            },
        );
        Ok((session, cancel))
    }

    pub async fn run(
        &self,
        name: &str,
        runtime: Runtime,
        code: &str,
        timeout_ms: u64,
        cancel: CancellationToken,
    ) -> Result<Value, ExecutionError> {
        if !valid_name(name) {
            return Err(ExecutionError::Denied(
                "worker name must be 1 to 32 lowercase letters, digits, underscores, or dashes"
                    .into(),
            ));
        }
        let (session, lifetime) = self.session(name, runtime).await?;
        let token = lifetime.child_token();
        let output = tokio::select! {
            result = session.run(code, timeout_ms, token.clone()) => result?,
            _ = cancel.cancelled() => {
                token.cancel();
                session.shutdown().await;
                return Err(ExecutionError::Cancelled);
            }
        };
        Ok(json!({
            "worker": name,
            "runtime": session.runtime(),
            "stdout": output.stdout,
            "stderr": output.stderr,
            "truncated": output.truncated,
        }))
    }

    pub async fn reset(&self, name: &str) -> Result<(), ExecutionError> {
        let _lifecycle = self.lifecycle.lock().await;
        if !valid_name(name) {
            return Err(ExecutionError::Denied("invalid worker name".into()));
        }
        let entry = self.entries.lock().await.remove(name);
        if let Some(entry) = entry {
            entry.cancel.cancel();
            entry.session.shutdown().await;
        }
        Ok(())
    }

    pub async fn status(&self, name: &str) -> Value {
        let entries = self.entries.lock().await;
        match entries.get(name) {
            Some(entry) => json!({"worker": name, "runtime": entry.runtime.name(), "live": true}),
            None => json!({"worker": name, "runtime": Value::Null, "live": false}),
        }
    }

    pub async fn shutdown(&self) {
        let _lifecycle = self.lifecycle.lock().await;
        let entries = std::mem::take(&mut *self.entries.lock().await);
        for entry in entries.values() {
            entry.cancel.cancel();
        }
        for entry in entries.into_values() {
            entry.session.shutdown().await;
        }
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Action {
    Run,
    Reset,
    Status,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    action: Action,
    #[serde(default = "default_worker")]
    worker: String,
    #[serde(default = "default_runtime")]
    runtime: String,
    #[serde(default)]
    code: String,
    #[serde(default = "default_timeout")]
    timeout_ms: u64,
}

fn default_worker() -> String {
    "main".into()
}
fn default_runtime() -> String {
    "python".into()
}
fn default_timeout() -> u64 {
    10_000
}

pub struct CodeWorker {
    workers: Arc<Workers>,
}
impl CodeWorker {
    pub fn new(workers: Arc<Workers>) -> Self {
        Self { workers }
    }
}

#[async_trait]
impl Tool for CodeWorker {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "code_worker".into(),
            description: "Optional persistent code worker. A named runtime keeps state between calls, for example variables, functions, and the working directory. The runtime is one reviewed option, sh or python, and it runs inside the selected sandbox. Each request is bounded in code size, output size, and time. Use reset to discard state. The worker belongs to this server process.".into(),
            parameters: json!({"type":"object","additionalProperties":false,"required":["action"],"properties":{
                "action":{"type":"string","enum":["run","reset","status"]},
                "worker":{"type":"string","minLength":1,"maxLength":MAX_WORKER_NAME_CHARS},
                "runtime":{"type":"string","enum":["sh","python"]},
                "code":{"type":"string","maxLength":session::MAX_CODE_BYTES},
                "timeout_ms":{"type":"integer","minimum":1,"maximum":session::MAX_TIMEOUT_MS}}}),
        }
    }
    // Code runs in a live process, so this is never a read-only tool.
    fn read_only(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        arguments: Value,
        _environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        let arguments: Arguments = serde_json::from_value(arguments)
            .map_err(|error| ExecutionError::Denied(error.to_string()))?;
        let name = arguments.worker;
        match arguments.action {
            Action::Status => Ok(self.workers.status(&name).await.to_string()),
            Action::Reset => {
                self.workers.reset(&name).await?;
                Ok(json!({"worker": name, "reset": true}).to_string())
            }
            Action::Run => {
                let runtime = Runtime::parse(&arguments.runtime)?;
                session::validate_timeout(arguments.timeout_ms)?;
                session::validate_code(&arguments.code)?;
                let value = self
                    .workers
                    .run(
                        &name,
                        runtime,
                        &arguments.code,
                        arguments.timeout_ms,
                        cancel,
                    )
                    .await?;
                Ok(value.to_string())
            }
        }
    }
}
