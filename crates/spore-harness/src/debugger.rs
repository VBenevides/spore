//! Optional debugger tool. The adapter comes from a reviewed project command, and the whole
//! scripted exchange runs inside the sandbox.
use crate::config::Config;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use spore_agent::Tool;
use spore_models::ToolDefinition;
use spore_policy::{ExecutionEnvironment, ExecutionError, Operation};
use std::path::Path;
use tokio_util::sync::CancellationToken;

/// Commands that a scripted session may send. Evaluation and attachment are separate entries.
pub const ALLOWED_COMMANDS: [&str; 16] = [
    "initialize",
    "launch",
    "attach",
    "setBreakpoints",
    "setExceptionBreakpoints",
    "configurationDone",
    "threads",
    "stackTrace",
    "scopes",
    "variables",
    "continue",
    "next",
    "stepIn",
    "stepOut",
    "disconnect",
    "evaluate",
];
pub const MAX_REQUESTS: usize = 24;
pub const MAX_TIMEOUT_MS: u64 = spore_policy::MAX_COMMAND_TIMEOUT_MS;

pub struct Debugger {
    config: Config,
}
impl Debugger {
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
    requests: Vec<Value>,
    #[serde(default = "default_timeout")]
    timeout_ms: u64,
}
fn default_timeout() -> u64 {
    10_000
}

fn validate_requests(requests: &[Value]) -> Result<(), String> {
    if requests.is_empty() || requests.len() > MAX_REQUESTS {
        return Err("debug session needs 1 to 24 requests".into());
    }
    for request in requests {
        let command = request["command"]
            .as_str()
            .ok_or("each debug request needs a command")?;
        if !ALLOWED_COMMANDS.contains(&command) {
            return Err(format!("debug command {command} is not allowed"));
        }
        if let Some(arguments) = request.get("arguments")
            && !arguments.is_object()
            && !arguments.is_null()
        {
            return Err("debug request arguments must be an object".into());
        }
        if command == "evaluate"
            && request["arguments"]["expression"]
                .as_str()
                .is_none_or(|expression| expression.trim().is_empty() || expression.len() > 4096)
        {
            return Err("evaluate needs an expression of 1 to 4096 characters".into());
        }
    }
    Ok(())
}

#[async_trait]
impl Tool for Debugger {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "debugger".into(),
            description: "Optional scripted Debug Adapter Protocol session. The adapter must be a reviewed project command. Each call starts a fresh bounded adapter inside the sandbox and sends the listed requests in order. Evaluation is code execution and needs ACT permission. One call cannot continue a previous adapter session.".into(),
            parameters: json!({"type":"object","additionalProperties":false,"required":["adapter","requests"],"properties":{
                "configuration":{"type":"string"},
                "adapter":{"type":"string"},
                "timeout_ms":{"type":"integer","minimum":1,"maximum":MAX_TIMEOUT_MS},
                "requests":{"type":"array","minItems":1,"maxItems":MAX_REQUESTS,"items":{
                    "type":"object","additionalProperties":false,"required":["command"],
                    "properties":{"command":{"type":"string","enum":ALLOWED_COMMANDS},
                    "arguments":{"type":"object"}}}}}}),
        }
    }
    // A debug adapter can start a target process, so this is never a read-only tool.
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
        validate_requests(&arguments.requests).map_err(ExecutionError::Denied)?;
        if arguments.timeout_ms == 0 || arguments.timeout_ms > MAX_TIMEOUT_MS {
            return Err(ExecutionError::Denied(
                "debug timeout must be 1 through 60000 milliseconds".into(),
            ));
        }
        let command = self
            .config
            .project_command(
                Path::new(&arguments.configuration),
                "debug",
                &arguments.adapter,
            )
            .map_err(|error| ExecutionError::Denied(error.to_string()))?;
        let output = environment
            .execute(
                Operation::Debug {
                    program: command.program().to_string_lossy().into_owned(),
                    arguments: command.arguments().to_vec(),
                    requests: arguments.requests,
                    timeout_ms: arguments.timeout_ms,
                },
                cancel,
            )
            .await?;
        Ok(output.stdout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_reviewed_commands_and_bounded_requests_are_accepted() {
        assert!(validate_requests(&[json!({"command":"threads"})]).is_ok());
        for bad in [
            json!({"command":"runInTerminal"}),
            json!({"command":""}),
            json!({"arguments":{}}),
            json!({"command":"evaluate"}),
            json!({"command":"evaluate","arguments":{"expression":""}}),
            json!({"command":"threads","arguments":"text"}),
        ] {
            assert!(
                validate_requests(std::slice::from_ref(&bad)).is_err(),
                "{bad}"
            );
        }
        assert!(validate_requests(&[]).is_err());
        assert!(validate_requests(&vec![json!({"command":"threads"}); MAX_REQUESTS + 1]).is_err());
    }
}
