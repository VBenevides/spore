use serde_json::Value;
use spore_protocol::{Command, MAX_FRAME_BYTES, Request};
use std::{
    collections::VecDeque,
    io,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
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
        if result.len() + count > MAX_FRAME_BYTES {
            return Err(io::Error::other("server frame exceeds size limit"));
        }
        result.extend_from_slice(&bytes[..count]);
        reader.consume(count);
        if end.is_some() {
            return Ok(Some(result));
        }
    }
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
        let mut input = child.stdin.take().expect("child stdin");
        let mut output = BufReader::new(child.stdout.take().expect("child stdout"));
        let mut errors = BufReader::new(child.stderr.take().expect("child stderr"));
        let (events, rx) = mpsc::channel(64);
        let startup = Arc::new(Mutex::new((false, String::new())));
        let tail: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let reader_startup = startup.clone();
        let diagnostic_startup = startup.clone();
        let diagnostic_tail = tail.clone();
        let out_events = events.clone();
        let reader = tokio::spawn(async move {
            loop {
                match frame(&mut output).await {
                    Ok(Some(bytes)) => match serde_json::from_slice(&bytes) {
                        Ok(value) => {
                            reader_startup.lock().expect("startup diagnostics").0 = true;
                            if out_events.send(ServerMessage::Frame(value)).await.is_err() {
                                break;
                            }
                        }
                        Err(_) => {
                            let _ = out_events
                                .send(ServerMessage::Closed("invalid JSON from server".into()))
                                .await;
                            break;
                        }
                    },
                    Ok(None) => {
                        let _ = out_events
                            .send(ServerMessage::Closed("server exited".into()))
                            .await;
                        break;
                    }
                    Err(error) => {
                        let _ = out_events
                            .send(ServerMessage::Closed(error.to_string()))
                            .await;
                        break;
                    }
                }
            }
        });
        let diagnostic_events = events.clone();
        let diagnostics = tokio::spawn(async move {
            while let Ok(Some(bytes)) = frame(&mut errors).await {
                {
                    let mut startup = diagnostic_startup.lock().expect("startup diagnostics");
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
                    &mut diagnostic_tail.lock().expect("server diagnostics"),
                    &String::from_utf8_lossy(&bytes),
                );
                if diagnostic_events
                    .send(ServerMessage::Diagnostic(
                        String::from_utf8_lossy(&bytes).into_owned(),
                    ))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        let (tx, mut outgoing) = mpsc::channel::<Value>(64);
        let writer = tokio::spawn(async move {
            while let Some(value) = outgoing.recv().await {
                let mut bytes = serde_json::to_vec(&value).map_err(io::Error::other)?;
                bytes.push(b'\n');
                if bytes.len() > MAX_FRAME_BYTES {
                    return Err(io::Error::other("client request exceeds size limit"));
                }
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
        });
        Ok((
            Self {
                tx: Some(tx),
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
        let tx = self
            .tx
            .as_ref()
            .ok_or_else(|| io::Error::other("connection is closed"))?;
        tokio::time::timeout(Duration::from_secs(3), tx.send(value))
            .await
            .map_err(|_| io::Error::other("client request queue stalled"))?
            .map_err(|_| io::Error::other("server input disconnected"))?;
        Ok(id)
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
mod tests {
    use super::*;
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
