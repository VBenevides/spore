//! Cancellable process boundary for untrusted document parsers.
use crate::{Error, MAX_INPUT_BYTES, MAX_WORKERS, WORKER_SECONDS};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

// JSON can expand control characters to six bytes. This is transport, not preview.
const MAX_RESPONSE: u64 = 512 * 1024;
/// Bound eager readers and malformed parser allocations independently of ZIP sizes.
pub const MEMORY_BYTES: u64 = 1024 * 1024 * 1024;
static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(MAX_WORKERS);

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub result: Result<Output, Error>,
    /// Present only when the host asked for the extraction and it is small enough.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extraction: Option<crate::cache::Extraction>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub stdout: String,
    pub truncated: bool,
}

/// Admission belongs in the host, before any sandbox worker is launched.
/// The permit must live until that worker has stopped.
pub async fn acquire(
    cancel: &CancellationToken,
) -> Result<tokio::sync::SemaphorePermit<'static>, Error> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Error::Cancelled),
        permit = WORKERS.acquire() => permit.map_err(|_| Error::WorkerFailed),
    }
}

/// Run inside the already-selected execution backend. There is no host fallback.
pub async fn run(
    executable: &Path,
    bytes: Vec<u8>,
    path_hint: &str,
    offset: usize,
    limit: usize,
    cancel: CancellationToken,
) -> Result<Output, Error> {
    run_with_deadline(
        executable,
        bytes,
        path_hint,
        offset,
        limit,
        cancel,
        Duration::from_secs(WORKER_SECONDS),
        false,
    )
    .await
    .map(|(output, _)| output)
}

/// [`run`] that also returns the extraction, for the cache.
pub(crate) async fn run_extracting(
    executable: &Path,
    bytes: Vec<u8>,
    path_hint: &str,
    offset: usize,
    limit: usize,
    cancel: CancellationToken,
) -> Result<(Output, Option<crate::cache::Extraction>), Error> {
    run_with_deadline(
        executable,
        bytes,
        path_hint,
        offset,
        limit,
        cancel,
        Duration::from_secs(WORKER_SECONDS),
        true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_with_deadline(
    executable: &Path,
    bytes: Vec<u8>,
    path_hint: &str,
    offset: usize,
    limit: usize,
    cancel: CancellationToken,
    deadline: Duration,
    extract: bool,
) -> Result<(Output, Option<crate::cache::Extraction>), Error> {
    crate::check_input_size(bytes.len() as u64)?;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let temp = tempfile::tempdir().map_err(|_| Error::WorkerUnavailable)?;
    let mut command = tokio::process::Command::new(executable);
    command
        .args([
            "--document-worker",
            path_hint,
            &offset.to_string(),
            &limit.to_string(),
        ])
        .args(extract.then_some("--emit-extraction"))
        .env_clear()
        .current_dir(temp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        // Only async-signal-safe syscalls run after fork and before exec.
        unsafe {
            command.pre_exec(|| {
                for (resource, value) in [
                    (libc::RLIMIT_AS, MEMORY_BYTES),
                    (libc::RLIMIT_CPU, WORKER_SECONDS),
                    (libc::RLIMIT_CORE, 0),
                    (libc::RLIMIT_FSIZE, 0),
                ] {
                    let limit = libc::rlimit {
                        rlim_cur: value as libc::rlim_t,
                        rlim_max: value as libc::rlim_t,
                    };
                    if libc::setrlimit(resource, &limit) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    return Err(Error::WorkerUnavailable);
    let mut child = command.spawn().map_err(|_| Error::WorkerUnavailable)?;
    let mut stdin = child.stdin.take().ok_or(Error::WorkerFailed)?;
    let stdout = child.stdout.take().ok_or(Error::WorkerFailed)?;
    let max_response = MAX_RESPONSE
        + if extract {
            crate::cache::MAX_ENTRY_BYTES
        } else {
            0
        };
    let operation = async {
        let send = async {
            stdin
                .write_all(&bytes)
                .await
                .map_err(|_| Error::WorkerFailed)?;
            stdin.shutdown().await.map_err(|_| Error::WorkerFailed)?;
            drop(stdin);
            Ok(())
        };
        let receive = async {
            let mut data = Vec::new();
            stdout
                .take(max_response + 1)
                .read_to_end(&mut data)
                .await
                .map_err(|_| Error::WorkerFailed)?;
            if data.len() as u64 > max_response {
                return Err(Error::OutputBudget);
            }
            Ok(data)
        };
        let (_, data) = tokio::try_join!(send, receive)?;
        let status = child.wait().await.map_err(|_| Error::WorkerFailed)?;
        if !status.success() {
            return Err(Error::WorkerFailed);
        }
        let response: Response = serde_json::from_slice(&data).map_err(|_| Error::WorkerFailed)?;
        response.result.map(|output| (output, response.extraction))
    };
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Error::Cancelled),
        result = tokio::time::timeout(deadline, operation) => result.unwrap_or(Err(Error::Deadline)),
    };
    // Reap after errors as well as success. Drop also kills an abandoned future.
    if result.is_err() {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    result
}

/// Call before any credential loading or host initialization.
pub fn main() {
    use std::io::Read;
    let result = std::panic::catch_unwind(|| {
        let mut bytes = Vec::new();
        std::io::stdin()
            .take(MAX_INPUT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::WorkerFailed)?;
        crate::check_input_size(bytes.len() as u64)?;
        let args: Vec<_> = std::env::args().collect();
        let path_hint = args.get(2).ok_or(Error::InvalidRange)?;
        let offset = args
            .get(3)
            .and_then(|v| v.parse().ok())
            .ok_or(Error::InvalidRange)?;
        let limit = args
            .get(4)
            .and_then(|v| v.parse().ok())
            .ok_or(Error::InvalidRange)?;
        let format = crate::detect(&bytes)?;
        let mut lines = match format {
            crate::Format::Pdf => crate::pdf::extract(&bytes)?,
            crate::Format::Docx => crate::docx::extract(&bytes)?,
            other => crate::spreadsheet::extract(&bytes, other)?,
        };
        let extension = std::path::Path::new(path_hint)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let agrees = match format {
            crate::Format::Pdf => extension == "pdf",
            crate::Format::Docx => extension == "docx",
            crate::Format::Xlsx => matches!(extension.as_str(), "xlsx" | "xlsm" | "xlam"),
            crate::Format::Xls => matches!(extension.as_str(), "xls" | "xla"),
            crate::Format::Xlsb => extension == "xlsb",
            crate::Format::Ods => extension == "ods",
        };
        if !agrees {
            lines.0.insert(
                0,
                "Warning: detected document bytes disagree with the filename extension.".into(),
            );
        }
        let output = crate::render(format, &bytes, &lines, offset, limit)?;
        let extraction = args
            .get(5)
            .is_some_and(|arg| arg == "--emit-extraction")
            .then_some(crate::cache::Extraction { format, lines })
            .filter(|extraction| {
                serde_json::to_vec(extraction)
                    .is_ok_and(|data| data.len() as u64 <= crate::cache::MAX_ENTRY_BYTES)
            });
        Ok((output, extraction))
    })
    .unwrap_or(Err(Error::WorkerFailed));
    let (result, extraction) = match result {
        Ok((output, extraction)) => (Ok(output), extraction),
        Err(error) => (Err(error), None),
    };
    // Never print parser errors or panic payloads. The parent discards stderr.
    if let Ok(json) = serde_json::to_string(&Response { result, extraction }) {
        println!("{json}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    fn script(body: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("worker");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        (dir, p)
    }

    #[tokio::test]
    async fn two_worker_admission_is_cancellable_and_recovers() {
        let cancel = CancellationToken::new();
        let a = acquire(&cancel).await.unwrap();
        let b = acquire(&cancel).await.unwrap();
        assert_eq!(WORKERS.available_permits(), 0);
        let blocked = CancellationToken::new();
        blocked.cancel();
        assert!(matches!(acquire(&blocked).await, Err(Error::Cancelled)));
        drop(a);
        drop(b);
        assert_eq!(WORKERS.available_permits(), MAX_WORKERS);
    }

    #[cfg(target_os = "linux")]
    fn open_descriptors() -> usize {
        std::fs::read_dir("/proc/self/fd").unwrap().count()
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn repeated_failed_workers_release_descriptors() {
        // Other test threads create descriptors during the measurement. Run the
        // probe in its own process so the count belongs to these workers only.
        const CHILD: &str = "SPORE_DOCUMENT_FD_PROBE";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "worker::tests::repeated_failed_workers_release_descriptors",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success(), "the descriptor probe failed");
            return;
        }
        let (_dir, p) = script("exit 7");
        let before = open_descriptors();
        for _ in 0..25 {
            assert_eq!(
                run(&p, vec![], "x.pdf", 1, 200, CancellationToken::new())
                    .await
                    .unwrap_err(),
                Error::WorkerFailed
            );
        }
        let after = open_descriptors();
        assert!(
            after <= before + 2,
            "descriptor count grew from {before} to {after}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worker_environment_limits_and_temporary_directory_are_private() {
        let (_dir, p) = script(
            "printf '{\"result\":{\"Ok\":{\"stdout\":\"%s:%s\",\"truncated\":false}}}' \"$PWD\" \"$(ulimit -v)\"",
        );
        let output = run(&p, vec![], "x.pdf", 1, 200, CancellationToken::new())
            .await
            .unwrap();
        let (cwd, memory) = output.stdout.rsplit_once(':').unwrap();
        assert_eq!(memory.parse::<u64>().unwrap() * 1024, MEMORY_BYTES);
        assert!(!Path::new(cwd).exists(), "private scratch must be removed");
        let (_dir, p) = script("kill -ABRT $$");
        assert_eq!(
            run(&p, vec![], "x.pdf", 1, 200, CancellationToken::new())
                .await
                .unwrap_err(),
            Error::WorkerFailed
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn deadline_cancel_failure_and_output_budget_are_bounded() {
        for (body, expected) in [
            ("exec /bin/sleep 10", Error::Deadline),
            ("exit 7", Error::WorkerFailed),
            (
                "printf 'private password document text'",
                Error::WorkerFailed,
            ),
            (
                "exec /usr/bin/head -c 600000 /dev/zero",
                Error::OutputBudget,
            ),
        ] {
            let (_dir, p) = script(body);
            let result = run_with_deadline(
                &p,
                vec![],
                "x.pdf",
                1,
                200,
                CancellationToken::new(),
                Duration::from_millis(50),
                false,
            )
            .await;
            assert_eq!(result.unwrap_err(), expected);
        }
        let (_dir, p) = script("exec /bin/sleep 10");
        let cancel = CancellationToken::new();
        let result = run_with_deadline(
            &p,
            vec![],
            "x.pdf",
            1,
            200,
            cancel.clone(),
            Duration::from_secs(10),
            false,
        );
        let trigger = async {
            tokio::task::yield_now().await;
            cancel.cancel();
        };
        let (result, _) = tokio::join!(result, trigger);
        assert_eq!(result.unwrap_err(), Error::Cancelled);
        assert_eq!(
            run(
                Path::new("/missing/worker"),
                vec![],
                "x.pdf",
                1,
                200,
                CancellationToken::new()
            )
            .await
            .unwrap_err(),
            Error::WorkerUnavailable
        );
    }
}
