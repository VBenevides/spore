//! Private cross-process ownership and bounded shared proxy reports.
use super::Listener;
use serde_json::{Value, json};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{io::AsyncReadExt, net::UnixListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;

fn directory(state: &Path) -> PathBuf {
    spore_harness::state::auth_dir(state).join("api-proxy")
}
fn validate(file: &File) -> io::Result<()> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other(
            "Proxy state must be a private regular file",
        ));
    }
    Ok(())
}
fn lock_file(state: &Path, create: bool) -> io::Result<File> {
    let dir = directory(state);
    for path in [state, &spore_harness::state::auth_dir(state), &dir] {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(io::Error::other(
                    "Proxy state directories must not be symlinks",
                ));
            }
            Ok(_) => {}
            Err(error) if create && error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        spore_harness::state::ensure_private_dir(path)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join("owner.lock"))?;
    validate(&file)?;
    Ok(file)
}

pub struct Lease(File);
impl Lease {
    pub fn acquire(state: &Path) -> io::Result<Self> {
        let file = lock_file(state, true)?;
        file.try_lock().map_err(|_| {
            io::Error::other("An API proxy is already running for this state directory")
        })?;
        Ok(Self(file))
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub fn running(state: &Path) -> io::Result<bool> {
    let file = match lock_file(state, false) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match file.try_lock() {
        Ok(()) => {
            file.unlock()?;
            Ok(false)
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

pub fn report(state: &Path) -> io::Result<Option<Value>> {
    let live = running(state)?;
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory(state).join("status.json"))
    {
        Ok(file) => file,
        Err(error) if !live && error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    validate(&file)?;
    let mut bytes = Vec::new();
    file.take(65537).read_to_end(&mut bytes)?;
    if bytes.len() > 65536 {
        return Err(io::Error::other("Proxy report exceeds the size limit"));
    }
    let mut value: Value = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if !live {
        value["enabled"] = json!(false);
        value["active_configuration"] = Value::Null;
        if let Some(logs) = value["logs"].as_array_mut() {
            for log in logs.iter_mut().filter(|log| log["status"].is_null()) {
                log["status"] = json!(499);
                log["error"] = json!("Proxy stopped before response completion");
            }
        }
    }
    Ok(Some(value))
}

#[derive(Clone)]
pub struct Reports(Arc<Mutex<(PathBuf, Value, u64)>>);
impl Reports {
    pub fn new(state: &Path, status: Value) -> io::Result<Self> {
        let reports = Self(Arc::new(Mutex::new((directory(state), status, 0))));
        reports.save()?;
        Ok(reports)
    }
    fn write(dir: &Path, value: &Value) -> io::Result<()> {
        let path = dir.join(format!("report-{:016x}.tmp", rand::random::<u64>()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        let result = (|| {
            file.write_all(&serde_json::to_vec(value)?)?;
            std::fs::rename(&path, dir.join("status.json"))
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(path);
        }
        result
    }
    fn save(&self) -> io::Result<()> {
        let state = self.0.lock().expect("proxy report lock");
        Self::write(&state.0, &state.1)
    }
    pub fn begin(&self, method: &str, path: &str, model: &str) -> u64 {
        let mut state = self.0.lock().expect("proxy report lock");
        state.2 += 1;
        let id = state.2;
        let logs = state.1["logs"].as_array_mut().expect("proxy logs array");
        if logs.len() == 30 {
            logs.remove(0);
        }
        logs.push(json!({
            "time": SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            "id": id, "duration_ms": null,
            "call": format!("{method} {path}"), "model": model, "status": null, "error": null,
        }));
        if Self::write(&state.0, &state.1).is_err() {
            state.1["log_error"] = json!("Proxy log storage is unavailable");
        }
        id
    }
    pub fn finish(&self, id: u64, status: u16, started: Instant, error: Option<&str>) {
        let mut state = self.0.lock().expect("proxy report lock");
        if let Some(entry) = state.1["logs"]
            .as_array_mut()
            .expect("proxy logs array")
            .iter_mut()
            .find(|entry| entry["id"] == id)
        {
            entry["status"] = json!(status);
            entry["duration_ms"] =
                json!(started.elapsed().as_millis().min(u64::MAX as u128) as u64);
            entry["error"] = json!(error);
        }
        if Self::write(&state.0, &state.1).is_err() {
            state.1["log_error"] = json!("Proxy log storage is unavailable");
        }
    }
}

pub struct Owner {
    cancel: CancellationToken,
    task: JoinHandle<()>,
}
impl Owner {
    pub async fn start(state: &Path, lease: Lease, listener: Listener) -> io::Result<Self> {
        let path = directory(state).join("control.sock");
        let socket = (|| {
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.file_type().is_socket() => std::fs::remove_file(&path)?,
                Ok(_) => return Err(io::Error::other("Proxy control path is not a socket")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let socket = UnixListener::bind(&path)?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            Ok(socket)
        })();
        let socket = match socket {
            Ok(socket) => socket,
            Err(error) => {
                listener.stop().await;
                return Err(error);
            }
        };
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let task = tokio::spawn(async move {
            let mut acknowledgement = None;
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    accepted = socket.accept() => {
                        let Ok((mut stream, _)) = accepted else { break; };
                        let mut command = [0u8; 4];
                        if tokio::time::timeout(Duration::from_millis(250), stream.read_exact(&mut command))
                            .await.is_ok_and(|result| result.is_ok()) && &command == b"stop" {
                                acknowledgement = Some(stream); break;
                            }
                    }
                }
            }
            listener.stop().await;
            let _ = std::fs::remove_file(path);
            drop(lease);
            drop(acknowledgement);
        });
        Ok(Self { cancel, task })
    }
    pub async fn stop(mut self) {
        self.cancel.cancel();
        let _ = (&mut self.task).await;
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub async fn stop_shared(state: &Path) -> io::Result<()> {
    use tokio::io::AsyncWriteExt;
    if !running(state)? {
        return Ok(());
    }
    let mut stream = tokio::net::UnixStream::connect(directory(state).join("control.sock")).await?;
    stream.write_all(b"stop").await?;
    // EOF confirms listener shutdown and lease release.
    let mut byte = [0];
    let _ = stream.read(&mut byte).await?;
    Ok(())
}
