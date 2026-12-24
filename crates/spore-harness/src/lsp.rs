use crate::config::Config;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use spore_agent::Tool;
use spore_models::ToolDefinition;
use spore_policy::{ExecutionEnvironment, ExecutionError, LspAction, Operation};
use std::path::Path;
use tokio_util::sync::CancellationToken;

const MAX_QUERY_BYTES: usize = 256;
const MAX_NEW_NAME_BYTES: usize = 256;

pub struct Lsp {
    config: Config,
}
impl Lsp {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

fn default_configuration() -> String {
    ".spore/commands.json".into()
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    #[serde(default = "default_configuration")]
    configuration: String,
    server: String,
    path: String,
    language: String,
    action: LspAction,
    #[serde(default)]
    line: u32,
    #[serde(default)]
    character: u32,
    #[serde(default)]
    query: String,
    #[serde(default)]
    new_name: String,
}

impl Arguments {
    fn validate(&self) -> Result<(), ExecutionError> {
        match self.action {
            LspAction::Rename => {
                if self.new_name.is_empty()
                    || self.new_name.trim() != self.new_name
                    || self.new_name.len() > MAX_NEW_NAME_BYTES
                    || self.new_name.chars().any(char::is_control)
                {
                    return Err(ExecutionError::Denied(
                        "rename requires a trimmed new_name of 1-256 bytes without control characters"
                            .into(),
                    ));
                }
                if !self.query.is_empty() {
                    return Err(ExecutionError::Denied(
                        "query is only valid for workspace_symbols".into(),
                    ));
                }
            }
            LspAction::WorkspaceSymbols => {
                if self.query.is_empty()
                    || self.query.trim() != self.query
                    || self.query.len() > MAX_QUERY_BYTES
                    || self.query.chars().any(char::is_control)
                {
                    return Err(ExecutionError::Denied(
                        "workspace_symbols requires a trimmed query of 1-256 bytes without control characters"
                            .into(),
                    ));
                }
                if !self.new_name.is_empty() {
                    return Err(ExecutionError::Denied(
                        "new_name is only valid for rename".into(),
                    ));
                }
            }
            _ => {
                if !self.query.is_empty() {
                    return Err(ExecutionError::Denied(
                        "query is only valid for workspace_symbols".into(),
                    ));
                }
                if !self.new_name.is_empty() {
                    return Err(ExecutionError::Denied(
                        "new_name is only valid for rename".into(),
                    ));
                }
            }
        }
        Ok(())
    }
}

#[async_trait]
impl Tool for Lsp {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "lsp".into(),
            description: "Bounded LSP code intelligence. Actions: definition, references, hover, document_symbols (alias symbols), diagnostics, implementation, type_definition, signature_help, workspace_symbols (query), formatting, and rename (new_name). Requires a reviewed project command and execution permission. Positions use zero-based UTF-16 units. Requests in one environment reuse a bounded language server per workspace and command until an idle timeout or environment shutdown, and every request sends current disk text. formatting returns edits only. rename is a preview: it validates new_name and workspace-relative file paths, returns a bounded change map, and never applies edits; file writes remain a separate reviewed verified-edit action. Results are capped and rejected when oversized or malformed.".into(),
            parameters: json!({"type":"object","additionalProperties":false,"required":["server","path","language","action"],"properties":{
                "configuration":{"type":"string"},"server":{"type":"string"},"path":{"type":"string"},"language":{"type":"string"},
                "action":{"type":"string","enum":["definition","references","hover","symbols","document_symbols","diagnostics","implementation","type_definition","signature_help","workspace_symbols","formatting","rename"]},
                "line":{"type":"integer","minimum":0},"character":{"type":"integer","minimum":0},
                "query":{"type":"string","description":"workspace_symbols query; 1-256 bytes, no control characters"},
                "new_name":{"type":"string","description":"rename preview identifier; 1-256 bytes, no control characters"}}}),
        }
    }
    // A language-server process can run builds or mutate files. Trust is not a grant.
    fn read_only(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        arguments: Value,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        let arguments: Arguments = serde_json::from_value(arguments)
            .map_err(|error| ExecutionError::Denied(error.to_string()))?;
        arguments.validate()?;
        let command = self.config.project_command(
            Path::new(&arguments.configuration),
            "lsp",
            &arguments.server,
        )?;
        let output = environment
            .execute(
                Operation::Lsp {
                    path: arguments.path,
                    program: command.program().into(),
                    arguments: command.arguments().to_vec(),
                    language: arguments.language,
                    action: arguments.action,
                    line: arguments.line,
                    character: arguments.character,
                    query: arguments.query,
                    new_name: arguments.new_name,
                },
                cancel,
            )
            .await?;
        if output.exit_code != 0 {
            return Err(ExecutionError::Failed(format!(
                "language server failed: {}",
                output.stderr
            )));
        }
        if !output.stderr.is_empty() {
            let mut result: Value = serde_json::from_str(&output.stdout)
                .map_err(|error| ExecutionError::Failed(format!("invalid LSP output: {error}")))?;
            result["server_stderr"] = json!(output.stderr);
            return Ok(result.to_string());
        }
        Ok(output.stdout)
    }
}
