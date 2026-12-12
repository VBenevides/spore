//! Bounded Debug Adapter Protocol exchange. The adapter runs inside the sandbox.
use crate::{ExecutionError, ExecutionOutput, ExecutionProfile, Operation};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
};
use tokio_util::sync::CancellationToken;

pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
pub const MAX_REQUESTS: usize = 24;
pub const MAX_EVENTS: usize = 128;
pub const MAX_ARGUMENTS: usize = 32;
pub const MAX_ARGUMENT_CHARS: usize = 1024;
pub const MAX_TIMEOUT_MS: u64 = crate::MAX_COMMAND_TIMEOUT_MS;

/// Validated adapter invocation. A relative path, a shell, or an unbounded argument is refused.
pub fn validate(
    profile: &ExecutionProfile,
    program: &str,
    arguments: &[String],
    requests: &[Value],
    timeout_ms: u64,
) -> Result<std::path::PathBuf, ExecutionError> {
    // The adapter is a reviewed executable, not workspace content. It must be an absolute path
    // without a shell metacharacter, and it must exist.
    if !program.starts_with('/')
        || program.len() > 1024
        || !program
            .chars()
            .all(|c| c.is_ascii_graphic() && !"'\"$`;|&<>()".contains(c))
        || program.split('/').any(|part| part == "..")
    {
        return Err(ExecutionError::Denied(
            "debug adapter path must be an absolute path without shell metacharacters".into(),
        ));
    }
    let path = std::path::PathBuf::from(program);
    if !path.is_file() {
        return Err(ExecutionError::Denied(
            "debug adapter is not readable".into(),
        ));
    }
    let _ = profile;
    if arguments.len() > MAX_ARGUMENTS
        || arguments
            .iter()
            .any(|argument| argument.len() > MAX_ARGUMENT_CHARS || argument.contains('\0'))
    {
        return Err(ExecutionError::Denied(
            "debug adapter arguments are invalid".into(),
        ));
    }
    if requests.is_empty() || requests.len() > MAX_REQUESTS {
        return Err(ExecutionError::Denied(
            "debug session needs 1 to 24 requests".into(),
        ));
    }
    for request in requests {
        if request["command"]
            .as_str()
            .is_none_or(|command| command.is_empty() || command.len() > 64)
        {
            return Err(ExecutionError::Denied(
                "each debug request needs a command".into(),
            ));
        }
    }
    if timeout_ms == 0 || timeout_ms > MAX_TIMEOUT_MS {
        return Err(ExecutionError::Denied(
            "debug timeout must be 1 through 60000 milliseconds".into(),
        ));
    }
    Ok(path)
}

fn frame(message: &Value) -> Result<Vec<u8>, ExecutionError> {
    let body = serde_json::to_vec(message).map_err(|e| ExecutionError::Failed(e.to_string()))?;
    if body.len() > MAX_FRAME_BYTES {
        return Err(ExecutionError::Denied(
            "debug request frame is too large".into(),
        ));
    }
    let mut bytes = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    bytes.extend_from_slice(&body);
    Ok(bytes)
}

/// Read one header line without its line ending. An empty line ends the headers.
async fn read_header_line(
    reader: &mut BufReader<tokio::process::ChildStdout>,
) -> Result<String, ExecutionError> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let read = reader
            .read(&mut byte)
            .await
            .map_err(|e| ExecutionError::Failed(e.to_string()))?;
        if read == 0 {
            return Err(ExecutionError::Failed(
                "debug adapter closed the connection".into(),
            ));
        }
        if byte[0] == b'\n' {
            return Ok(String::from_utf8_lossy(&line).to_string());
        }
        if byte[0] != b'\r' {
            line.push(byte[0]);
        }
        if line.len() > 1024 {
            return Err(ExecutionError::Denied(
                "debug adapter header is too large".into(),
            ));
        }
    }
}

async fn read_frame(
    reader: &mut BufReader<tokio::process::ChildStdout>,
) -> Result<Value, ExecutionError> {
    let mut length = None;
    loop {
        let text = read_header_line(reader).await?;
        if text.is_empty() {
            break;
        }
        let Some(value) = text.strip_prefix("Content-Length:") else {
            continue;
        };
        if length.is_some() {
            return Err(ExecutionError::Denied(
                "debug adapter sent a duplicate length header".into(),
            ));
        }
        length = Some(
            value
                .trim()
                .parse::<usize>()
                .map_err(|_| ExecutionError::Denied("debug adapter length is invalid".into()))?,
        );
    }
    let length = length
        .ok_or_else(|| ExecutionError::Denied("debug adapter frame has no length header".into()))?;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(ExecutionError::Denied(
            "debug adapter frame size is invalid".into(),
        ));
    }
    let mut body = vec![0u8; length];
    reader
        .read_exact(&mut body)
        .await
        .map_err(|_| ExecutionError::Failed("debug adapter frame was truncated".into()))?;
    serde_json::from_slice(&body)
        .map_err(|_| ExecutionError::Failed("debug adapter frame is not valid JSON".into()))
}

/// Owns the adapter and its process group. Dropping it, including when the call future is
/// dropped or aborted, kills the whole group so no descendant outlives the call.
struct Adapter {
    child: Child,
    group: Option<i32>,
}

impl Adapter {
    fn kill_group(&self) {
        #[cfg(unix)]
        if let Some(group) = self.group {
            // SAFETY: killpg only signals the group that this child created.
            unsafe {
                libc::killpg(group, libc::SIGKILL);
            }
        }
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        self.kill_group();
        let _ = self.child.start_kill();
    }
}

impl std::ops::Deref for Adapter {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.child
    }
}
impl std::ops::DerefMut for Adapter {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.child
    }
}

async fn shutdown(adapter: &mut Adapter) {
    adapter.kill_group();
    let _ = adapter.child.kill().await;
    let _ = adapter.child.wait().await;
}

/// Run one bounded scripted session: send every request, then collect responses and events.
pub async fn run(
    profile: &ExecutionProfile,
    program: &str,
    arguments: &[String],
    requests: &[Value],
    timeout_ms: u64,
    cancel: CancellationToken,
) -> Result<ExecutionOutput, ExecutionError> {
    if cancel.is_cancelled() {
        return Err(ExecutionError::Cancelled);
    }
    let path = validate(profile, program, arguments, requests, timeout_ms)?;
    // Build and bound every frame before any process exists, so an oversized later
    // request cannot leave a started adapter behind.
    let mut payload = Vec::new();
    for (index, request) in requests.iter().enumerate() {
        let message = json!({
            "seq": index + 1,
            "type": "request",
            "command": request["command"],
            "arguments": request.get("arguments").cloned().unwrap_or(Value::Null)
        });
        payload.extend_from_slice(&frame(&message)?);
    }
    let mut command = Command::new(&path);
    command
        .args(arguments)
        .current_dir(&profile.workspace)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .env_clear();
    #[cfg(unix)]
    command.process_group(0);
    for (key, value) in &profile.environment {
        command.env(key, value);
    }
    let child = command.spawn().map_err(|error| {
        ExecutionError::Failed(format!("debug adapter could not start: {error}"))
    })?;
    let group = child.id().and_then(|id| i32::try_from(id).ok());
    let mut child = Adapter { child, group };
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| ExecutionError::Failed("debug adapter has no input".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ExecutionError::Failed("debug adapter has no output".into()))?;
    let mut reader = BufReader::new(stdout);
    let mut responses = Vec::new();
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    // One bounded, cancellable transfer. A write or flush failure stops the adapter group.
    let transfer = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(ExecutionError::Cancelled),
        _ = tokio::time::sleep_until(deadline) => {
            Err(ExecutionError::Failed("debug session deadline exceeded".into()))
        }
        result = async {
            stdin
                .write_all(&payload)
                .await
                .map_err(|_| ExecutionError::Failed("debug adapter input closed".into()))?;
            stdin
                .flush()
                .await
                .map_err(|_| ExecutionError::Failed("debug adapter input failed".into()))
        } => result,
    };
    if let Err(error) = transfer {
        shutdown(&mut child).await;
        return Err(error);
    }
    // Collect until every request is answered, the adapter closes, or the deadline passes.
    while responses.len() < requests.len() {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            shutdown(&mut child).await;
            return Err(ExecutionError::Failed(
                "debug session deadline exceeded".into(),
            ));
        }
        let frame = tokio::select! {
            _ = cancel.cancelled() => {
                shutdown(&mut child).await;
                return Err(ExecutionError::Cancelled);
            }
            result = tokio::time::timeout(remaining, read_frame(&mut reader)) => match result {
                Ok(Ok(frame)) => frame,
                Ok(Err(error)) => {
                    shutdown(&mut child).await;
                    return Err(error);
                }
                Err(_) => {
                    shutdown(&mut child).await;
                    return Err(ExecutionError::Failed("debug session deadline exceeded".into()));
                }
            },
        };
        match frame["type"].as_str() {
            Some("response") => {
                if responses.len() >= requests.len() {
                    break;
                }
                responses.push(frame);
            }
            Some("event") if events.len() < MAX_EVENTS => events.push(frame),
            Some("event") => {}
            _ => {
                shutdown(&mut child).await;
                return Err(ExecutionError::Denied(
                    "debug adapter sent an unsupported message".into(),
                ));
            }
        }
    }
    shutdown(&mut child).await;
    let text = serde_json::to_string(&json!({"responses":responses,"events":events}))
        .map_err(|e| ExecutionError::Failed(e.to_string()))?;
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
    let Operation::Debug {
        program,
        arguments,
        requests,
        timeout_ms,
    } = operation
    else {
        return Err(ExecutionError::Denied("not a debug operation".into()));
    };
    run(profile, &program, &arguments, &requests, timeout_ms, cancel).await
}
