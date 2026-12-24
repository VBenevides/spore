//! Keep sandbox live output separate from host-owned job storage.
use crate::{ExecutionError, ExecutionOutput, Operation};
use std::{future::Future, path::Path, time::Duration};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
};

// Match the per-stream limit enforced by process::capture. Never trust a file
// that the sandbox can modify to remain bounded or retain its original name.
const STREAM_LIMIT: u64 = 8 * 1024 * 1024;

struct Stream {
    source: File,
    destination: File,
    copied: u64,
}

impl Stream {
    async fn open(spool: &Path, destination: &Path) -> Result<Self, ExecutionError> {
        let source = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(spool)?;
        // Hold the original inode. A sandbox rename or symlink must never make
        // the host read a different file while it copies output.
        Ok(Self {
            source: File::from_std(source),
            destination: File::create(destination).await?,
            copied: 0,
        })
    }

    async fn sync(&mut self) -> Result<(), ExecutionError> {
        let mut bounded = (&mut self.source).take(STREAM_LIMIT.saturating_sub(self.copied));
        self.copied += tokio::io::copy(&mut bounded, &mut self.destination).await?;
        self.destination.flush().await?;
        Ok(())
    }
}

pub(crate) struct JobCapture {
    stdout: Stream,
    stderr: Stream,
    _spool: tempfile::TempDir,
}

impl JobCapture {
    /// Rewrite only the worker's live destination. Host paths never cross the
    /// sandbox boundary, and no host state directory becomes writable there.
    pub(crate) async fn prepare(
        operation: &mut Operation,
        output: &Path,
    ) -> Result<Option<Self>, ExecutionError> {
        let Operation::ManagedShell {
            live: Some(live), ..
        } = operation
        else {
            return Ok(None);
        };
        let spool = tempfile::Builder::new()
            .prefix("job-capture-")
            .tempdir_in(output)?;
        let stdout_path = crate::process::live_path(&Some(live.clone()), "stdout")
            .ok_or_else(|| ExecutionError::Denied("job live output has no file name".into()))?;
        let stderr_path = crate::process::live_path(&Some(live.clone()), "stderr")
            .ok_or_else(|| ExecutionError::Denied("job live output has no file name".into()))?;
        let stdout = Stream::open(&spool.path().join("capture.stdout"), &stdout_path).await?;
        let stderr = Stream::open(&spool.path().join("capture.stderr"), &stderr_path).await?;
        *live = Path::new("/output")
            .join(spool.path().file_name().expect("temporary directory name"))
            .join("capture");
        Ok(Some(Self {
            stdout,
            stderr,
            _spool: spool,
        }))
    }

    async fn sync(&mut self) -> Result<(), ExecutionError> {
        self.stdout.sync().await?;
        self.stderr.sync().await
    }

    pub(crate) async fn run(
        mut self,
        execution: impl Future<Output = Result<ExecutionOutput, ExecutionError>>,
    ) -> Result<ExecutionOutput, ExecutionError> {
        tokio::pin!(execution);
        loop {
            tokio::select! {
                result = &mut execution => {
                    // Preserve the last bytes on success, cancellation and failure.
                    self.sync().await?;
                    return result;
                }
                _ = tokio::time::sleep(Duration::from_millis(100)) => self.sync().await?,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn live_paths_are_private_and_the_host_copies_both_streams() {
        let output = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let base = state.path().join("job");
        let mut operation = Operation::ManagedShell {
            command: "true".into(),
            timeout_ms: 1000,
            live: Some(base.clone()),
        };
        let mut capture = JobCapture::prepare(&mut operation, output.path())
            .await
            .unwrap()
            .unwrap();
        let Operation::ManagedShell {
            live: Some(ref live),
            ..
        } = operation
        else {
            panic!("managed operation")
        };
        assert!(live.starts_with("/output"));
        assert!(!live.starts_with(state.path()));
        let spool = capture._spool.path().to_path_buf();
        std::fs::write(spool.join("capture.stdout"), "before").unwrap();
        std::fs::write(spool.join("capture.stderr"), "diagnostic").unwrap();
        capture.sync().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(base.with_extension("stdout")).unwrap(),
            "before"
        );
        assert_eq!(
            std::fs::read_to_string(base.with_extension("stderr")).unwrap(),
            "diagnostic"
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(spool.join("capture.stdout"))
            .unwrap()
            .write_all(b" after")
            .unwrap();
        let result = capture.run(async { Err(ExecutionError::Cancelled) }).await;
        assert!(matches!(result, Err(ExecutionError::Cancelled)));
        assert_eq!(
            std::fs::read_to_string(base.with_extension("stdout")).unwrap(),
            "before after"
        );
        assert!(!spool.exists(), "the operation owns and removes its spool");
    }

    #[tokio::test]
    async fn ordinary_shell_and_jobs_without_live_output_need_no_bridge() {
        let output = tempfile::tempdir().unwrap();
        for mut operation in [
            Operation::Shell {
                command: "true".into(),
                timeout_ms: 1000,
            },
            Operation::ManagedShell {
                command: "true".into(),
                timeout_ms: 1000,
                live: None,
            },
        ] {
            assert!(
                JobCapture::prepare(&mut operation, output.path())
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn copies_are_bounded_and_unwritable_host_destinations_fail_closed() {
        let output = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let mut operation = Operation::ManagedShell {
            command: "true".into(),
            timeout_ms: 1000,
            live: Some(state.path().join("job")),
        };
        let mut capture = JobCapture::prepare(&mut operation, output.path())
            .await
            .unwrap()
            .unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(capture._spool.path().join("capture.stdout"))
            .unwrap()
            .set_len(STREAM_LIMIT + 1)
            .unwrap();
        capture.sync().await.unwrap();
        capture.sync().await.unwrap();
        assert_eq!(
            std::fs::metadata(state.path().join("job.stdout"))
                .unwrap()
                .len(),
            STREAM_LIMIT
        );
        drop(capture);
        let mut operation = Operation::ManagedShell {
            command: "true".into(),
            timeout_ms: 1000,
            live: Some(state.path().join("missing/job")),
        };
        assert!(
            JobCapture::prepare(&mut operation, output.path())
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn running_jobs_publish_live_output_before_completion() {
        let output = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let mut operation = Operation::ManagedShell {
            command: "true".into(),
            timeout_ms: 1000,
            live: Some(state.path().join("job")),
        };
        let capture = JobCapture::prepare(&mut operation, output.path())
            .await
            .unwrap()
            .unwrap();
        let spool = capture._spool.path().to_path_buf();
        std::fs::write(spool.join("capture.stdout"), "running").unwrap();
        let (finish, done) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(capture.run(async {
            done.await.unwrap();
            Ok(ExecutionOutput {
                stdout: "running".into(),
                stderr: String::new(),
                exit_code: 0,
                truncated: false,
            })
        }));
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if std::fs::read_to_string(state.path().join("job.stdout")).unwrap() == "running" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(!task.is_finished());
        finish.send(()).unwrap();
        assert_eq!(task.await.unwrap().unwrap().stdout, "running");
        assert!(!spool.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn replacing_a_spool_name_cannot_redirect_host_reads() {
        let output = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let secret = state.path().join("private");
        std::fs::write(&secret, "must not be copied").unwrap();
        let mut operation = Operation::ManagedShell {
            command: "true".into(),
            timeout_ms: 1000,
            live: Some(state.path().join("job")),
        };
        let mut capture = JobCapture::prepare(&mut operation, output.path())
            .await
            .unwrap()
            .unwrap();
        let path = capture._spool.path().join("capture.stdout");
        std::fs::write(&path, "original").unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&secret, &path).unwrap();
        capture.sync().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(state.path().join("job.stdout")).unwrap(),
            "original"
        );
        drop(capture);
        assert_eq!(
            std::fs::read_to_string(secret).unwrap(),
            "must not be copied"
        );
    }

    #[tokio::test]
    async fn concurrent_captures_keep_separate_spools_and_destinations() {
        let output = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let mut left = Operation::ManagedShell {
            command: "true".into(),
            timeout_ms: 1000,
            live: Some(state.path().join("left")),
        };
        let mut right = Operation::ManagedShell {
            command: "true".into(),
            timeout_ms: 1000,
            live: Some(state.path().join("right")),
        };
        let (left, right) = tokio::join!(
            JobCapture::prepare(&mut left, output.path()),
            JobCapture::prepare(&mut right, output.path())
        );
        let mut left = left.unwrap().unwrap();
        let mut right = right.unwrap().unwrap();
        assert_ne!(left._spool.path(), right._spool.path());
        std::fs::write(left._spool.path().join("capture.stdout"), "left").unwrap();
        std::fs::write(right._spool.path().join("capture.stdout"), "right").unwrap();
        let (a, b) = tokio::join!(left.sync(), right.sync());
        a.unwrap();
        b.unwrap();
        assert_eq!(
            std::fs::read_to_string(state.path().join("left.stdout")).unwrap(),
            "left"
        );
        assert_eq!(
            std::fs::read_to_string(state.path().join("right.stdout")).unwrap(),
            "right"
        );
        drop((left, right));
        assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 0);
    }

    use std::io::Write;
}
