use crate::{config::Config, lsp::Lsp};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use spore_agent::Tool;
use spore_models::ToolDefinition;
use spore_policy::{ExecutionEnvironment, ExecutionError};
use std::{collections::BTreeSet, path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub configuration: String,
    pub server: String,
    pub language: String,
}

pub(crate) fn wrap(config: &Config, tools: Vec<Arc<dyn Tool>>) -> Vec<Arc<dyn Tool>> {
    tools
        .into_iter()
        .map(|inner| {
            if !config.post_edit_diagnostics.is_empty()
                && matches!(inner.definition().name.as_str(), "write" | "edit")
            {
                Arc::new(Diagnostics {
                    inner,
                    config: config.clone(),
                }) as Arc<dyn Tool>
            } else {
                inner
            }
        })
        .collect()
}

struct Diagnostics {
    inner: Arc<dyn Tool>,
    config: Config,
}
struct Collected {
    items: Vec<Value>,
    warning: Option<String>,
}
impl Diagnostics {
    async fn collect(
        &self,
        server: &Server,
        path: &str,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<Collected, ExecutionError> {
        spore_policy::ToolPolicy::new(self.config.mode, self.config.tools.clone())
            .authorize("lsp", false, &cancel)?;
        let output = Lsp::new(self.config.clone())
            .execute(
                json!({
                    "configuration":server.configuration,"server":server.server,"path":path,
                    "language":server.language,"action":"diagnostics"
                }),
                environment,
                cancel,
            )
            .await?;
        let output: Value = serde_json::from_str(&output).map_err(|error| {
            ExecutionError::Failed(format!("invalid diagnostic response: {error}"))
        })?;
        let result = &output["result"];
        let items = result
            .as_array()
            .or_else(|| result["items"].as_array())
            .ok_or_else(|| {
                ExecutionError::Failed("language server did not return full diagnostics".into())
            })?;
        if items.len() > 200 {
            return Err(ExecutionError::Failed(
                "diagnostic count exceeds 200".into(),
            ));
        }
        for item in items {
            if !item["message"].is_string() || !item["range"].is_object() {
                return Err(ExecutionError::Failed("invalid diagnostic item".into()));
            }
        }
        let warning = output["server_stderr"]
            .as_str()
            .filter(|stderr| !stderr.is_empty())
            .map(str::to_owned);
        Ok(Collected {
            items: items.clone(),
            warning,
        })
    }
}

#[async_trait]
impl Tool for Diagnostics {
    fn reset_session(&self) {
        self.inner.reset_session();
    }
    fn definition(&self) -> ToolDefinition {
        self.inner.definition()
    }
    fn read_only(&self) -> bool {
        self.inner.read_only()
    }
    fn prompt_snippet(&self) -> Option<&'static str> {
        self.inner.prompt_snippet()
    }
    async fn execute(
        &self,
        arguments: Value,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        let batch = arguments.get("files").and_then(Value::as_array);
        let paths: Vec<_> = match batch {
            Some(files) => files
                .iter()
                .filter_map(|file| file.get("path").and_then(Value::as_str))
                .collect(),
            None => arguments
                .get("path")
                .and_then(Value::as_str)
                .into_iter()
                .collect(),
        };
        let mut seen = BTreeSet::new();
        let mut baselines = Vec::new();
        for path in paths {
            let server = Path::new(path)
                .extension()
                .and_then(|extension| extension.to_str())
                .and_then(|extension| self.config.post_edit_diagnostics.get(extension));
            if let Some(server) = server
                && seen.insert(path)
            {
                let baseline = self
                    .collect(server, path, environment, cancel.clone())
                    .await;
                baselines.push((path.to_owned(), server, baseline));
            }
        }
        let is_batch = batch.is_some();
        if baselines.is_empty() {
            return self.inner.execute(arguments, environment, cancel).await;
        }
        if cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        // The mutation runs exactly once. Diagnostic errors below never change its outcome.
        let written = self
            .inner
            .execute(arguments, environment, cancel.clone())
            .await?;
        // Preserve the original mutation error (including partial-write details) above.
        let mut reports = Vec::new();
        for (path, server, baseline) in baselines {
            let mut report = match self
                .collect(server, &path, environment, cancel.clone())
                .await
            {
                Ok(Collected {
                    items: current,
                    warning,
                }) => {
                    let (known, baseline_error) = match baseline {
                        Ok(Collected { items, .. }) => (
                            Some(
                                items
                                    .into_iter()
                                    .map(|item| item.to_string())
                                    .collect::<BTreeSet<_>>(),
                            ),
                            None,
                        ),
                        Err(error) => (None, Some(error.to_string())),
                    };
                    let mut added = Vec::new();
                    let mut existing = 0;
                    let mut unclassified = Vec::new();
                    for item in current {
                        match &known {
                            Some(known) if known.contains(&item.to_string()) => existing += 1,
                            Some(_) => added.push(item),
                            None => unclassified.push(item),
                        }
                    }
                    let mut report = json!({"write_succeeded":true,"new":added,"existing_count":existing,"unclassified":unclassified,"baseline_error":baseline_error});
                    if let Some(warning) = warning {
                        report["diagnostics_warning"] = json!(warning);
                    }
                    report
                }
                Err(error) => {
                    json!({"write_succeeded":true,"diagnostics_unavailable":error.to_string()})
                }
            };
            if is_batch {
                report["path"] = json!(path);
            }
            reports.push(report);
        }
        let report = if is_batch {
            json!({"write_succeeded":true,"files":reports})
        } else {
            reports.pop().expect("one configured file")
        };
        let report = report.to_string();
        let report = if report.len() > 12_000 {
            json!({"write_succeeded":true,"diagnostics_unavailable":"diagnostic report exceeds 12000 bytes; use the explicit LSP tool"}).to_string()
        } else {
            report
        };
        Ok(format!("{written}\n[diagnostics]\n{report}"))
    }
}

#[cfg(test)]
mod tests;
