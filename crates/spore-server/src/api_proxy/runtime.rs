//! Private cross-process ownership and bounded shared proxy reports.
use super::Listener;
use serde_json::{Value, json};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    thread,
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
pub struct Reports(Arc<ReportsInner>);
pub(crate) type Writer = Arc<dyn Fn(&Path, &Value) -> io::Result<()> + Send + Sync>;

struct PendingState {
    value: Option<Value>,
    closed: bool,
    queued: u64,
    written: u64,
}
struct Pending {
    slot: Mutex<PendingState>,
    ready: Condvar,
}
impl Pending {
    fn new() -> Self {
        Self {
            slot: Mutex::new(PendingState {
                value: None,
                closed: false,
                queued: 0,
                written: 0,
            }),
            ready: Condvar::new(),
        }
    }
    fn send(&self, value: Value) -> u64 {
        let mut slot = self.slot.lock().expect("proxy report queue lock");
        slot.value = Some(value);
        slot.queued += 1;
        let sequence = slot.queued;
        self.ready.notify_one();
        sequence
    }
    fn close(&self) {
        let mut slot = self.slot.lock().expect("proxy report queue lock");
        slot.closed = true;
        self.ready.notify_all();
    }
    fn next(&self) -> Option<(u64, Value)> {
        let mut slot = self.slot.lock().expect("proxy report queue lock");
        loop {
            if let Some(value) = slot.value.take() {
                return Some((slot.queued, value));
            }
            if slot.closed {
                return None;
            }
            slot = self.ready.wait(slot).expect("proxy report queue wait");
        }
    }
    fn written(&self, sequence: u64) {
        let mut slot = self.slot.lock().expect("proxy report queue lock");
        slot.written = slot.written.max(sequence);
        self.ready.notify_all();
    }
    fn wait(&self, sequence: u64) {
        let mut slot = self.slot.lock().expect("proxy report queue lock");
        while slot.written < sequence {
            slot = self.ready.wait(slot).expect("proxy report queue wait");
        }
    }
}

struct ReportsInner {
    state: Arc<Mutex<(PathBuf, Value, u64)>>,
    pending: Arc<Pending>,
    writer: Option<thread::JoinHandle<()>>,
}
impl Drop for ReportsInner {
    fn drop(&mut self) {
        self.pending.close();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

impl Reports {
    pub fn new(state: &Path, status: Value) -> io::Result<Self> {
        Self::with_writer(state, status, Arc::new(Self::write))
    }
    pub(crate) fn with_writer(state: &Path, status: Value, writer: Writer) -> io::Result<Self> {
        let state = Arc::new(Mutex::new((directory(state), status, 0)));
        {
            let state = state.lock().expect("proxy report lock");
            writer(&state.0, &state.1)?;
        }
        let pending = Arc::new(Pending::new());
        let thread_state = state.clone();
        let thread_pending = pending.clone();
        let thread_writer = writer.clone();
        let writer = thread::Builder::new()
            .name("spore-proxy-reports".into())
            .spawn(move || {
                while let Some((sequence, value)) = thread_pending.next() {
                    // Do not hold the report state lock while the writer performs
                    // I/O. A slow disk must not block begin or finish calls.
                    let directory = thread_state.lock().expect("proxy report lock").0.clone();
                    let result = thread_writer(&directory, &value);
                    if result.is_err() {
                        thread_state.lock().expect("proxy report lock").1["log_error"] =
                            json!("Proxy log storage is unavailable");
                    }
                    thread_pending.written(sequence);
                }
            })?;
        Ok(Self(Arc::new(ReportsInner {
            state,
            pending,
            writer: Some(writer),
        })))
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
    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> Value {
        self.0.state.lock().expect("proxy report lock").1.clone()
    }
    pub(crate) fn flush(&self) {
        let value = self.0.state.lock().expect("proxy report lock").1.clone();
        let sequence = self.0.pending.send(value);
        self.0.pending.wait(sequence);
    }
    pub fn begin(&self, method: &str, path: &str, model: &str) -> u64 {
        let (id, value) = {
            let mut state = self.0.state.lock().expect("proxy report lock");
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
            (id, state.1.clone())
        };
        self.0.pending.send(value);
        id
    }
    pub fn finish(&self, id: u64, status: u16, started: Instant, error: Option<&str>) {
        let value = {
            let mut state = self.0.state.lock().expect("proxy report lock");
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
            state.1.clone()
        };
        self.0.pending.send(value);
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
