use crate::limits::Limits;
use crate::{ExecutionError, ExecutionOutput, ExecutionProfile};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};
use tokio_util::sync::CancellationToken;

pub(crate) fn private_directory(prefix: &str) -> std::io::Result<tempfile::TempDir> {
    private_directory_in(None, prefix)
}

/// Create a private directory under the session scratch root when there is one,
/// so deleting the session also deletes everything created for it. Without a
/// root the directory falls back to the host temporary directory.
pub(crate) fn private_directory_in(
    base: Option<&Path>,
    prefix: &str,
) -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let Some(base) = base else {
        return builder.tempdir();
    };
    if !base.is_dir() {
        let mut options = std::fs::DirBuilder::new();
        options.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            options.mode(0o700);
        }
        options.create(base)?;
    }
    builder.tempdir_in(base)
}

/// Scratch root owned by this session, if the profile carries one.
fn scratch(profile: &ExecutionProfile) -> Option<&Path> {
    profile.scratch.as_deref()
}

/// Resolve HOME/TMPDIR for one shell command. A stable profile home survives
/// across calls; the fallback temp directory is returned so the caller keeps it
/// alive until the command finishes.
fn shell_home(
    profile: &ExecutionProfile,
) -> Result<(PathBuf, Option<tempfile::TempDir>), ExecutionError> {
    let Some(home) = &profile.home else {
        let temporary = private_directory_in(scratch(profile), "spore-home-")?;
        let path = temporary.path().to_path_buf();
        return Ok((path, Some(temporary)));
    };
    match std::fs::symlink_metadata(home) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return Err(ExecutionError::Denied(format!(
                "shell home is not a directory: {}",
                home.display()
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(home)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        Err(error) => return Err(error.into()),
    }
    Ok((home.clone(), None))
}

pub(crate) struct ProcessGroup(pub(crate) u32);
impl ProcessGroup {
    /// Ask the group to stop before the hard kill. A well-behaved server
    /// closes its port and flushes its state on SIGTERM.
    fn terminate(&self) {
        #[cfg(unix)]
        // The identifier comes from our child after process_group(0), never user input.
        unsafe {
            libc::kill(-(self.0 as i32), libc::SIGTERM);
        }
    }
}
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        // The identifier comes from our child after process_group(0), never user input.
        unsafe {
            libc::kill(-(self.0 as i32), libc::SIGKILL);
        }
    }
}

const HEAD_LINES: usize = 40;
/// Time a cancelled process group gets to exit after SIGTERM.
const CANCEL_GRACE: Duration = Duration::from_secs(5);
const TAIL_BYTES: usize = 2 * 1024;
const MAX_ESCAPE_BYTES: usize = 4096;

/// Model-visible shell capture that keeps the opening lines and the final
/// bytes. The raw log is written separately and is never cleaned or shortened.
struct HeadTailCapture {
    head: Vec<u8>,
    head_lines: usize,
    head_budget: usize,
    head_end: usize,
    head_done: bool,
    tail: Vec<u8>,
    tail_budget: usize,
}

impl HeadTailCapture {
    fn new(visible_limit: usize) -> Self {
        let tail_budget = TAIL_BYTES.min(visible_limit / 2);
        let head_budget = visible_limit.saturating_sub(tail_budget);
        Self {
            head: Vec::with_capacity(head_budget.min(64 * 1024)),
            head_lines: 0,
            head_budget,
            head_end: 0,
            head_done: false,
            tail: Vec::with_capacity(tail_budget),
            tail_budget,
        }
    }

    fn push(&mut self, chunk: &[u8], chunk_start: usize) {
        if self.head_done {
            push_tail(&mut self.tail, chunk, self.tail_budget);
            return;
        }
        let mut taken = 0;
        for (index, byte) in chunk.iter().enumerate() {
            if self.head.len() + index + 1 > self.head_budget {
                break;
            }
            taken = index + 1;
            if *byte == b'\n' {
                self.head_lines += 1;
                if self.head_lines >= HEAD_LINES {
                    break;
                }
            }
        }
        self.head.extend_from_slice(&chunk[..taken]);
        if taken < chunk.len() {
            push_tail(&mut self.tail, &chunk[taken..], self.tail_budget);
        }
        if self.head.len() >= self.head_budget || self.head_lines >= HEAD_LINES {
            self.head_done = true;
            self.head_end = chunk_start + taken;
        }
    }

    fn finish(mut self, total: usize) -> (String, bool) {
        let head_end = if self.head_done { self.head_end } else { total };
        let dropped = total.saturating_sub(head_end);
        let gap = dropped > self.tail.len();
        if !gap {
            let mut bytes = self.head;
            bytes.extend_from_slice(&self.tail);
            return (clean_shell_output(&bytes), false);
        }
        if let Some(last_newline) = self.head.iter().rposition(|byte| *byte == b'\n') {
            self.head.truncate(last_newline + 1);
        } else {
            self.head.clear();
        }
        self.head_lines = self.head.iter().filter(|byte| **byte == b'\n').count();
        let head = clean_shell_output(&self.head);
        let tail = clean_shell_output(&self.tail);
        let first = if self.head_lines >= HEAD_LINES {
            format!("{HEAD_LINES} lines")
        } else {
            format!("{} bytes", self.head.len())
        };
        let mut visible = String::with_capacity(head.len() + tail.len() + 96);
        visible.push_str(&head);
        visible.push_str(&format!(
            "\n[output truncated: first {first} / last {} bytes]\n",
            tail.len()
        ));
        visible.push_str(&tail);
        (visible, true)
    }
}

fn push_tail(tail: &mut Vec<u8>, bytes: &[u8], budget: usize) {
    if budget == 0 {
        return;
    }
    if bytes.len() >= budget {
        tail.clear();
        tail.extend_from_slice(&bytes[bytes.len() - budget..]);
        return;
    }
    let overflow = tail.len() + bytes.len();
    if overflow > budget {
        tail.drain(..overflow - budget);
    }
    tail.extend_from_slice(bytes);
}

/// Index after the escape sequence that starts at `start`. `None` means the
/// input ends inside the introducer. Scanning is capped by `MAX_ESCAPE_BYTES`.
fn skip_escape(bytes: &[u8], start: usize) -> Option<usize> {
    let index = start + 1;
    let kind = bytes.get(index).copied()?;
    Some(match kind {
        b'[' => skip_csi(bytes, start, index + 1),
        b']' | b'P' | b'^' | b'_' => skip_string_escape(bytes, start, index + 1),
        b'(' | b')' | b'*' | b'+' | b'#' => (index + 2).min(bytes.len()),
        _ => index + 1,
    })
}

fn skip_csi(bytes: &[u8], start: usize, mut index: usize) -> usize {
    while index < bytes.len() && index - start < MAX_ESCAPE_BYTES {
        let byte = bytes[index];
        index += 1;
        if (0x40..=0x7e).contains(&byte) {
            break;
        }
    }
    index
}

fn skip_string_escape(bytes: &[u8], start: usize, mut index: usize) -> usize {
    while index < bytes.len() && index - start < MAX_ESCAPE_BYTES {
        if bytes[index] == 0x07 {
            return index + 1;
        }
        if bytes[index] == 0x1b && bytes.get(index + 1) == Some(&b'\\') {
            return index + 2;
        }
        index += 1;
    }
    index
}

/// Remove terminal coloring and carriage-return redraws from model-visible
/// shell output. Escape parsing is capped so hostile output cannot make the
/// scanner spin or scan unboundedly looking for a terminator.
fn clean_shell_output(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len());
    let mut line_start = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            0x1b => match skip_escape(bytes, index) {
                Some(next) => index = next,
                None => break,
            },
            b'\r' => {
                index += 1;
                if bytes.get(index) == Some(&b'\n') {
                    index += 1;
                    out.push(b'\n');
                    line_start = out.len();
                } else {
                    out.truncate(line_start);
                }
            }
            byte => {
                out.push(byte);
                index += 1;
                if byte == b'\n' {
                    line_start = out.len();
                }
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A stream passed 8 MiB. A job keeps what it showed so far; a command fails.
fn over_limit(
    job: bool,
    shell: Option<HeadTailCapture>,
    visible: &[u8],
    chunk_start: usize,
) -> Result<(String, bool), ExecutionError> {
    if !job {
        return Err(ExecutionError::Failed(
            "command output exceeds 8 MiB per stream".into(),
        ));
    }
    let visible = match shell {
        Some(shell) => shell.finish(chunk_start).0,
        None => String::from_utf8_lossy(visible).into_owned(),
    };
    Ok((visible, true))
}

/// How one output stream is captured and previewed.
#[derive(Clone, Copy)]
struct CaptureMode {
    job: bool,
    head_tail: bool,
    follow: bool,
    shell_output: bool,
}

async fn capture<R: AsyncRead + Unpin>(
    mut reader: R,
    path: &Path,
    stop: CancellationToken,
    visible_limit: usize,
    mode: CaptureMode,
) -> Result<(String, bool), ExecutionError> {
    let CaptureMode {
        job,
        head_tail,
        follow,
        shell_output,
    } = mode;
    let mut log = tokio::fs::File::create(path).await?;
    let mut shell = head_tail.then(|| HeadTailCapture::new(visible_limit));
    let mut visible = Vec::new();
    let mut tail = Vec::new();
    let mut total = 0usize;
    let mut buffer = [0u8; 8192];
    loop {
        let count = reader.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        let chunk_start = total;
        total += count;
        if !shell_output && total > 8 * 1024 * 1024 {
            stop.cancel();
            return over_limit(job, shell, &visible, chunk_start);
        }
        log.write_all(&buffer[..count]).await?;
        if follow {
            log.flush().await?;
        }
        if shell_output {
            push_tail(&mut tail, &buffer[..count], visible_limit);
        } else if let Some(shell) = shell.as_mut() {
            shell.push(&buffer[..count], chunk_start);
        } else {
            let keep = count.min(visible_limit.saturating_sub(visible.len()));
            visible.extend_from_slice(&buffer[..keep]);
        }
    }
    log.flush().await?;
    if shell_output {
        let mut start = 0;
        while tail.get(start).is_some_and(|byte| byte & 0xc0 == 0x80) {
            start += 1;
        }
        let text = clean_shell_output(&tail[start..]);
        let line_start = text
            .strip_suffix('\n')
            .unwrap_or(&text)
            .match_indices('\n')
            .rev()
            .nth(1999)
            .map_or(0, |(index, _)| index + 1);
        let mut byte_start = text.len().saturating_sub(visible_limit);
        while !text.is_char_boundary(byte_start) {
            byte_start += 1;
        }
        let from = line_start.max(byte_start);
        let truncated = total > tail.len() || start > 0 || from > 0;
        return Ok((text[from..].into(), truncated));
    }
    if let Some(shell) = shell {
        return Ok(shell.finish(total));
    }
    Ok((
        String::from_utf8_lossy(&visible).into_owned(),
        total > visible.len(),
    ))
}

pub(crate) async fn supervise(
    command: Command,
    timeout_ms: u64,
    cancel: CancellationToken,
    lifetime: CancellationToken,
    visible_limit: usize,
) -> Result<ExecutionOutput, ExecutionError> {
    supervise_limited(
        command,
        timeout_ms,
        cancel,
        lifetime,
        visible_limit,
        Limits::default(),
    )
    .await
}

/// Run one command under the session CPU and memory limits.
pub(crate) async fn supervise_limited(
    command: Command,
    timeout_ms: u64,
    cancel: CancellationToken,
    lifetime: CancellationToken,
    visible_limit: usize,
    limits: Limits,
) -> Result<ExecutionOutput, ExecutionError> {
    supervise_with_ceiling(
        command,
        timeout_ms,
        cancel,
        lifetime,
        visible_limit,
        limits,
        false,
    )
    .await
}

/// Run one command under the session limits. `job` selects the longer timeout
/// ceiling of a managed job. A sandbox worker request uses it for the outer
/// process, because that process outlives the job timeout by a short margin.
pub(crate) async fn supervise_with_ceiling(
    command: Command,
    timeout_ms: u64,
    cancel: CancellationToken,
    lifetime: CancellationToken,
    visible_limit: usize,
    limits: Limits,
    job: bool,
) -> Result<ExecutionOutput, ExecutionError> {
    supervise_inner(
        command,
        timeout_ms,
        cancel,
        lifetime,
        visible_limit,
        Supervision {
            // This sets only the timeout ceiling. The worker inside the sandbox
            // applies the real output rules of a job.
            ceiling_job: job,
            limits,
            ..Default::default()
        },
    )
    .await
}

/// How a supervised command's output is treated.
#[derive(Default)]
struct Supervision {
    /// Managed job: long lifetime, and exceeding the output cap is not fatal.
    job: bool,
    /// Keep the head and tail of long output.
    head_tail: bool,
    /// Also write each stream to `<live>.stdout` and `<live>.stderr`.
    live: Option<PathBuf>,
    /// Per-operation CPU and memory limits. Empty runs unconstrained.
    limits: Limits,
    /// Use the managed job timeout ceiling without the managed job output rules.
    ceiling_job: bool,
    /// Session-owned storage for recovery logs, when available.
    capture_root: Option<PathBuf>,
    /// Shell output uses a bounded tail while the complete streams stay on disk.
    shell_output: bool,
}

/// Name the program and the directory of a command that did not start. The
/// text holds no argument and no environment value, because an argument can
/// hold a secret that the model must not see.
fn launch_failure(command: &Command, error: std::io::Error) -> ExecutionError {
    let std_command = command.as_std();
    let program = std_command.get_program().to_string_lossy().into_owned();
    let directory = std_command
        .get_current_dir()
        .map(|path| path.display().to_string());
    let cause = match (error.kind(), &directory) {
        // `spawn` reports the same error for a missing program and a missing
        // working directory. Check the directory first, then the program.
        (std::io::ErrorKind::NotFound, Some(directory)) if !Path::new(directory).is_dir() => {
            format!("the working directory {directory} does not exist")
        }
        (std::io::ErrorKind::NotFound, _) => format!("the program {program} was not found"),
        (std::io::ErrorKind::PermissionDenied, _) => {
            format!("the program {program} cannot run: permission denied")
        }
        _ => format!("the program {program} did not start: {error}"),
    };
    ExecutionError::Failed(format!("command did not start: {cause}"))
}

async fn supervise_inner(
    mut command: Command,
    timeout_ms: u64,
    cancel: CancellationToken,
    lifetime: CancellationToken,
    visible_limit: usize,
    options: Supervision,
) -> Result<ExecutionOutput, ExecutionError> {
    let Supervision {
        job,
        head_tail,
        live,
        limits,
        ceiling_job,
        capture_root,
        shell_output,
    } = options;
    let ceiling = if ceiling_job {
        crate::MAX_SHELL_TIMEOUT_MS + 4000
    } else if job {
        86_400_000
    } else if shell_output {
        crate::MAX_SHELL_TIMEOUT_MS
    } else {
        crate::MAX_COMMAND_TIMEOUT_MS
    };
    // A managed job with timeout 0 is a service: it runs until the session
    // ends. The job manager refuses 0 for ordinary jobs.
    let no_deadline = timeout_ms == 0 && (ceiling_job || job || (shell_output && !job));
    if !no_deadline && !(1..=ceiling).contains(&timeout_ms) {
        return Err(ExecutionError::Denied(format!(
            "timeout must be 1..{ceiling} milliseconds"
        )));
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    // A limit that this host cannot enforce stops the command before it starts.
    let cgroup = limits.prepare()?;
    limits.apply(command.as_std_mut(), cgroup.as_ref())?;
    let logs = private_directory_in(capture_root.as_deref(), "spore-output-")?;
    let stop = CancellationToken::new();
    let mut child = command
        .spawn()
        .map_err(|error| launch_failure(&command, error))?;
    let group = ProcessGroup(
        child
            .id()
            .ok_or_else(|| ExecutionError::Failed("child has no process id".into()))?,
    );
    if let Some(path) = live_path(&live, "pid") {
        // A later server process uses this id to stop an orphaned group.
        let _ = std::fs::write(path, group.0.to_string());
    }
    if let Some(path) = live_path(&live, "start") {
        // The start time survives a pid reuse, so a stale record cannot adopt
        // an unrelated group.
        if let Some(ticks) = crate::group_start_ticks(group.0) {
            let _ = std::fs::write(path, ticks.to_string());
        }
    }
    let mode = CaptureMode {
        job,
        head_tail,
        follow: live.is_some(),
        shell_output,
    };
    let mut stdout = tokio::spawn(capture_owned(
        child.stdout.take().expect("piped stdout"),
        live_path(&live, "stdout").unwrap_or_else(|| logs.path().join("stdout")),
        stop.clone(),
        visible_limit,
        mode,
    ));
    let mut stderr = tokio::spawn(capture_owned(
        child.stderr.take().expect("piped stderr"),
        live_path(&live, "stderr").unwrap_or_else(|| logs.path().join("stderr")),
        stop.clone(),
        visible_limit,
        mode,
    ));
    let status = tokio::select! {
        _ = cancel.cancelled() => Err(ExecutionError::Cancelled),
        _ = lifetime.cancelled() => Err(ExecutionError::Cancelled),
        _ = stop.cancelled() => Err(ExecutionError::Failed("output capture limit exceeded".into())),
        _ = async {
            if no_deadline { std::future::pending::<()>().await; }
            else { tokio::time::sleep(Duration::from_millis(timeout_ms)).await; }
        } => Err(ExecutionError::Failed("command deadline exceeded".into())),
        result = child.wait() => result.map_err(ExecutionError::Io),
    };
    if status.is_err() {
        // A cancel and a deadline give the group a chance to clean up. A
        // capture overflow keeps the hard stop, because that work must not
        // continue.
        let deadline = matches!(
            &status,
            Err(ExecutionError::Failed(reason)) if reason == "command deadline exceeded"
        );
        if deadline || matches!(&status, Err(ExecutionError::Cancelled)) {
            // Record a listening port before the group stops, so a caller can
            // warn that this work is a service.
            if let Some(path) = live_path(&live, "ports") {
                let ports = crate::group_listeners(group.0);
                if !ports.is_empty() {
                    let text: Vec<String> = ports.iter().map(u16::to_string).collect();
                    let _ = std::fs::write(path, text.join(","));
                }
            }
            group.terminate();
            let _ = tokio::time::timeout(CANCEL_GRACE, child.wait()).await;
        }
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    drop(group);
    let captured = tokio::time::timeout(Duration::from_secs(2), async {
        Ok::<_, ExecutionError>((
            (&mut stdout)
                .await
                .map_err(|e| ExecutionError::Failed(e.to_string()))??,
            (&mut stderr)
                .await
                .map_err(|e| ExecutionError::Failed(e.to_string()))??,
        ))
    })
    .await;
    let ((out, out_cut), (mut err, err_cut)) = match captured {
        Ok(result) => result?,
        Err(_) => {
            stdout.abort();
            stderr.abort();
            return Err(ExecutionError::Failed(
                "output collection deadline exceeded".into(),
            ));
        }
    };
    let exit_code = match status {
        Ok(status) => status.code().unwrap_or_else(|| {
            // A signal death reports the shell convention, 128 plus the signal.
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                128 + status.signal().unwrap_or(0)
            }
            #[cfg(not(unix))]
            {
                -1
            }
        }),
        Err(error) if job => {
            let code = if matches!(error, ExecutionError::Cancelled) {
                130
            } else {
                124
            };
            err.push_str(&format!("\n{error}"));
            code
        }
        Err(ExecutionError::Failed(reason)) if reason == "command deadline exceeded" => {
            // Cleanup above has killed the process group and reaped its child.
            // Preserve evidence of partial side effects; never replay a command.
            let path = logs.keep();
            fn tail(text: &str) -> &str {
                let mut start = text.len().saturating_sub(8192);
                while !text.is_char_boundary(start) {
                    start += 1;
                }
                &text[start..]
            }
            return Err(ExecutionError::Failed(format!(
                "command deadline exceeded; process group terminated; command was not retried\nFull output: {} (private directory; retained until removed)\nPartial stdout (last 8192 bytes):\n{}\nPartial stderr (last 8192 bytes):\n{}\nInspect partial results before deciding whether to rerun. Use managed jobs for potentially long checks.",
                path.display(),
                tail(&out),
                tail(&err),
            )));
        }
        Err(error) => return Err(error),
    };
    if (out_cut || err_cut) && !job {
        let path = logs.keep();
        err.push_str(&format!(
            "\nFull output: {} (private directory; retained until removed)",
            path.display()
        ));
    }
    Ok(ExecutionOutput {
        stdout: out,
        stderr: err,
        exit_code,
        truncated: out_cut || err_cut,
    })
}
async fn capture_owned<R: AsyncRead + Unpin>(
    reader: R,
    path: PathBuf,
    stop: CancellationToken,
    visible_limit: usize,
    mode: CaptureMode,
) -> Result<(String, bool), ExecutionError> {
    capture(reader, &path, stop, visible_limit, mode).await
}

pub(crate) fn live_path(live: &Option<PathBuf>, stream: &str) -> Option<PathBuf> {
    let base = live.as_ref()?;
    let mut name = base.file_name()?.to_os_string();
    name.push(format!(".{stream}"));
    Some(base.with_file_name(name))
}

pub(crate) async fn shell(
    profile: &ExecutionProfile,
    command: String,
    timeout_ms: u64,
    cancel: CancellationToken,
    lifetime: CancellationToken,
) -> Result<ExecutionOutput, ExecutionError> {
    shell_mode(profile, command, timeout_ms, cancel, lifetime, false, None).await
}

pub(crate) async fn shell_mode(
    profile: &ExecutionProfile,
    command: String,
    timeout_ms: u64,
    cancel: CancellationToken,
    lifetime: CancellationToken,
    job: bool,
    live: Option<PathBuf>,
) -> Result<ExecutionOutput, ExecutionError> {
    let (home, _temporary_home) = shell_home(profile)?;
    // Host commands use the launching user's home for unquoted ~ paths, even
    // when HOME itself is private. Keep access checks and HOME overrides intact.
    let command = if command.contains('~') {
        let user_home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| ExecutionError::Denied("user HOME is unavailable".into()))?;
        crate::shell_home::expand_tilde(&command, &user_home).map_err(ExecutionError::Denied)?
    } else {
        command
    };
    // Prefer bash's pipefail where available so a failing stage in a pipeline
    // is not hidden by a successful `head`/`tail`. Minimal images without bash
    // keep the POSIX sh behavior.
    let bash = Path::new("/bin/bash").is_file();
    let mut child = Command::new(if bash { "/bin/bash" } else { "/bin/sh" });
    if bash {
        child.arg("-o").arg("pipefail");
    }
    child
        .arg("-c")
        .arg(command)
        .current_dir(&profile.workspace)
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", &home)
        .env("TMPDIR", &home);
    if profile.inherit_environment {
        for (key, value) in crate::environment::inherited_environment() {
            child.env(key, value);
        }
        if profile.home.is_some() {
            child.env("HOME", &home).env("TMPDIR", &home);
        }
    }
    // Keep terminal control sequences out of model-visible output by default,
    // but let an explicit profile choice win.
    if !profile.environment.contains_key("NO_COLOR")
        && !profile.environment.contains_key("FORCE_COLOR")
    {
        child.env("NO_COLOR", "1");
    }
    for (key, value) in profile
        .environment
        .iter()
        .chain(&profile.shared_environment)
    {
        child.env(key, value);
    }
    supervise_inner(
        child,
        timeout_ms,
        cancel,
        lifetime,
        if job { 32_768 } else { 50 * 1024 },
        Supervision {
            job,
            head_tail: true,
            live,
            limits: profile.limits.clone(),
            ceiling_job: false,
            capture_root: profile.scratch.clone(),
            shell_output: !job,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failure_text(command: &Command, kind: std::io::ErrorKind) -> String {
        launch_failure(command, std::io::Error::from(kind)).to_string()
    }

    #[test]
    fn sbx05_e4_a_missing_program_is_named() {
        let mut command = Command::new("/nonexistent/spore-test-program");
        command.current_dir(std::env::temp_dir());
        let text = failure_text(&command, std::io::ErrorKind::NotFound);
        assert!(
            text.contains("the program /nonexistent/spore-test-program was not found"),
            "{text}"
        );
    }

    #[test]
    fn sbx05_e4_a_missing_directory_wins_over_the_program_name() {
        let mut command = Command::new("/bin/sh");
        command.current_dir("/nonexistent/spore-test-directory");
        let text = failure_text(&command, std::io::ErrorKind::NotFound);
        assert!(
            text.contains("the working directory /nonexistent/spore-test-directory does not exist"),
            "{text}"
        );
    }

    #[test]
    fn sbx05_e5_the_launch_error_holds_no_argument_and_no_environment_value() {
        let mut command = Command::new("/nonexistent/spore-test-program");
        command
            .arg("--token=SECRET-ARGUMENT-VALUE")
            .env("API_KEY", "SECRET-ENVIRONMENT-VALUE")
            .current_dir(std::env::temp_dir());
        for kind in [
            std::io::ErrorKind::NotFound,
            std::io::ErrorKind::PermissionDenied,
            std::io::ErrorKind::Other,
        ] {
            let text = failure_text(&command, kind);
            assert!(!text.contains("SECRET"), "{kind:?}: {text}");
            assert!(!text.contains("API_KEY"), "{kind:?}: {text}");
        }
    }

    #[tokio::test]
    async fn shell_sets_no_color_by_default_and_profile_choices_win() {
        let root = tempfile::tempdir().unwrap();
        let mut profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        let output = shell(
            &profile,
            "printf '%s' \"${NO_COLOR-unset}\"".into(),
            1000,
            CancellationToken::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(output.stdout, "1");

        profile
            .environment
            .insert("NO_COLOR".into(), "explicit".into());
        let output = shell(
            &profile,
            "printf '%s' \"$NO_COLOR\"".into(),
            1000,
            CancellationToken::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(output.stdout, "explicit");

        profile.environment.clear();
        profile.environment.insert("FORCE_COLOR".into(), "1".into());
        let output = shell(
            &profile,
            "printf '%s:%s' \"${NO_COLOR-unset}\" \"$FORCE_COLOR\"".into(),
            1000,
            CancellationToken::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(output.stdout, "unset:1");
    }

    #[tokio::test]
    async fn shared_environment_reaches_shell_and_managed_jobs_and_overrides_defaults() {
        let root = tempfile::tempdir().unwrap();
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            environment: [("LANG".into(), "old".into())].into(),
            shared_environment: [
                ("SONAR_TOKEN".into(), "test-token".into()),
                ("LANG".into(), "shared".into()),
                ("EMPTY".into(), String::new()),
            ]
            .into(),
            ..Default::default()
        };
        for job in [false, true] {
            let output = shell_mode(
                &profile,
                "printf '%s:%s:%s' \"$SONAR_TOKEN\" \"$LANG\" \"${EMPTY-unset}\"".into(),
                1000,
                CancellationToken::new(),
                CancellationToken::new(),
                job,
                None,
            )
            .await
            .unwrap();
            assert_eq!(output.stdout, "test-token:shared:");
        }
    }

    #[tokio::test]
    async fn head_only_supervision_keeps_the_leading_bytes() {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg("seq 1 1000; printf 'TAIL-MARKER\\n'");
        let output = supervise(
            command,
            1000,
            CancellationToken::new(),
            CancellationToken::new(),
            512,
        )
        .await
        .unwrap();
        assert!(output.truncated);
        assert!(!output.stdout.contains("TAIL-MARKER"));
        assert!(!output.stdout.contains("[output truncated:"));
        assert!(output.stderr.contains("Full output:"));
        let path = output
            .stderr
            .split("Full output: ")
            .nth(1)
            .unwrap()
            .split(" (private")
            .next()
            .unwrap();
        assert!(
            std::fs::read_to_string(std::path::Path::new(path).join("stdout"))
                .unwrap()
                .contains("TAIL-MARKER")
        );
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn a_scratch_root_owns_every_private_directory() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("shell/session9");
        let first = private_directory_in(Some(&base), "spore-lsp-").unwrap();
        let second = private_directory_in(Some(&base), "spore-mcp-").unwrap();
        assert_eq!(first.path().parent().unwrap(), base.as_path());
        assert_eq!(second.path().parent().unwrap(), base.as_path());
        let listing = std::fs::read_dir(&base).unwrap().count();
        assert_eq!(listing, 2, "both directories live in the session root");
    }

    #[test]
    fn ansi_and_carriage_return_cleanup_keeps_the_final_redraw() {
        let mut bytes = b"\x1b[31mred\x1b[0m\rprogress 1\x1b[K\rprogress 2\x1b[K\n".to_vec();
        bytes.resize(bytes.len() + 100_000, b'A');
        bytes.extend_from_slice(b"\x1b[");
        bytes.resize(bytes.len() + 100_000, b'0');
        let cleaned = clean_shell_output(&bytes);
        assert!(cleaned.starts_with("progress 2\n"));
        assert!(!cleaned.contains('\r'));
        assert!(!cleaned.contains('\u{1b}'));
    }

    #[test]
    fn head_tail_finish_joins_a_crlf_split_at_the_head_boundary() {
        let mut capture = HeadTailCapture::new(8);
        capture.push(b"abc\r", 0);
        capture.push(b"\ndef", 4);
        let (visible, truncated) = capture.finish(8);
        assert!(!truncated);
        assert_eq!(visible, "abc\ndef");
    }

    #[test]
    fn head_tail_finish_leaves_output_that_fits_untruncated() {
        let mut capture = HeadTailCapture::new(64);
        let bytes = b"small output\nthat fits\n";
        capture.push(bytes, 0);
        let (visible, truncated) = capture.finish(bytes.len());
        assert!(!truncated);
        assert_eq!(visible, "small output\nthat fits\n");
    }

    #[test]
    fn head_tail_finish_backs_the_head_up_to_a_line_boundary_when_a_gap_exists() {
        let mut capture = HeadTailCapture::new(8);
        capture.push(b"a\nbc", 0);
        capture.push(b"defghij", 4);
        let (visible, truncated) = capture.finish(11);
        assert!(truncated);
        assert!(visible.starts_with("a\n"), "{visible:?}");
        assert!(!visible.contains("bc"), "{visible:?}");
        assert!(
            visible.contains("[output truncated: first 2 bytes / last 4 bytes]"),
            "{visible:?}"
        );
        assert!(visible.ends_with("ghij"), "{visible:?}");
    }

    #[test]
    fn head_tail_finish_clears_a_head_without_newlines_when_a_gap_exists() {
        let mut capture = HeadTailCapture::new(8);
        capture.push(b"abcd", 0);
        capture.push(b"efghijkl", 4);
        let (visible, truncated) = capture.finish(12);
        assert!(truncated);
        assert!(
            visible.starts_with("\n[output truncated: first 0 bytes / last 4 bytes]\n"),
            "{visible:?}"
        );
        assert!(visible.ends_with("ijkl"), "{visible:?}");
    }
}
