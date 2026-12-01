//! Bounded browser automation. A reviewed adapter runs one scripted session inside the sandbox.
use crate::{ExecutionError, ExecutionOutput, ExecutionProfile, Operation};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncWriteExt, BufReader},
    process::{Child, Command},
};
use tokio_util::sync::CancellationToken;

pub const MAX_COMMANDS: usize = 16;
pub const MAX_LINE_BYTES: usize = 256 * 1024;
pub const MAX_ARGUMENTS: usize = 32;
pub const MAX_ARGUMENT_CHARS: usize = 1024;
pub const MAX_URL_CHARS: usize = 2048;
pub const MAX_SELECTOR_CHARS: usize = 512;
pub const MAX_TEXT_CHARS: usize = 4096;
pub const MAX_TIMEOUT_MS: u64 = crate::MAX_COMMAND_TIMEOUT_MS;

/// Actions that a browser session may send. Upload and download are separate reviewed entries.
pub const ALLOWED_COMMANDS: [&str; 8] = [
    "navigate",
    "read",
    "screenshot",
    "click",
    "type",
    "evaluate",
    "wait",
    "close",
];

fn valid_program(program: &str) -> bool {
    program.starts_with('/')
        && program.len() <= 1024
        && program
            .chars()
            .all(|c| c.is_ascii_graphic() && !"'\"$`;|&<>()".contains(c))
        && !program.split('/').any(|part| part == "..")
}

/// A URL is one scheme that this adapter may open, without credentials or whitespace.
fn validate_url(profile: &ExecutionProfile, url: &str) -> Result<(), ExecutionError> {
    if url.is_empty() || url.len() > MAX_URL_CHARS || url.contains(char::is_whitespace) {
        return Err(ExecutionError::Denied(
            "browser URL must be 1 to 2048 characters without whitespace".into(),
        ));
    }
    let (scheme, rest) = url.split_once("://").ok_or_else(|| {
        ExecutionError::Denied("browser URL needs an absolute http, https, or file scheme".into())
    })?;
    if !matches!(scheme, "http" | "https" | "file") {
        return Err(ExecutionError::Denied(
            "browser URL scheme must be http, https, or file".into(),
        ));
    }
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.contains('@') || authority.contains('\\') {
        return Err(ExecutionError::Denied(
            "browser URL cannot carry credentials".into(),
        ));
    }
    if scheme == "file" {
        // A local page must stay inside a root that this profile already trusts.
        let path = std::path::Path::new(rest);
        if !path.is_absolute() || path.components().any(|part| part.as_os_str() == "..") {
            return Err(ExecutionError::Denied(
                "local browser page must be an absolute path under a trusted root".into(),
            ));
        }
        let canonical = path
            .canonicalize()
            .map_err(|_| ExecutionError::Denied("local browser page does not exist".into()))?;
        let inside = canonical.starts_with(&profile.workspace)
            || profile
                .read_only_roots
                .iter()
                .any(|root| canonical.starts_with(root));
        if !inside {
            return Err(ExecutionError::Denied(
                "local browser page is outside the workspace and reference roots".into(),
            ));
        }
    }
    Ok(())
}

/// Check one command of a browser session against the reviewed set and limits.
fn validate_command(profile: &ExecutionProfile, command: &Value) -> Result<(), ExecutionError> {
    let name = command["command"].as_str().unwrap_or_default();
    if !ALLOWED_COMMANDS.contains(&name) {
        return Err(ExecutionError::Denied(
            "browser session command is not in the reviewed set".into(),
        ));
    }
    if let Some(url) = command["url"].as_str() {
        validate_url(profile, url)?;
    }
    if let Some(selector) = command["selector"].as_str()
        && (selector.is_empty() || selector.len() > MAX_SELECTOR_CHARS || selector.contains('\0'))
    {
        return Err(ExecutionError::Denied(
            "browser selector must be 1 to 512 characters".into(),
        ));
    }
    if let Some(text) = command["text"].as_str()
        && (text.len() > MAX_TEXT_CHARS || text.contains('\0'))
    {
        return Err(ExecutionError::Denied(
            "browser text must not exceed 4096 characters".into(),
        ));
    }
    Ok(())
}

pub fn validate(
    profile: &ExecutionProfile,
    program: &str,
    arguments: &[String],
    commands: &[Value],
    timeout_ms: u64,
) -> Result<std::path::PathBuf, ExecutionError> {
    // The adapter is a reviewed executable, not workspace content.
    if !valid_program(program) {
        return Err(ExecutionError::Denied(
            "browser adapter path must be an absolute path without shell metacharacters".into(),
        ));
    }
    let path = std::path::PathBuf::from(program);
    if !path.is_file() {
        return Err(ExecutionError::Denied(
            "browser adapter is not readable".into(),
        ));
    }
    if arguments.len() > MAX_ARGUMENTS
        || arguments
            .iter()
            .any(|argument| argument.len() > MAX_ARGUMENT_CHARS || argument.contains('\0'))
    {
        return Err(ExecutionError::Denied(
            "browser adapter arguments are invalid".into(),
        ));
    }
    if commands.is_empty() || commands.len() > MAX_COMMANDS {
        return Err(ExecutionError::Denied(
            "browser session needs 1 to 16 commands".into(),
        ));
    }
    for command in commands {
        validate_command(profile, command)?;
    }
    if timeout_ms == 0 || timeout_ms > MAX_TIMEOUT_MS {
        return Err(ExecutionError::Denied(
            "browser timeout must be 1 through 60000 milliseconds".into(),
        ));
    }
    Ok(path)
}

async fn shutdown(child: &mut Child) {
    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// Run one bounded session: send every command, then collect one result for each command.
pub async fn run(
    profile: &ExecutionProfile,
    program: &str,
    arguments: &[String],
    commands: &[Value],
    timeout_ms: u64,
    cancel: CancellationToken,
) -> Result<ExecutionOutput, ExecutionError> {
    if cancel.is_cancelled() {
        return Err(ExecutionError::Cancelled);
    }
    let path = validate(profile, program, arguments, commands, timeout_ms)?;
    let mut command = Command::new(&path);
    command
        .args(arguments)
        .current_dir(&profile.workspace)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .env_clear();
    for (key, value) in &profile.environment {
        command.env(key, value);
    }
    let mut child = command.spawn().map_err(|error| {
        ExecutionError::Failed(format!("browser adapter could not start: {error}"))
    })?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| ExecutionError::Failed("browser adapter has no input".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ExecutionError::Failed("browser adapter has no output".into()))?;
    let mut reader = BufReader::new(stdout);
    // The deadline covers the whole session, including each write.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    let mut results = Vec::new();
    for line in commands {
        let mut bytes =
            serde_json::to_vec(line).map_err(|error| ExecutionError::Failed(error.to_string()))?;
        if bytes.len() > MAX_LINE_BYTES {
            shutdown(&mut child).await;
            return Err(ExecutionError::Denied(
                "browser command is too large".into(),
            ));
        }
        bytes.push(b'\n');
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            shutdown(&mut child).await;
            return Err(ExecutionError::Failed(
                "browser session deadline exceeded".into(),
            ));
        }
        let written = tokio::select! {
            _ = cancel.cancelled() => {
                shutdown(&mut child).await;
                return Err(ExecutionError::Cancelled);
            }
            result = tokio::time::timeout(remaining, async {
                stdin.write_all(&bytes).await?;
                stdin.flush().await
            }) => match result {
                Ok(result) => result,
                Err(_) => {
                    shutdown(&mut child).await;
                    return Err(ExecutionError::Failed("browser session deadline exceeded".into()));
                }
            },
        };
        written.map_err(|_| ExecutionError::Failed("browser adapter input failed".into()))?;

        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            shutdown(&mut child).await;
            return Err(ExecutionError::Failed(
                "browser session deadline exceeded".into(),
            ));
        }
        let read = tokio::select! {
            _ = cancel.cancelled() => {
                shutdown(&mut child).await;
                return Err(ExecutionError::Cancelled);
            }
            result = tokio::time::timeout(
                remaining,
                crate::stream::read_line_bounded(&mut reader, MAX_LINE_BYTES),
            ) => match result {
                Ok(result) => result,
                Err(_) => {
                    shutdown(&mut child).await;
                    return Err(ExecutionError::Failed("browser session deadline exceeded".into()));
                }
            },
        };
        let Some((line, over)) = read? else {
            shutdown(&mut child).await;
            return Err(ExecutionError::Failed(
                "browser adapter closed the connection before answering every command".into(),
            ));
        };
        if over {
            shutdown(&mut child).await;
            return Err(ExecutionError::Denied(
                "browser adapter response is too large".into(),
            ));
        }
        let value: Value = serde_json::from_str(line.trim_end()).map_err(|_| {
            ExecutionError::Failed("browser adapter response is not valid JSON".into())
        })?;
        if value["ok"].as_bool().is_none() {
            shutdown(&mut child).await;
            return Err(ExecutionError::Denied(
                "browser adapter response has no status".into(),
            ));
        }
        results.push(value);
    }
    shutdown(&mut child).await;
    let text = serde_json::to_string(&json!({"results": results}))
        .map_err(|error| ExecutionError::Failed(error.to_string()))?;
    Ok(ExecutionOutput {
        stdout: text,
        stderr: String::new(),
        exit_code: 0,
        truncated: false,
    })
}

/// Dispatch helper for the direct environment.
pub(crate) async fn execute(
    profile: &ExecutionProfile,
    operation: Operation,
    cancel: CancellationToken,
) -> Result<ExecutionOutput, ExecutionError> {
    let Operation::Browser {
        program,
        arguments,
        commands,
        timeout_ms,
    } = operation
    else {
        return Err(ExecutionError::Denied("not a browser operation".into()));
    };
    run(profile, &program, &arguments, &commands, timeout_ms, cancel).await
}
