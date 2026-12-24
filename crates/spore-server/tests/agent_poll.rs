use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;
type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;

fn config(root: &Path) -> Config {
    let script = root.join("script.json");
    std::fs::write(&script, b"[]").unwrap();
    Config {
        workspace: root.join("work"),
        state_dir: root.join("state"),
        backend: "none".into(),
        delegation_enabled: true,
        script: Some(script),
        ..Default::default()
    }
}

async fn open(config: &Config) -> Application {
    std::fs::create_dir_all(&config.workspace).unwrap();
    Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap()
}

async fn next(lines: &mut Lines, timeout: Duration) -> Value {
    let line = tokio::time::timeout(timeout, lines.next_line())
        .await
        .expect("timed out waiting for server frame")
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn response(
    write: &mut Writer,
    lines: &mut Lines,
    id: &str,
    method: &str,
    params: Value,
) -> Value {
    let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let value = next(lines, Duration::from_secs(5)).await;
        if value["id"] == id {
            return value;
        }
    }
}

async fn wait_for_agents(
    lines: &mut Lines,
    deadline: Instant,
    predicate: impl Fn(&[Value]) -> bool,
) -> Value {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "state update deadline expired");
        let value = next(lines, remaining).await;
        if value["params"]["event"] != "state" {
            continue;
        }
        let snapshot = &value["params"]["data"]["snapshot"];
        let agents = snapshot["delegation"]["agents"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if predicate(&agents) {
            return snapshot.clone();
        }
    }
}

fn record(session_dir: &Path, id: &str, status: &str) {
    std::fs::create_dir_all(session_dir).unwrap();
    for directory in [session_dir.parent().unwrap(), session_dir] {
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = session_dir.join(format!("{id}.json"));
    let event = json!({
        "id": id,
        "task": format!("task {id}"),
        "started": 100,
        "finished": if status == "completed" { 120 } else { 0 },
        "status": status,
        "output": format!("output {id}"),
        "output_truncated": false,
        "error": null,
        "workspace": null,
        "evidence": path,
    });
    std::fs::write(&path, serde_json::to_vec(&event).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

async fn open_server(
    root: &Path,
) -> (
    String,
    Lines,
    Writer,
    tokio::task::JoinHandle<std::io::Result<Option<String>>>,
) {
    let app = open(&config(root)).await;
    let (client, server) = tokio::io::duplex(1 << 20);
    let (read, write) = tokio::io::split(server);
    let task = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let initialized = response(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":1}),
    )
    .await;
    assert!(initialized.get("error").is_none(), "{initialized}");
    let session = initialized["result"]["state"]["session"]
        .as_str()
        .unwrap()
        .to_owned();
    (session, lines, write, task)
}

async fn stop(
    write: &mut Writer,
    lines: &mut Lines,
    task: tokio::task::JoinHandle<std::io::Result<Option<String>>>,
) {
    let _ = response(write, lines, "stop", "shutdown", Value::Null).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}

fn session_dir(root: &Path, session: &str) -> PathBuf {
    root.join("state").join("delegation").join(session)
}

#[tokio::test]
async fn external_record_updates_arrive_quickly_and_partial_records_are_skipped() {
    let root = tempfile::tempdir().unwrap();
    let (session, mut lines, mut write, task) = open_server(root.path()).await;
    let dir = session_dir(root.path(), &session);
    record(&dir, "agent-external", "running");
    let started = Instant::now();
    let snapshot = wait_for_agents(&mut lines, started + Duration::from_secs(2), |agents| {
        agents
            .iter()
            .any(|agent| agent["id"] == "agent-external" && agent["status"] == "running")
    })
    .await;
    assert_eq!(snapshot["delegation"]["agents"][0]["id"], "agent-external");
    // Another process completes the durable record.
    record(&dir, "agent-external", "completed");
    let started = Instant::now();
    wait_for_agents(&mut lines, started + Duration::from_secs(2), |agents| {
        agents
            .iter()
            .any(|agent| agent["id"] == "agent-external" && agent["status"] == "completed")
    })
    .await;

    let partial = dir.join("agent-partial.json");
    std::fs::write(&partial, b"{\"id\":\"agent-partial\"").unwrap();
    std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o600)).unwrap();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let state = response(
        &mut write,
        &mut lines,
        "after-partial",
        "state",
        Value::Null,
    )
    .await;
    let agents = state["result"]["delegation"]["agents"].as_array().unwrap();
    assert!(
        agents.iter().all(|agent| agent["id"] != "agent-partial"),
        "{state}"
    );
    record(&dir, "agent-partial", "completed");
    let started = Instant::now();
    wait_for_agents(&mut lines, started + Duration::from_secs(2), |agents| {
        agents.iter().any(|agent| agent["id"] == "agent-partial")
    })
    .await;
    stop(&mut write, &mut lines, task).await;
}

#[cfg(target_os = "linux")]
struct Watches {
    fd: std::os::fd::RawFd,
}

#[cfg(target_os = "linux")]
impl Watches {
    fn new(paths: &[PathBuf]) -> Self {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(fd >= 0);
        for path in paths {
            let path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
            let watch = unsafe {
                libc::inotify_add_watch(fd, path.as_ptr(), libc::IN_ACCESS | libc::IN_OPEN)
            };
            assert!(watch >= 0, "watch failed for {}", path.to_string_lossy());
        }
        Self { fd }
    }

    fn drain(&self) -> usize {
        let mut total = 0;
        let mut buffer = [0_u8; 8192];
        loop {
            let read = unsafe { libc::read(self.fd, buffer.as_mut_ptr().cast(), buffer.len()) };
            if read > 0 {
                total += read as usize;
            } else {
                break;
            }
        }
        total
    }
}

#[cfg(target_os = "linux")]
impl Drop for Watches {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.fd);
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn idle_server_does_not_read_unchanged_256_record_files() {
    let root = tempfile::tempdir().unwrap();
    let (session, mut lines, mut write, task) = open_server(root.path()).await;
    let dir = session_dir(root.path(), &session);
    let mut paths = Vec::new();
    for index in 0..256 {
        let id = format!("agent-{index:03}");
        record(&dir, &id, "completed");
        paths.push(dir.join(format!("{id}.json")));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    wait_for_agents(&mut lines, deadline, |agents| agents.len() == 256).await;
    let watches = Watches::new(&paths);
    let initial = watches.drain();
    assert_eq!(initial, 0, "no unread events should remain after setup");
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(
        watches.drain(),
        0,
        "idle polling must not open or read unchanged records"
    );
    let state = response(&mut write, &mut lines, "alive", "state", Value::Null).await;
    assert_eq!(
        state["result"]["delegation"]["agents"]
            .as_array()
            .unwrap()
            .len(),
        256
    );
    assert_eq!(dir.read_dir().unwrap().count(), 256);
    stop(&mut write, &mut lines, task).await;
}
