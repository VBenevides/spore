use serde_json::Value;
use spore_protocol::{Command, Request};
use std::{
    collections::VecDeque,
    io,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::{Child, Command as Process},
    sync::mpsc,
    task::JoinHandle,
};

pub mod ssh;

pub enum ServerMessage {
    Frame(Value),
    Diagnostic(String),
    Closed(String),
}
pub struct Connection {
    tx: Option<mpsc::Sender<Value>>,
    /// Ordered requests not yet accepted by the writer queue. Sending appends
    /// here first and only then drains, so a full queue never reorders commands
    /// and never blocks the caller that draws the UI.
    pending: VecDeque<Value>,
    child: Child,
    reader: JoinHandle<()>,
    diagnostics: JoinHandle<()>,
    writer: JoinHandle<io::Result<()>>,
    next_id: u64,
    startup: Arc<Mutex<(bool, String)>>,
    /// The last stderr lines, kept after startup. A replacement server explains
    /// a fatal startup error on stderr only, so the exit message names it.
    tail: Arc<Mutex<VecDeque<String>>>,
}
const TAIL_LINES: usize = 8;
const TAIL_LINE_CHARS: usize = 400;
/// Requests that may wait for the writer queue before the client reports a stall.
const MAX_PENDING: usize = 64;
fn remember(tail: &mut VecDeque<String>, text: &str) {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        tail.push_back(line.chars().take(TAIL_LINE_CHARS).collect());
    }
    while tail.len() > TAIL_LINES {
        tail.pop_front();
    }
}
/// The most recent server stderr outranks the first-start banner: only the
/// newest lines can explain why the process that just exited failed.
fn failure_detail(startup: &str, tail: &VecDeque<String>) -> String {
    let recent = tail
        .iter()
        .rev()
        .take(3)
        .rev()
        .cloned()
        .collect::<Vec<_>>()
        .join("; ");
    if recent.trim().is_empty() {
        crate::sanitize(startup.trim())
    } else {
        crate::sanitize(recent.trim())
    }
}
async fn frame<R: AsyncBufRead + Unpin>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut result = vec![];
    loop {
        let bytes = reader.fill_buf().await?;
        if bytes.is_empty() {
            return if result.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::other("incomplete server frame"))
            };
        }
        let end = bytes.iter().position(|b| *b == b'\n');
        let count = end.map_or(bytes.len(), |i| i + 1);
        result.extend_from_slice(&bytes[..count]);
        reader.consume(count);
        if end.is_some() {
            return Ok(Some(result));
        }
    }
}
async fn read_server<R: AsyncBufRead + Unpin>(
    mut output: R,
    events: mpsc::Sender<ServerMessage>,
    startup: Arc<Mutex<(bool, String)>>,
) {
    loop {
        match frame(&mut output).await {
            Ok(Some(bytes)) => match serde_json::from_slice(&bytes) {
                Ok(value) => {
                    startup.lock().expect("startup diagnostics").0 = true;
                    if events.send(ServerMessage::Frame(value)).await.is_err() {
                        break;
                    }
                }
                Err(_) => {
                    let _ = events
                        .send(ServerMessage::Closed("invalid JSON from server".into()))
                        .await;
                    break;
                }
            },
            Ok(None) => {
                let _ = events
                    .send(ServerMessage::Closed("server exited".into()))
                    .await;
                break;
            }
            Err(error) => {
                let _ = events.send(ServerMessage::Closed(error.to_string())).await;
                break;
            }
        }
    }
}

async fn read_diagnostics<R: AsyncBufRead + Unpin>(
    mut errors: R,
    events: mpsc::Sender<ServerMessage>,
    startup: Arc<Mutex<(bool, String)>>,
    tail: Arc<Mutex<VecDeque<String>>>,
) {
    while let Ok(Some(bytes)) = frame(&mut errors).await {
        {
            let mut startup = startup.lock().expect("startup diagnostics");
            if !startup.0 {
                for c in String::from_utf8_lossy(&bytes).chars() {
                    if startup.1.len() + c.len_utf8() > 8192 {
                        break;
                    }
                    startup.1.push(c);
                }
            }
        }
        remember(
            &mut tail.lock().expect("server diagnostics"),
            &String::from_utf8_lossy(&bytes),
        );
        if events
            .send(ServerMessage::Diagnostic(
                String::from_utf8_lossy(&bytes).into_owned(),
            ))
            .await
            .is_err()
        {
            break;
        }
    }
}

async fn write_requests<W: AsyncWrite + Unpin>(
    mut input: W,
    mut outgoing: mpsc::Receiver<Value>,
    events: mpsc::Sender<ServerMessage>,
) -> io::Result<()> {
    while let Some(value) = outgoing.recv().await {
        let mut bytes = serde_json::to_vec(&value).map_err(io::Error::other)?;
        bytes.push(b'\n');
        let result = tokio::time::timeout(Duration::from_secs(3), async {
            input.write_all(&bytes).await?;
            input.flush().await
        })
        .await;
        match result {
            Ok(Ok(())) => {}
            _ => {
                let _ = events
                    .send(ServerMessage::Closed("cannot write to server".into()))
                    .await;
                return Err(io::Error::other("server input failed"));
            }
        }
    }
    Ok(())
}

impl Connection {
    pub fn spawn(
        program: &Path,
        args: &[String],
    ) -> io::Result<(Self, mpsc::Receiver<ServerMessage>)> {
        let mut command = Process::new(program);
        command.args(args);
        Self::spawn_process(command)
    }
    pub fn spawn_ssh(
        host: &str,
        program: &Path,
        args: &[String],
    ) -> io::Result<(Self, mpsc::Receiver<ServerMessage>)> {
        let args = ssh::arguments(host, program, args)?;
        let mut command = Process::new("/usr/bin/ssh");
        command
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "C.UTF-8");
        for key in ["HOME", "SSH_AUTH_SOCK"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        Self::spawn_process(command)
    }
    fn spawn_process(mut command: Process) -> io::Result<(Self, mpsc::Receiver<ServerMessage>)> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let input = child.stdin.take().expect("child stdin");
        let output = BufReader::new(child.stdout.take().expect("child stdout"));
        let errors = BufReader::new(child.stderr.take().expect("child stderr"));
        let (events, rx) = mpsc::channel(64);
        let startup = Arc::new(Mutex::new((false, String::new())));
        let tail: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let reader = tokio::spawn(read_server(output, events.clone(), startup.clone()));
        let diagnostics = tokio::spawn(read_diagnostics(
            errors,
            events.clone(),
            startup.clone(),
            tail.clone(),
        ));
        let (tx, outgoing) = mpsc::channel::<Value>(64);
        let writer = tokio::spawn(write_requests(input, outgoing, events));
        Ok((
            Self {
                tx: Some(tx),
                pending: VecDeque::new(),
                child,
                reader,
                diagnostics,
                writer,
                next_id: 0,
                startup,
                tail,
            },
            rx,
        ))
    }
    pub async fn send(&mut self, command: Command) -> io::Result<String> {
        self.next_id += 1;
        let id = self.next_id.to_string();
        let value = serde_json::to_value(Request {
            jsonrpc: "2.0".into(),
            id: id.clone(),
            command,
        })
        .map_err(io::Error::other)?;
        self.enqueue(value)?;
        Ok(id)
    }
    /// Append in order, then drain what the writer accepts now. A full queue
    /// returns an error instead of waiting, so drawing and key handling continue.
    fn enqueue(&mut self, value: Value) -> io::Result<()> {
        if self.tx.is_none() {
            return Err(io::Error::other("connection is closed"));
        }
        if self.pending.len() >= MAX_PENDING {
            return Err(io::Error::other("client request queue is full"));
        }
        self.pending.push_back(value);
        self.flush_pending()
    }
    /// Move queued requests to the writer while it has room. Ordering is stable
    /// because new requests join the back of this queue first.
    pub fn flush_pending(&mut self) -> io::Result<()> {
        let Some(tx) = self.tx.as_ref() else {
            self.pending.clear();
            return Err(io::Error::other("connection is closed"));
        };
        while let Some(front) = self.pending.front() {
            match tx.try_send(front.clone()) {
                Ok(()) => {
                    self.pending.pop_front();
                }
                Err(mpsc::error::TrySendError::Full(_)) => return Ok(()),
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.pending.clear();
                    return Err(io::Error::other("server input disconnected"));
                }
            }
        }
        Ok(())
    }
    pub fn has_pending_requests(&self) -> bool {
        !self.pending.is_empty()
    }
    pub async fn close(mut self) -> io::Result<()> {
        let _ = self.send(Command::Shutdown).await;
        drop(self.tx.take());
        let written = tokio::time::timeout(Duration::from_secs(4), &mut self.writer).await;
        if written.is_err() {
            self.writer.abort();
        }
        let status = tokio::time::timeout(Duration::from_secs(10), self.child.wait()).await;
        let _ = tokio::time::timeout(Duration::from_millis(250), &mut self.diagnostics).await;
        self.reader.abort();
        self.diagnostics.abort();
        // The server prints this line at exit, after the screen is restored.
        if std::env::var_os("SPORE_UI_TIMING").is_some_and(|value| value == "1") {
            for line in self.tail.lock().expect("server diagnostics").iter() {
                if line.starts_with("server timing:") {
                    eprintln!("{}", line.trim_end());
                }
            }
        }
        match status {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(status)) => {
                let detail = failure_detail(
                    &self.startup.lock().expect("startup diagnostics").1,
                    &self.tail.lock().expect("server diagnostics"),
                );
                Err(io::Error::other(if detail.is_empty() {
                    format!("server exited with {status}")
                } else {
                    format!("server exited with {status}: {detail}")
                }))
            }
            Ok(Err(error)) => Err(error),
            Err(_) => {
                let _ = self.child.kill().await;
                Err(io::Error::other("server shutdown deadline exceeded"))
            }
        }
    }
}
#[cfg(test)]
mod pending_tests {
    use super::*;
    fn connection(tx: mpsc::Sender<Value>) -> Connection {
        Connection {
            tx: Some(tx),
            pending: VecDeque::new(),
            child: Process::new("true").spawn().unwrap(),
            reader: tokio::spawn(async {}),
            diagnostics: tokio::spawn(async {}),
            writer: tokio::spawn(async { Ok(()) }),
            next_id: 0,
            startup: Arc::default(),
            tail: Arc::default(),
        }
    }
    #[tokio::test]
    async fn full_queue_keeps_order_and_never_blocks() {
        let (tx, mut rx) = mpsc::channel::<Value>(1);
        let mut connection = connection(tx);
        for n in 0..3 {
            connection.enqueue(serde_json::json!(n)).unwrap();
        }
        assert!(connection.has_pending_requests());
        assert_eq!(rx.try_recv().unwrap(), serde_json::json!(0));
        connection.flush_pending().unwrap();
        assert_eq!(rx.try_recv().unwrap(), serde_json::json!(1));
        connection.flush_pending().unwrap();
        assert_eq!(rx.try_recv().unwrap(), serde_json::json!(2));
        assert!(!connection.has_pending_requests());
    }
    #[tokio::test]
    async fn a_bounded_queue_reports_a_stall_instead_of_waiting() {
        let (tx, _rx) = mpsc::channel::<Value>(1);
        let mut connection = connection(tx);
        connection.pending = (0..MAX_PENDING).map(|n| serde_json::json!(n)).collect();
        assert_eq!(
            connection
                .enqueue(serde_json::json!("overflow"))
                .unwrap_err()
                .to_string(),
            "client request queue is full"
        );
    }
    #[tokio::test]
    async fn a_closed_writer_is_reported_without_dropping_the_error() {
        let (tx, rx) = mpsc::channel::<Value>(1);
        drop(rx);
        let mut connection = connection(tx);
        assert_eq!(
            connection
                .enqueue(serde_json::json!(0))
                .unwrap_err()
                .to_string(),
            "server input disconnected"
        );
        assert!(!connection.has_pending_requests());
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn server_reader_marks_startup_and_reports_eof() {
        let (tx, mut rx) = mpsc::channel(4);
        let startup = Arc::new(Mutex::new((false, String::new())));
        read_server(&b"{\"ready\":true}\n"[..], tx, startup.clone()).await;
        assert!(startup.lock().unwrap().0);
        assert!(
            matches!(rx.recv().await, Some(ServerMessage::Frame(value)) if value["ready"] == true)
        );
        assert!(
            matches!(rx.recv().await, Some(ServerMessage::Closed(reason)) if reason == "server exited")
        );
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn invalid_server_json_stops_before_the_next_frame() {
        let (tx, mut rx) = mpsc::channel(4);
        let startup = Arc::new(Mutex::new((false, String::new())));
        read_server(&b"invalid\n{}\n"[..], tx, startup.clone()).await;
        assert!(!startup.lock().unwrap().0);
        assert!(
            matches!(rx.recv().await, Some(ServerMessage::Closed(reason)) if reason == "invalid JSON from server")
        );
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn server_reader_accepts_large_unicode_json_and_preserves_frames() {
        let value = serde_json::json!({"text": "🦀é".repeat(200_000)});
        let mut bytes = serde_json::to_vec(&value).unwrap();
        assert!(bytes.len() > 1024 * 1024);
        bytes.extend_from_slice(b"\n{}\n");
        let (tx, mut rx) = mpsc::channel(4);
        let startup = Arc::new(Mutex::new((false, String::new())));
        read_server(
            BufReader::with_capacity(7, bytes.as_slice()),
            tx,
            startup.clone(),
        )
        .await;
        assert!(startup.lock().unwrap().0);
        assert!(matches!(rx.recv().await, Some(ServerMessage::Frame(actual)) if actual == value));
        assert!(
            matches!(rx.recv().await, Some(ServerMessage::Frame(actual)) if actual == serde_json::json!({}))
        );
        assert!(
            matches!(rx.recv().await, Some(ServerMessage::Closed(reason)) if reason == "server exited")
        );
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn server_reader_rejects_unterminated_json() {
        let (tx, mut rx) = mpsc::channel(4);
        let startup = Arc::new(Mutex::new((false, String::new())));
        read_server(&b"{\"ready\":true}"[..], tx, startup.clone()).await;
        assert!(!startup.lock().unwrap().0);
        assert!(
            matches!(rx.recv().await, Some(ServerMessage::Closed(reason)) if reason == "incomplete server frame")
        );
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn request_writer_accepts_large_unicode_json_and_preserves_frames() {
        let value = serde_json::json!({"text": "🦀é".repeat(200_000)});
        let mut expected = serde_json::to_vec(&value).unwrap();
        assert!(expected.len() > 1024 * 1024);
        expected.extend_from_slice(b"\n{}\n");
        let (tx, outgoing) = mpsc::channel(2);
        tx.send(value).await.unwrap();
        tx.send(serde_json::json!({})).await.unwrap();
        drop(tx);
        let (events, mut rx) = mpsc::channel(4);
        let (input, mut output) = tokio::io::duplex(127);
        let writer = tokio::spawn(write_requests(input, outgoing, events));
        let mut actual = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::io::AsyncReadExt::read_to_end(&mut output, &mut actual)
                .await
                .unwrap();
            writer.await.unwrap().unwrap();
        })
        .await
        .unwrap();
        assert_eq!(actual, expected);
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn diagnostic_capture_bounds_unicode_and_stops_at_startup() {
        let (tx, mut rx) = mpsc::channel(4);
        let startup = Arc::new(Mutex::new((false, String::new())));
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let text = format!("{}\n", "é".repeat(5000));
        read_diagnostics(text.as_bytes(), tx, startup.clone(), tail.clone()).await;
        assert_eq!(startup.lock().unwrap().1.len(), 8192);
        assert_eq!(
            tail.lock().unwrap().back().unwrap().chars().count(),
            TAIL_LINE_CHARS
        );
        assert!(matches!(rx.recv().await, Some(ServerMessage::Diagnostic(value)) if value == text));
        startup.lock().unwrap().0 = true;
        let (tx, mut rx) = mpsc::channel(4);
        read_diagnostics(&b"after startup\n"[..], tx, startup.clone(), tail.clone()).await;
        assert_eq!(startup.lock().unwrap().1.len(), 8192);
        assert_eq!(tail.lock().unwrap().back().unwrap(), "after startup");
        assert!(
            matches!(rx.recv().await, Some(ServerMessage::Diagnostic(value)) if value == "after startup\n")
        );
    }

    #[test]
    fn the_newest_stderr_lines_explain_the_exit() {
        let mut tail = VecDeque::new();
        remember(
            &mut tail,
            "UNSANDBOXED: commands run with host-user permissions.\n",
        );
        remember(&mut tail, "spore-server: session does not exist\n");
        assert_eq!(
            failure_detail("first-start banner", &tail),
            "UNSANDBOXED: commands run with host-user permissions.; spore-server: session does not exist"
        );
        assert_eq!(
            failure_detail("first-start banner", &VecDeque::new()),
            "first-start banner"
        );
    }
    #[test]
    fn the_tail_keeps_only_the_last_bounded_lines() {
        let mut tail = VecDeque::new();
        for index in 0..32 {
            remember(&mut tail, &format!("line {index}"));
        }
        assert_eq!(tail.len(), TAIL_LINES);
        assert_eq!(tail.back().unwrap(), "line 31");
        remember(&mut tail, &"x".repeat(TAIL_LINE_CHARS + 50));
        assert_eq!(tail.back().unwrap().chars().count(), TAIL_LINE_CHARS);
    }
}
