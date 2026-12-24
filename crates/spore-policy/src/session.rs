//! Session-scoped code workers. One bounded runtime process per session, inside the sandbox.
//!
//! Each request ends with a marker statement whose nonce is private to the
//! worker. Code that reads its own standard input can learn the nonce and print
//! the marker early, so a session can desynchronize its own replies and the next
//! request queues behind it. The limit stays inside the session that the user
//! already controls, so it grants no privilege, and a timeout, a cancellation, or
//! an exit resets the worker before the next request.
use crate::{ExecutionError, ExecutionOutput, ExecutionProfile};
use serde::{Deserialize, Serialize};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;

pub const MAX_CODE_BYTES: usize = 64 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 256 * 1024;
pub const MAX_ERROR_BYTES: usize = 64 * 1024;
pub const MAX_TIMEOUT_MS: u64 = crate::MAX_COMMAND_TIMEOUT_MS;
pub const MAX_MARKER_CHARS: usize = 64;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Runtime {
    Sh,
    Python,
}
impl Runtime {
    pub fn parse(name: &str) -> Result<Self, ExecutionError> {
        match name {
            "sh" => Ok(Self::Sh),
            "python" => Ok(Self::Python),
            _ => Err(ExecutionError::Denied(
                "code worker runtime must be sh or python".into(),
            )),
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Self::Sh => "sh",
            Self::Python => "python",
        }
    }
    pub fn program(&self) -> &'static str {
        match self {
            Self::Sh => "/bin/sh",
            Self::Python => "/usr/bin/python3",
        }
    }
    /// The runtime command that proves the previous code finished.
    fn marker_statement(&self, marker: &str) -> String {
        match self {
            Self::Python => format!("print({marker:?})"),
            Self::Sh => format!("echo {marker}"),
        }
    }
    pub fn launch_arguments(&self) -> Vec<String> {
        match self {
            Self::Sh => vec![],
            Self::Python => vec!["-q".into(), "-u".into(), "-i".into()],
        }
    }
}

fn nonce() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos() as u64),
    );
    hasher.finish()
}

pub fn validate_code(code: &str) -> Result<(), ExecutionError> {
    if code.trim().is_empty() || code.len() > MAX_CODE_BYTES || code.contains('\r') {
        return Err(ExecutionError::Denied(
            "code must contain 1 to 65536 bytes without carriage returns".into(),
        ));
    }
    Ok(())
}
pub fn validate_timeout(timeout_ms: u64) -> Result<(), ExecutionError> {
    if timeout_ms == 0 || timeout_ms > MAX_TIMEOUT_MS {
        return Err(ExecutionError::Denied(
            "code worker timeout must be 1 through 60000 milliseconds".into(),
        ));
    }
    Ok(())
}

/// One persistent runtime. Every request is bounded and runs while the same state stays live.
#[async_trait::async_trait]
pub trait CodeSession: Send + Sync {
    fn runtime(&self) -> &'static str;
    async fn run(
        &self,
        code: &str,
        timeout_ms: u64,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError>;
    async fn shutdown(&self);
}

/// A live runtime retains its environment's permit until explicit shutdown or drop.
pub(crate) fn admitted(
    inner: Box<dyn CodeSession>,
    permit: crate::quota::QuotaPermit,
) -> Box<dyn CodeSession> {
    Box::new(AdmittedSession {
        inner,
        permit: Mutex::new(Some(permit)),
    })
}

struct AdmittedSession {
    inner: Box<dyn CodeSession>,
    permit: Mutex<Option<crate::quota::QuotaPermit>>,
}

#[async_trait::async_trait]
impl CodeSession for AdmittedSession {
    fn runtime(&self) -> &'static str {
        self.inner.runtime()
    }
    async fn run(
        &self,
        code: &str,
        timeout_ms: u64,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        self.inner.run(code, timeout_ms, cancel).await
    }
    async fn shutdown(&self) {
        self.inner.shutdown().await;
        self.permit.lock().await.take();
    }
}

struct Process {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stopped: AtomicBool,
}

impl Process {
    fn start(mut command: Command) -> Result<Arc<Mutex<Process>>, ExecutionError> {
        command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|error| {
            ExecutionError::Failed(format!("code worker could not start: {error}"))
        })?;
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ExecutionError::Failed("code worker has no output".into()))?;
        let mut stderr_pipe = child
            .stderr
            .take()
            .ok_or_else(|| ExecutionError::Failed("code worker has no error output".into()))?;
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let capture = stderr.clone();
        tokio::spawn(async move {
            let mut buffer = [0u8; 4096];
            loop {
                match stderr_pipe.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        let mut held = capture.lock().await;
                        if held.len() < MAX_ERROR_BYTES {
                            let take = read.min(MAX_ERROR_BYTES - held.len());
                            held.extend_from_slice(&buffer[..take]);
                        }
                    }
                }
            }
        });
        Ok(Arc::new(Mutex::new(Process {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            stderr,
            stopped: AtomicBool::new(false),
        })))
    }
}

fn output(stdout: String, stderr: String, truncated: bool, code: i32) -> ExecutionOutput {
    ExecutionOutput {
        stdout,
        stderr,
        exit_code: code,
        truncated,
    }
}

struct Worker {
    process: Arc<Mutex<Process>>,
    runtime: Runtime,
    /// Directories that the sandbox binds must stay alive for the session lifetime.
    _keep: Vec<tempfile::TempDir>,
}

impl Worker {
    fn new(
        runtime: Runtime,
        command: Command,
        keep: Vec<tempfile::TempDir>,
    ) -> Result<Self, ExecutionError> {
        let process = Process::start(command)?;
        Ok(Self {
            runtime,
            process,
            _keep: keep,
        })
    }
    async fn drain_stderr(stderr: &Arc<Mutex<Vec<u8>>>) -> String {
        // Prompts and tracebacks may still be in flight when the marker arrives. Wait for the
        // stream to settle instead of reporting a partial capture.
        // The runtime writes errors before the marker. One short settle wait is enough and
        // keeps the added latency below ten milliseconds.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let bytes = stderr.lock().await.clone();
        let text = String::from_utf8_lossy(&bytes).to_string();
        // Interactive runtimes write prompts to the error stream. They are noise, not errors.
        text.replace(">>> ", "")
            .replace("... ", "")
            .trim()
            .to_string()
    }
}

#[async_trait::async_trait]
impl CodeSession for Worker {
    fn runtime(&self) -> &'static str {
        self.runtime.name()
    }
    async fn run(
        &self,
        code: &str,
        timeout_ms: u64,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        {
            validate_code(code)?;
            validate_timeout(timeout_ms)?;
            if cancel.is_cancelled() {
                return Err(ExecutionError::Cancelled);
            }
            let marker = format!("__spore_done_{:016x}", nonce());
            // One budget covers lock admission, the stdin transfer, and the reply.
            let deadline =
                tokio::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
            let mut process = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(ExecutionError::Cancelled),
                _ = tokio::time::sleep_until(deadline) => {
                    return Err(ExecutionError::Failed(
                        "code worker deadline exceeded while waiting for the session".into(),
                    ));
                }
                guard = self.process.lock() => guard,
            };
            if process.stopped.load(Ordering::Acquire) {
                return Err(ExecutionError::Failed(
                    "code worker is stopped; reset the session".into(),
                ));
            }
            {
                let payload = format!("{code}\n{}\n", self.runtime.marker_statement(&marker));
                let transfer = {
                    let stdin = process.stdin.as_mut().ok_or_else(|| {
                        ExecutionError::Failed("code worker input is closed".into())
                    })?;
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => Err(ExecutionError::Cancelled),
                        _ = tokio::time::sleep_until(deadline) => Err(ExecutionError::Failed(
                            "code worker deadline exceeded while sending input".into(),
                        )),
                        result = async {
                            stdin
                                .write_all(payload.as_bytes())
                                .await
                                .map_err(|_| ExecutionError::Failed("code worker input closed".into()))?;
                            stdin
                                .flush()
                                .await
                                .map_err(|_| ExecutionError::Failed("code worker input failed".into()))
                        } => result,
                    }
                };
                if let Err(error) = transfer {
                    // A partial request would corrupt the next one. Stop the worker so a
                    // reset starts a fresh runtime.
                    Self::stop(&mut process).await;
                    return Err(error);
                }
            }
            let mut collected = String::new();
            let mut truncated = false;
            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    Self::stop(&mut process).await;
                    let stderr = Worker::drain_stderr(&process.stderr).await;
                    return Err(ExecutionError::Failed(format!(
                        "code worker deadline exceeded{}",
                        if stderr.is_empty() {
                            String::new()
                        } else {
                            format!(": {stderr}")
                        }
                    )));
                }
                let read = tokio::select! {
                    _ = cancel.cancelled() => {
                        Self::stop(&mut process).await;
                        return Err(ExecutionError::Cancelled);
                    }
                    read = tokio::time::timeout(
                        remaining,
                        crate::stream::read_line_bounded(&mut process.stdout, MAX_OUTPUT_BYTES),
                    ) => match read {
                        Ok(result) => result,
                        Err(_) => {
                            Self::stop(&mut process).await;
                            return Err(ExecutionError::Failed("code worker deadline exceeded".into()));
                        }
                    },
                };
                let Some((line, over)) = read? else {
                    // The runtime exited. Report the state instead of pretending success.
                    process.stopped.store(true, Ordering::Release);
                    let status = process.child.try_wait().ok().flatten();
                    let stderr = Worker::drain_stderr(&process.stderr).await;
                    return Err(ExecutionError::Failed(format!(
                        "code worker exited{}{}",
                        status.map_or_else(String::new, |status| format!(" with {status}")),
                        if stderr.is_empty() {
                            String::new()
                        } else {
                            format!(": {stderr}")
                        }
                    )));
                };
                // The marker can follow output that has no final newline, so match it as
                // the end of the line and keep the bytes before it exactly.
                if let Some(head) = line.trim_end_matches('\n').strip_suffix(marker.as_str()) {
                    if collected.len() + head.len() > MAX_OUTPUT_BYTES {
                        let room = MAX_OUTPUT_BYTES.saturating_sub(collected.len());
                        let mut cut = head.to_owned();
                        crate::stream::truncate_at_boundary(&mut cut, room);
                        collected.push_str(&cut);
                        truncated = true;
                    } else {
                        collected.push_str(head);
                    }
                    break;
                }
                if over || collected.len() + line.len() > MAX_OUTPUT_BYTES {
                    let room = MAX_OUTPUT_BYTES.saturating_sub(collected.len());
                    let mut cut = line.clone();
                    crate::stream::truncate_at_boundary(&mut cut, room);
                    collected.push_str(&cut);
                    truncated = true;
                    Self::stop(&mut process).await;
                    let stderr = Worker::drain_stderr(&process.stderr).await;
                    return Ok(output(collected, stderr, truncated, 0));
                }
                collected.push_str(&line);
            }
            let stderr = Worker::drain_stderr(&process.stderr).await;
            Ok(output(collected, stderr, truncated, 0))
        }
    }
    async fn shutdown(&self) {
        let mut process = self.process.lock().await;
        Self::stop(&mut process).await;
    }
}

impl Worker {
    async fn stop(process: &mut Process) {
        process.stopped.store(true, Ordering::Release);
        process.stdin.take();
        let _ = process.child.start_kill();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), process.child.wait()).await;
    }
}

/// Wrap a prepared command, for example a sandbox launcher, in a code session.
pub fn spawn_command(
    runtime: Runtime,
    command: Command,
    keep: Vec<tempfile::TempDir>,
) -> Result<Box<dyn CodeSession>, ExecutionError> {
    Ok(Box::new(Worker::new(runtime, command, keep)?))
}

/// Spawn a direct runtime with the profile environment and workspace.
pub fn spawn_direct(
    profile: &ExecutionProfile,
    runtime: Runtime,
) -> Result<Box<dyn CodeSession>, ExecutionError> {
    let mut command = Command::new(runtime.program());
    command
        .args(runtime.launch_arguments())
        .current_dir(&profile.workspace)
        .env_clear();
    for (key, value) in profile
        .environment
        .iter()
        .chain(&profile.shared_environment)
    {
        command.env(key, value);
    }
    Ok(Box::new(Worker::new(runtime, command, Vec::new())?))
}
