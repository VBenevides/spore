//! Optional OCI command runners. No image pulls, sockets, or credentials enter workers.
use crate::{ExecutionError, ExecutionOutput, ExecutionProfile, quota};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
static NEXT: AtomicU64 = AtomicU64::new(1);
#[derive(Clone)]
pub struct Runtime {
    engine: &'static str,
    image: String,
    pinned: Arc<std::sync::Mutex<Option<String>>>,
}
pub const DEFAULT_PIDS: u32 = 128;
pub const DEFAULT_MEMORY_BYTES: u64 = 1024 * 1024 * 1024;
pub const DEFAULT_CPU_MILLIS: u32 = 1000;
pub const DEFAULT_TMP_BYTES: u64 = 64 * 1024 * 1024;
pub const HOME_TMPFS_BYTES: u64 = 16 * 1024 * 1024;

/// Container limit arguments. Explicit quotas replace defaults. No limit is silently dropped.
pub fn limit_arguments(quota: quota::QuotaRequest) -> Vec<String> {
    let memory = quota.memory_bytes.unwrap_or(DEFAULT_MEMORY_BYTES);
    let cpu_millis = quota.cpu_millis.unwrap_or(DEFAULT_CPU_MILLIS);
    vec![
        "--pids-limit".into(),
        DEFAULT_PIDS.to_string(),
        "--memory".into(),
        memory.to_string(),
        "--cpus".into(),
        format!("{:.3}", f64::from(cpu_millis) / 1000.0),
    ]
}

pub fn tmpfs_arguments(quota: quota::QuotaRequest) -> Vec<String> {
    let tmp = quota.tmp_bytes.unwrap_or(DEFAULT_TMP_BYTES);
    vec![
        "--tmpfs".into(),
        format!("/tmp:rw,nosuid,nodev,size={tmp},mode=1777"),
        "--tmpfs".into(),
        format!("/home/agent:rw,nosuid,nodev,size={HOME_TMPFS_BYTES},mode=1777"),
    ]
}

impl Runtime {
    pub fn new(engine: &str, image: &str) -> Result<Self, ExecutionError> {
        let engine = match engine {
            "docker" => "docker",
            "podman" => "podman",
            _ => {
                return Err(ExecutionError::Denied(
                    "unsupported container runtime".into(),
                ));
            }
        };
        if image.is_empty()
            || image.len() > 256
            || image.starts_with('-')
            || !image
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"/._:@-".contains(&byte))
        {
            return Err(ExecutionError::Denied(
                "invalid explicit local container image".into(),
            ));
        }
        #[cfg(not(target_os = "linux"))]
        return Err(ExecutionError::Denied(
            "container backends require Linux".into(),
        ));
        Ok(Self {
            engine,
            image: image.into(),
            pinned: Arc::new(std::sync::Mutex::new(None)),
        })
    }
    pub fn name(&self) -> &'static str {
        self.engine
    }
    fn command(&self) -> Command {
        Command::from(engine_command(self.engine))
    }
    /// Resolve the local image id and keep it for the whole session. A pull or
    /// an identity change is refused.
    async fn pin_image(
        &self,
        cancel: CancellationToken,
        lifetime: CancellationToken,
    ) -> Result<String, ExecutionError> {
        let lock_error = || ExecutionError::Denied("container image lock failed".into());
        let selected = self
            .pinned
            .lock()
            .map_err(|_| lock_error())?
            .clone()
            .unwrap_or_else(|| self.image.clone());
        let mut inspect = self.command();
        inspect.args(["image", "inspect", "--format", "{{.Id}}", &selected]);
        let inspected = crate::process::supervise(inspect, 5000, cancel, lifetime, 4096).await?;
        let image = inspected.stdout.trim();
        let valid = image.strip_prefix("sha256:").is_some_and(|hash| {
            hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
        if inspected.exit_code != 0 || !valid {
            return Err(ExecutionError::Denied(
                "container image is unavailable locally; no pull or backend fallback was attempted"
                    .into(),
            ));
        }
        let mut pinned = self.pinned.lock().map_err(|_| lock_error())?;
        if pinned.as_ref().is_some_and(|expected| expected != image) {
            return Err(ExecutionError::Denied(
                "container image identity changed".into(),
            ));
        }
        *pinned = Some(image.into());
        Ok(image.to_owned())
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute(
        &self,
        profile: &ExecutionProfile,
        worker: &Path,
        output: &Path,
        request: &Path,
        masks: &[(PathBuf, bool)],
        empty: &Path,
        timeout: u64,
        quota: quota::QuotaRequest,
        cancel: CancellationToken,
        lifetime: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        if profile.ssh_agent.is_some() {
            return Err(ExecutionError::Denied(
                "SSH agent forwarding is unsupported by Docker/Podman: daemon-local socket mounts cannot be guaranteed".into(),
            ));
        }
        let image = self.pin_image(cancel.clone(), lifetime.clone()).await?;
        let name = format!(
            "spore-{}-{:x}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|error| ExecutionError::Failed(error.to_string()))?
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let mut guard = Cleanup {
            engine: self.engine,
            name: name.clone(),
            armed: true,
        };
        let mut command = self.command();
        command.args([
            "run",
            "--pull=never",
            "--rm",
            "--name",
            &name,
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--stop-timeout=1",
            "--workdir=/workspace",
            "--entrypoint=/spore-worker",
        ]);
        command.args(limit_arguments(quota));
        if self.engine == "podman" {
            command.arg("--userns=keep-id");
        }
        #[cfg(unix)]
        {
            command
                .arg("--user")
                .arg(format!("{}:{}", unsafe { libc::geteuid() }, unsafe {
                    libc::getegid()
                }));
        }
        command.args(tmpfs_arguments(quota));
        command.args([
            "--env",
            "PATH=/usr/bin:/bin",
            "--env",
            "HOME=/home/agent",
            "--env",
            "TMPDIR=/tmp",
            "--env",
            "SPORE_OUTPUT_DIR=/output",
        ]);
        mount(&mut command, Path::new("/usr"), "/usr", true)?;
        mount(&mut command, &profile.workspace, "/workspace", false)?;
        mount(&mut command, worker, "/spore-worker", true)?;
        mount(&mut command, output, "/output", false)?;
        mount(&mut command, request, "/run/spore-request.json", true)?;
        for (index, root) in profile.read_only_roots.iter().enumerate() {
            mount(&mut command, root, &format!("/references/{index}"), true)?;
        }
        for (destination, is_dir) in masks {
            mount(
                &mut command,
                if *is_dir {
                    empty
                } else {
                    Path::new("/dev/null")
                },
                destination
                    .to_str()
                    .ok_or_else(|| ExecutionError::Denied("non-UTF8 container path".into()))?,
                true,
            )?;
        }
        command.arg(image).arg("--execution-worker");
        let result = crate::process::supervise_with_ceiling(
            command,
            timeout,
            cancel,
            lifetime,
            1_048_576,
            crate::limits::Limits::default(),
            true,
        )
        .await;
        let mut cleanup = self.command();
        cleanup.args(["rm", "--force", &name]);
        let removed = crate::process::supervise(
            cleanup,
            5000,
            CancellationToken::new(),
            CancellationToken::new(),
            4096,
        )
        .await;
        // --rm can already have removed it. Check absence without treating a missing ID as a leak.
        let mut check = self.command();
        check.args([
            "container",
            "ls",
            "--all",
            "--filter",
            &format!("name={name}"),
            "--format",
            "{{.Names}}",
        ]);
        let absent = crate::process::supervise(
            check,
            5000,
            CancellationToken::new(),
            CancellationToken::new(),
            4096,
        )
        .await
        .map_err(|cleanup| {
            ExecutionError::Failed(match &result {
                Ok(_) => format!("container cleanup verification failed: {cleanup}"),
                Err(error) => format!("{error}; container cleanup verification failed: {cleanup}"),
            })
        })?;
        if absent.exit_code != 0 || absent.stdout.lines().any(|line| line == name) {
            return Err(ExecutionError::Failed(match result {
                Ok(_) => "container cleanup could not be verified after execution".into(),
                Err(error) => format!("{error}; container cleanup could not be verified"),
            }));
        }
        let _ = removed;
        guard.armed = false;
        result
    }
}
fn mount(
    command: &mut Command,
    source: &Path,
    destination: &str,
    read_only: bool,
) -> Result<(), ExecutionError> {
    let source = source
        .to_str()
        .filter(|path| !path.contains([',', '\n', '\r']))
        .ok_or_else(|| ExecutionError::Denied("unsupported container mount path".into()))?;
    if destination.contains([',', '\n', '\r']) {
        return Err(ExecutionError::Denied(
            "unsupported container destination".into(),
        ));
    }
    command.arg("--mount").arg(format!(
        "type=bind,src={source},dst={destination}{}",
        if read_only { ",readonly" } else { "" }
    ));
    Ok(())
}
fn engine_command(engine: &str) -> std::process::Command {
    let mut command = std::process::Command::new(format!("/usr/bin/{engine}"));
    command.env_clear().env("PATH", "/usr/bin:/bin");
    if engine == "docker" {
        command.args(["--host", "unix:///var/run/docker.sock"]);
    } else {
        for key in ["HOME", "XDG_RUNTIME_DIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
    }
    command
}
struct Cleanup {
    engine: &'static str,
    name: String,
    armed: bool,
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let engine = self.engine;
        let name = self.name.clone();
        let _ = std::thread::Builder::new()
            .name("spore-container-cleanup".into())
            .spawn(move || {
                if let Ok(mut child) = engine_command(engine)
                    .args(["rm", "--force", &name])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    for _ in 0..100 {
                        if child.try_wait().ok().flatten().is_some() {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                }
            });
    }
}
