//! Optional browser tool. The adapter comes from a reviewed project command, and the whole
//! scripted session runs inside the sandbox.
use crate::config::Config;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use spore_agent::Tool;
use spore_models::ToolDefinition;
use spore_policy::{ExecutionEnvironment, ExecutionError, Operation, browser};
use std::path::Path;
use tokio_util::sync::CancellationToken;

/// Commands that a scripted session may send. Upload and download are separate entries.
pub const ALLOWED_COMMANDS: [&str; 8] = browser::ALLOWED_COMMANDS;
pub const MAX_COMMANDS: usize = browser::MAX_COMMANDS;
pub const MAX_TIMEOUT_MS: u64 = browser::MAX_TIMEOUT_MS;

pub struct Browser {
    config: Config,
}
impl Browser {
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
    adapter: String,
    commands: Vec<Value>,
    #[serde(default = "default_timeout")]
    timeout_ms: u64,
}
fn default_timeout() -> u64 {
    10_000
}

fn validate_commands(commands: &[Value]) -> Result<(), String> {
    if commands.is_empty() || commands.len() > MAX_COMMANDS {
        return Err("browser session needs 1 to 16 commands".into());
    }
    for command in commands {
        validate_command(command)?;
    }
    Ok(())
}

fn validate_command(command: &Value) -> Result<(), String> {
    let name = command["command"]
        .as_str()
        .ok_or("each browser command needs a name")?;
    if !ALLOWED_COMMANDS.contains(&name) {
        return Err(format!("browser command {name} is not allowed"));
    }
    for key in command
        .as_object()
        .map(|object| object.keys())
        .into_iter()
        .flatten()
    {
        if !matches!(
            key.as_str(),
            "command" | "url" | "selector" | "text" | "path" | "milliseconds"
        ) {
            return Err(format!("browser command field {key} is not allowed"));
        }
    }
    validate_command_fields(command, name)
}

fn validate_command_fields(command: &Value, name: &str) -> Result<(), String> {
    if name == "navigate" && command["url"].as_str().is_none_or(str::is_empty) {
        return Err("navigate needs a URL".into());
    }
    if matches!(name, "click" | "type") && command["selector"].as_str().is_none_or(str::is_empty) {
        return Err(format!("{name} needs a selector"));
    }
    if name == "type"
        && command["text"]
            .as_str()
            .is_none_or(|text| text.len() > browser::MAX_TEXT_CHARS)
    {
        return Err("type needs text of at most 4096 characters".into());
    }
    validate_output_command_fields(command, name)
}

fn validate_output_command_fields(command: &Value, name: &str) -> Result<(), String> {
    if name == "evaluate"
        && command["text"]
            .as_str()
            .is_none_or(|text| text.trim().is_empty() || text.len() > browser::MAX_TEXT_CHARS)
    {
        return Err("evaluate needs an expression of 1 to 4096 characters".into());
    }
    if name == "screenshot"
        && command["path"]
            .as_str()
            .is_none_or(|path| path.is_empty() || path.len() > 1024)
    {
        return Err("screenshot needs a path".into());
    }
    if name == "wait"
        && command["milliseconds"]
            .as_u64()
            .is_none_or(|milliseconds| milliseconds > 10_000)
    {
        return Err("wait needs 0 to 10000 milliseconds".into());
    }
    Ok(())
}

#[async_trait]
impl Tool for Browser {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser".into(),
            description: "Optional scripted browser session. The adapter must be a reviewed project command. Each call starts a fresh bounded adapter inside the sandbox and sends the listed commands in order. Evaluation is code execution and needs ACT permission. One call cannot continue a previous browser session, and each call starts with a clean profile.".into(),
            parameters: json!({"type":"object","additionalProperties":false,"required":["adapter","commands"],"properties":{
                "configuration":{"type":"string"},
                "adapter":{"type":"string"},
                "timeout_ms":{"type":"integer","minimum":1,"maximum":MAX_TIMEOUT_MS},
                "commands":{"type":"array","minItems":1,"maxItems":MAX_COMMANDS,"items":{
                    "type":"object","additionalProperties":false,"required":["command"],
                    "properties":{"command":{"type":"string","enum":ALLOWED_COMMANDS},
                    "url":{"type":"string","maxLength":2048},
                    "selector":{"type":"string","maxLength":512},
                    "text":{"type":"string","maxLength":4096},
                    "path":{"type":"string","maxLength":1024},
                    "milliseconds":{"type":"integer","minimum":0,"maximum":10000}}}}}}),
        }
    }
    // A browser session can run page code and write files, so this is never read-only.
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
        validate_commands(&arguments.commands).map_err(ExecutionError::Denied)?;
        if arguments.timeout_ms == 0 || arguments.timeout_ms > MAX_TIMEOUT_MS {
            return Err(ExecutionError::Denied(
                "browser timeout must be 1 through 60000 milliseconds".into(),
            ));
        }
        let command = self
            .config
            .project_command(
                Path::new(&arguments.configuration),
                "browser",
                &arguments.adapter,
            )
            .map_err(|error| ExecutionError::Denied(error.to_string()))?;
        let output = environment
            .execute(
                Operation::Browser {
                    program: command.program().to_string_lossy().into_owned(),
                    arguments: command.arguments().to_vec(),
                    commands: arguments.commands,
                    timeout_ms: arguments.timeout_ms,
                },
                cancel,
            )
            .await?;
        // Page text is untrusted input. Label it so a model cannot confuse it with host text.
        let parsed: Value = serde_json::from_str(&output.stdout)
            .map_err(|error| ExecutionError::Failed(error.to_string()))?;
        Ok(json!({
            "source": "untrusted browser adapter output",
            "answer": parsed,
        })
        .to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_reviewed_commands_and_bounded_fields_are_accepted() {
        assert!(validate_commands(&[json!({"command":"read"})]).is_ok());
        assert!(
            validate_commands(&[json!({"command":"navigate","url":"https://example.test/"})])
                .is_ok()
        );
        for bad in [
            json!({"command":"upload"}),
            json!({"command":"download"}),
            json!({"command":"navigate"}),
            json!({"command":"click"}),
            json!({"command":"type","selector":"#name"}),
            json!({"command":"evaluate"}),
            json!({"command":"evaluate","text":"   "}),
            json!({"command":"screenshot"}),
            json!({"command":"wait","milliseconds":10001}),
            json!({"command":"read","script":"x"}),
            json!({"arguments":{}}),
        ] {
            assert!(
                validate_commands(std::slice::from_ref(&bad)).is_err(),
                "{bad}"
            );
        }
        assert!(validate_commands(&[]).is_err());
        assert!(validate_commands(&vec![json!({"command":"read"}); MAX_COMMANDS + 1]).is_err());
    }
}
