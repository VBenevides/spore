use crate::{
    ExecutionError, ExecutionOutput, ExecutionProfile, LspAction, Operation, resolve_path,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex as StdMutex, Weak},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
    task::{AbortHandle, JoinHandle},
};
use tokio_util::sync::CancellationToken;

const MAX_OUTPUT_BYTES: usize = 48_000;
const MAX_PAYLOAD_BYTES: usize = 32_000;
const MAX_LOCATIONS: usize = 200;
const MAX_DOCUMENT_SYMBOLS: usize = 200;
const MAX_SYMBOL_DEPTH: usize = 16;
const MAX_WORKSPACE_SYMBOLS: usize = 200;
const MAX_SIGNATURES: usize = 16;
const MAX_SIGNATURE_PARAMETERS: usize = 64;
const MAX_HOVER_PARTS: usize = 64;
const MAX_DIAGNOSTICS: usize = 200;
const MAX_FORMAT_EDITS: usize = 256;
const MAX_RENAME_FILES: usize = 32;
const MAX_RENAME_EDITS: usize = 256;
const MAX_EDIT_TEXT_BYTES: usize = 1_048_576;
const MAX_DISPLAY_BYTES: usize = 4096;
const MAX_URI_BYTES: usize = 4096;
const MAX_QUERY_BYTES: usize = 256;
const MAX_NEW_NAME_BYTES: usize = 256;
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const STDERR_EXCERPT_LIMIT: usize = 16_385;

fn failed(message: impl Into<String>) -> ExecutionError {
    ExecutionError::Failed(message.into())
}

fn denied(message: impl Into<String>) -> ExecutionError {
    ExecutionError::Denied(message.into())
}

fn uri(path: &Path) -> Result<String, ExecutionError> {
    use std::fmt::Write;
    let mut uri = String::from("file://");
    for byte in path
        .to_str()
        .ok_or_else(|| failed("LSP path must be UTF-8"))?
        .bytes()
    {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            write!(uri, "%{byte:02X}").map_err(|error| failed(error.to_string()))?;
        }
    }
    Ok(uri)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decode `%XX` escapes. A truncated or non-hex escape is refused.
fn percent_decode(encoded: &str) -> Result<Vec<u8>, ExecutionError> {
    let invalid = || denied("rename edit URI has invalid percent encoding");
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            decoded.push(bytes[index]);
            index += 1;
            continue;
        }
        let high = *bytes.get(index + 1).ok_or_else(invalid)?;
        let low = *bytes.get(index + 2).ok_or_else(invalid)?;
        let value = hex_digit(high)
            .zip(hex_digit(low))
            .map(|(high, low)| (high << 4) | low)
            .ok_or_else(invalid)?;
        decoded.push(value);
        index += 3;
    }
    Ok(decoded)
}

fn file_uri_path(uri: &str) -> Result<PathBuf, ExecutionError> {
    if uri.len() > MAX_URI_BYTES || uri.chars().any(char::is_control) {
        return Err(denied("rename edit URI is invalid or too long"));
    }
    let rest = uri
        .strip_prefix("file://")
        .ok_or_else(|| denied("rename edit URI must use file://"))?;
    let encoded = if let Some(local) = rest.strip_prefix("localhost") {
        if !local.starts_with('/') {
            return Err(denied("rename edit URI has an invalid authority"));
        }
        local
    } else if rest.starts_with('/') {
        rest
    } else {
        return Err(denied("rename edit URI has an invalid authority"));
    };
    if encoded.contains('?') || encoded.contains('#') {
        return Err(denied(
            "rename edit URI must not contain a query or fragment",
        ));
    }
    let decoded = percent_decode(encoded)?;
    if decoded
        .iter()
        .any(|byte| *byte == 0 || byte.is_ascii_control())
    {
        return Err(denied("rename edit URI contains control characters"));
    }
    let path =
        String::from_utf8(decoded).map_err(|_| denied("rename edit URI is not valid UTF-8"))?;
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(denied("rename edit URI must be absolute"));
    }
    Ok(path)
}

fn workspace_relative(workspace: &Path, uri: &str) -> Result<String, ExecutionError> {
    let path = file_uri_path(uri)?;
    let relative = path
        .strip_prefix(workspace)
        .map_err(|_| denied("rename edit is outside the workspace"))?;
    if relative.as_os_str().is_empty() {
        return Err(denied("rename edit must name a file inside the workspace"));
    }
    let mut current = workspace.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Err(denied("rename edit contains path traversal"));
        };
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(denied("rename edit traverses a symlink"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    match fs::symlink_metadata(&path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(denied("rename edit must target a regular file"));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = path
                .parent()
                .ok_or_else(|| denied("rename edit has no parent directory"))?;
            let canonical = parent
                .canonicalize()
                .map_err(|_| denied("rename edit parent is outside the workspace"))?;
            if !canonical.starts_with(workspace) {
                return Err(denied("rename edit parent is outside the workspace"));
            }
        }
        Err(error) => return Err(error.into()),
    }
    if let Ok(canonical) = path.canonicalize()
        && !canonical.starts_with(workspace)
    {
        return Err(denied("rename edit resolves outside the workspace"));
    }
    let parts = relative
        .components()
        .map(|component| match component {
            Component::Normal(part) => part
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| denied("rename edit path must be UTF-8")),
            _ => Err(denied("rename edit contains path traversal")),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(parts.join("/"))
}

fn source(path: &Path) -> Result<String, ExecutionError> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(failed("LSP requires a regular source file"));
    }
    let mut text = String::new();
    file.take(1_048_577).read_to_string(&mut text)?;
    if text.len() > 1_048_576 {
        return Err(failed("LSP source exceeds 1 MiB"));
    }
    Ok(text)
}

async fn send(input: &mut ChildStdin, value: Value) -> Result<(), ExecutionError> {
    let bytes = serde_json::to_vec(&value).map_err(|error| failed(error.to_string()))?;
    input
        .write_all(format!("Content-Length: {}\r\n\r\n", bytes.len()).as_bytes())
        .await?;
    input.write_all(&bytes).await?;
    input.flush().await?;
    Ok(())
}

struct Wire {
    output: BufReader<ChildStdout>,
    remaining: usize,
    messages: usize,
}
impl Wire {
    /// Wait for the diagnostics that a server without pull support publishes.
    /// A client request from the server gets a refusal.
    fn reset(&mut self) {
        self.remaining = 4 * 1_048_576;
        self.messages = 0;
    }

    async fn published_diagnostics(
        &mut self,
        input: &mut ChildStdin,
        document: &str,
        version: i64,
    ) -> Result<Value, ExecutionError> {
        loop {
            let message = self.receive().await?;
            if message["method"] == "textDocument/publishDiagnostics"
                && message["params"]["uri"] == document
                && message["params"]["version"]
                    .as_i64()
                    .is_none_or(|published| published == version)
            {
                return Ok(message["params"]["diagnostics"].clone());
            }
            if message.get("id").is_some() {
                send(input, json!({"jsonrpc":"2.0","id":message["id"],"error":{"code":-32601,"message":"client operation is not supported"}})).await?;
            }
        }
    }

    async fn receive(&mut self) -> Result<Value, ExecutionError> {
        self.messages += 1;
        if self.messages > 512 {
            return Err(failed("LSP notification limit exceeded"));
        }
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            if header.len() >= 1024 {
                return Err(failed("LSP header exceeds 1024 bytes"));
            }
            header.push(self.output.read_u8().await?);
        }
        let header = std::str::from_utf8(&header).map_err(|error| failed(error.to_string()))?;
        let mut length = None;
        for line in header.split("\r\n").filter(|line| !line.is_empty()) {
            let (name, value) = line
                .split_once(':')
                .ok_or_else(|| failed("invalid LSP header"))?;
            if name.eq_ignore_ascii_case("Content-Length") {
                if length.is_some() {
                    return Err(failed("duplicate LSP Content-Length"));
                }
                length = Some(
                    value
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| failed("invalid LSP Content-Length"))?,
                );
            }
        }
        let length = length.ok_or_else(|| failed("missing LSP Content-Length"))?;
        if length > 1_048_576 || length > self.remaining {
            return Err(failed("LSP response budget exceeded"));
        }
        self.remaining -= length;
        let mut bytes = vec![0; length];
        self.output.read_exact(&mut bytes).await?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|error| failed(format!("invalid LSP JSON: {error}")))?;
        if value["jsonrpc"] != "2.0" {
            return Err(failed("invalid LSP protocol version"));
        }
        Ok(value)
    }

    async fn response(&mut self, input: &mut ChildStdin, id: u64) -> Result<Value, ExecutionError> {
        loop {
            let value = self.receive().await?;
            if value.get("method").is_some() {
                if value.get("id").is_some() {
                    // Never accept server-initiated edits, commands, or trust changes.
                    send(input, json!({"jsonrpc":"2.0","id":value["id"],"error":{"code":-32601,"message":"client operation is not supported"}})).await?;
                }
                continue;
            }
            if value["id"] != id {
                return Err(failed("unexpected LSP response ID"));
            }
            if value.get("error").is_some() {
                return Err(failed(format!(
                    "language server rejected request: {}",
                    value["error"]
                )));
            }
            return value
                .get("result")
                .cloned()
                .ok_or_else(|| failed("LSP response lacks a result"));
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct PoolKey {
    workspace: PathBuf,
    program: PathBuf,
    arguments: Vec<String>,
}

#[derive(Default)]
struct PoolState {
    sessions: HashMap<PoolKey, Server>,
    warnings: HashMap<PoolKey, String>,
}

/// Reuses one initialized language server per workspace and command inside an
/// execution environment. Servers are closed by idle timers or environment shutdown.
pub(crate) struct LspPool {
    inner: Arc<Mutex<PoolState>>,
}

impl LspPool {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(PoolState::default())),
        }
    }

    pub(crate) async fn close(&self) {
        let mut state = self.inner.lock().await;
        let sessions = state
            .sessions
            .drain()
            .map(|(_, server)| server)
            .collect::<Vec<_>>();
        state.warnings.clear();
        drop(state);
        for mut server in sessions {
            server.close().await;
        }
    }

    fn schedule_idle(&self, server: &mut Server, key: &PoolKey) {
        if let Some(timer) = server.idle_timer.take() {
            timer.abort();
        }
        server.generation = server.generation.wrapping_add(1);
        let generation = server.generation;
        let key = key.clone();
        let inner = Arc::downgrade(&self.inner);
        let timer = tokio::spawn(async move {
            tokio::time::sleep(IDLE_TIMEOUT).await;
            let Some(inner) = Weak::upgrade(&inner) else {
                return;
            };
            let mut state = inner.lock().await;
            let expired = state
                .sessions
                .get(&key)
                .is_some_and(|server| server.generation == generation);
            if expired && let Some(mut server) = state.sessions.remove(&key) {
                server.close().await;
            }
        });
        server.idle_timer = Some(timer.abort_handle());
    }
}

struct OpenDocument {
    version: i64,
    language: String,
}

struct Server {
    child: Child,
    input: ChildStdin,
    wire: Wire,
    _group: crate::process::ProcessGroup,
    stderr: Arc<StdMutex<Vec<u8>>>,
    stderr_task: Option<JoinHandle<()>>,
    _home: tempfile::TempDir,
    capabilities: Value,
    documents: HashMap<String, OpenDocument>,
    next_id: u64,
    last_used: Instant,
    generation: u64,
    idle_timer: Option<AbortHandle>,
}

impl Server {
    fn spawn(profile: &ExecutionProfile, key: PoolKey) -> Result<Self, ExecutionError> {
        let home = crate::process::private_directory_in(profile.scratch.as_deref(), "spore-lsp-")?;
        let mut command = Command::new(&key.program);
        command
            .args(&key.arguments)
            .current_dir(&profile.workspace)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", home.path())
            .env("TMPDIR", home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        {
            command.process_group(0);
        }
        let mut child = command.spawn()?;
        let group = crate::process::ProcessGroup(
            child.id().ok_or_else(|| failed("LSP process has no ID"))?,
        );
        let input = child
            .stdin
            .take()
            .ok_or_else(|| failed("LSP stdin unavailable"))?;
        let wire = Wire {
            output: BufReader::new(
                child
                    .stdout
                    .take()
                    .ok_or_else(|| failed("LSP stdout unavailable"))?,
            ),
            remaining: 4 * 1_048_576,
            messages: 0,
        };
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| failed("LSP stderr unavailable"))?;
        let buffer = Arc::new(StdMutex::new(Vec::new()));
        let collector = buffer.clone();
        let stderr_task = tokio::spawn(async move {
            let mut chunk = [0_u8; 8192];
            loop {
                let read = match stderr.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => read,
                };
                let mut excerpt = collector.lock().expect("stderr buffer");
                let room = STDERR_EXCERPT_LIMIT.saturating_sub(excerpt.len());
                if room > 0 {
                    excerpt.extend_from_slice(&chunk[..read.min(room)]);
                }
            }
        });
        Ok(Self {
            child,
            input,
            wire,
            _group: group,
            stderr: buffer,
            stderr_task: Some(stderr_task),
            _home: home,
            capabilities: Value::Null,
            documents: HashMap::new(),
            next_id: 2,
            last_used: Instant::now(),
            generation: 0,
            idle_timer: None,
        })
    }

    async fn initialize(&mut self, root: &str) -> Result<(), ExecutionError> {
        send(
            &mut self.input,
            json!({
                "jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{
                    "processId":null,"rootUri":root,
                    "capabilities":{
                        "general":{"positionEncodings":["utf-16"]},
                        "workspace":{"workspaceEdit":{"documentChanges":true}},
                        "textDocument":{
                            "diagnostic":{},
                            "documentSymbol":{"hierarchicalDocumentSymbolSupport":true},
                            "signatureHelp":{
                                "signatureInformation":{"documentationFormat":["markdown","plaintext"]}
                            }
                        }
                    },
                    "workspaceFolders":[{"uri":root,"name":"workspace"}]
                }
            }),
        )
        .await?;
        let initialized = self.wire.response(&mut self.input, 1).await?;
        if initialized["capabilities"]["positionEncoding"]
            .as_str()
            .is_some_and(|encoding| encoding != "utf-16")
        {
            return Err(failed("server selected unsupported position encoding"));
        }
        self.capabilities = initialized["capabilities"].clone();
        send(
            &mut self.input,
            json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn request(
        &mut self,
        action: LspAction,
        document: &str,
        language: &str,
        text: &str,
        line: u32,
        character: u32,
        query: &str,
        new_name: &str,
    ) -> Result<Value, ExecutionError> {
        self.wire.reset();
        let version = match self.documents.get(document) {
            Some(open) if open.language == language => {
                let version = open.version + 1;
                send(
                    &mut self.input,
                    json!({
                        "jsonrpc":"2.0",
                        "method":"textDocument/didChange",
                        "params":{
                            "textDocument":{"uri":document,"version":version},
                            "contentChanges":[{"text":text}]
                        }
                    }),
                )
                .await?;
                if let Some(open) = self.documents.get_mut(document) {
                    open.version = version;
                }
                version
            }
            Some(_) => {
                send(
                    &mut self.input,
                    json!({
                        "jsonrpc":"2.0",
                        "method":"textDocument/didClose",
                        "params":{"textDocument":{"uri":document}}
                    }),
                )
                .await?;
                send(
                    &mut self.input,
                    json!({
                        "jsonrpc":"2.0",
                        "method":"textDocument/didOpen",
                        "params":{"textDocument":{
                            "uri":document,"languageId":language,"version":1,"text":text
                        }}
                    }),
                )
                .await?;
                self.documents.insert(
                    document.to_owned(),
                    OpenDocument {
                        version: 1,
                        language: language.to_owned(),
                    },
                );
                1
            }
            None => {
                send(
                    &mut self.input,
                    json!({
                        "jsonrpc":"2.0",
                        "method":"textDocument/didOpen",
                        "params":{"textDocument":{
                            "uri":document,"languageId":language,"version":1,"text":text
                        }}
                    }),
                )
                .await?;
                self.documents.insert(
                    document.to_owned(),
                    OpenDocument {
                        version: 1,
                        language: language.to_owned(),
                    },
                );
                1
            }
        };
        let pushed_diagnostics = action == LspAction::Diagnostics
            && self.capabilities.get("diagnosticProvider").is_none();
        if pushed_diagnostics {
            return self
                .wire
                .published_diagnostics(&mut self.input, document, version)
                .await;
        }
        let id = self.next_id;
        self.next_id += 1;
        send(
            &mut self.input,
            json!({
                "jsonrpc":"2.0","id":id,"method":method(action),
                "params":request_params(action, document, line, character, query, new_name)
            }),
        )
        .await?;
        self.wire.response(&mut self.input, id).await
    }

    async fn take_stderr(&self) -> String {
        // Responses are written after server logs. Give the drain task a short
        // chance to copy bytes that are already in the pipe, then snapshot.
        tokio::time::sleep(Duration::from_millis(1)).await;
        let mut previous = self.stderr.lock().expect("stderr buffer").len();
        while previous < STDERR_EXCERPT_LIMIT {
            tokio::time::sleep(Duration::from_millis(1)).await;
            let current = self.stderr.lock().expect("stderr buffer").len();
            if current == previous {
                break;
            }
            previous = current;
        }
        let bytes = std::mem::take(&mut *self.stderr.lock().expect("stderr buffer"));
        String::from_utf8_lossy(&bytes).into_owned()
    }

    async fn stop_and_excerpt(&mut self) -> (String, bool) {
        if let Some(timer) = self.idle_timer.take() {
            timer.abort();
        }
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
        let mut closed = true;
        if let Some(mut task) = self.stderr_task.take()
            && tokio::time::timeout(Duration::from_millis(200), &mut task)
                .await
                .is_err()
        {
            task.abort();
            closed = false;
        }
        let mut stderr =
            String::from_utf8_lossy(&self.stderr.lock().expect("stderr buffer")).into_owned();
        if !closed {
            if !stderr.is_empty() {
                stderr.push('\n');
            }
            stderr.push_str("stderr did not close after process cleanup");
        }
        (stderr, closed)
    }

    async fn close(&mut self) {
        if let Some(timer) = self.idle_timer.take() {
            timer.abort();
        }
        if self.child.try_wait().ok().flatten().is_none() {
            self.wire.reset();
            let id = self.next_id;
            self.next_id += 1;
            let _ = tokio::time::timeout(Duration::from_millis(250), async {
                send(
                    &mut self.input,
                    json!({"jsonrpc":"2.0","id":id,"method":"shutdown","params":null}),
                )
                .await?;
                let _ = self.wire.response(&mut self.input, id).await;
                send(&mut self.input, json!({"jsonrpc":"2.0","method":"exit"})).await
            })
            .await;
        }
        let _ = self.stop_and_excerpt().await;
    }
}

fn restart_warning(stderr: &str) -> String {
    let mut warning = String::from("warning: language server restarted after exiting unexpectedly");
    let stderr = stderr.trim();
    if !stderr.is_empty() {
        warning.push_str(": ");
        warning.push_str(&safe_text(stderr, 1024));
    }
    warning
}

fn append_stderr(mut stderr: String, warning: String) -> String {
    if !stderr.is_empty() {
        stderr.push('\n');
    }
    stderr.push_str(&warning);
    stderr
}

fn safe_text(text: &str, limit: usize) -> String {
    let mut output = String::new();
    let mut truncated = false;
    for character in text.chars() {
        let character = if character.is_control() && !matches!(character, '\n' | '\t') {
            ' '
        } else {
            character
        };
        if output.len() + character.len_utf8() > limit {
            truncated = true;
            break;
        }
        output.push(character);
    }
    if truncated {
        output.push('…');
    }
    output
}

fn object<'a>(value: &'a Value, what: &str) -> Result<&'a Map<String, Value>, ExecutionError> {
    value
        .as_object()
        .ok_or_else(|| failed(format!("invalid LSP {what} payload")))
}

fn string<'a>(value: &'a Value, what: &str) -> Result<&'a str, ExecutionError> {
    value
        .as_str()
        .ok_or_else(|| failed(format!("invalid LSP {what} payload")))
}

fn normalize_position(value: &Value, what: &str) -> Result<Value, ExecutionError> {
    let position = object(value, what)?;
    let line = position
        .get("line")
        .and_then(Value::as_u64)
        .filter(|line| *line <= u32::MAX as u64)
        .ok_or_else(|| failed(format!("invalid LSP {what} line")))?;
    let character = position
        .get("character")
        .and_then(Value::as_u64)
        .filter(|character| *character <= u32::MAX as u64)
        .ok_or_else(|| failed(format!("invalid LSP {what} character")))?;
    Ok(json!({"line":line,"character":character}))
}

fn normalize_range(value: &Value, what: &str) -> Result<Value, ExecutionError> {
    let range = object(value, what)?;
    Ok(json!({
        "start":normalize_position(
            range.get("start").ok_or_else(|| failed(format!("invalid LSP {what} start")))?,
            what,
        )?,
        "end":normalize_position(
            range.get("end").ok_or_else(|| failed(format!("invalid LSP {what} end")))?,
            what,
        )?,
    }))
}

fn normalize_uri(value: &Value, what: &str) -> Result<String, ExecutionError> {
    let uri = string(value, what)?;
    if uri.len() > MAX_URI_BYTES || uri.chars().any(char::is_control) {
        return Err(failed(format!("invalid or oversized LSP {what} URI")));
    }
    Ok(uri.to_owned())
}

fn normalize_location(value: &Value) -> Result<Value, ExecutionError> {
    let location = object(value, "location")?;
    if let Some(uri) = location.get("targetUri") {
        let mut normalized = json!({
            "targetUri":normalize_uri(uri, "target location")?,
            "targetRange":normalize_range(
                location
                    .get("targetRange")
                    .ok_or_else(|| failed("invalid LSP target location range"))?,
                "target location",
            )?,
            "targetSelectionRange":normalize_range(
                location
                    .get("targetSelectionRange")
                    .ok_or_else(|| failed("invalid LSP target selection range"))?,
                "target selection",
            )?,
        });
        if let Some(origin) = location.get("originSelectionRange") {
            normalized["originSelectionRange"] = normalize_range(origin, "origin selection")?;
        }
        return Ok(normalized);
    }
    Ok(json!({
        "uri":normalize_uri(
            location
                .get("uri")
                .ok_or_else(|| failed("invalid LSP location URI"))?,
            "location",
        )?,
        "range":normalize_range(
            location
                .get("range")
                .ok_or_else(|| failed("invalid LSP location range"))?,
            "location",
        )?,
    }))
}

fn normalize_locations(value: &Value) -> Result<Value, ExecutionError> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let items = value
        .as_array()
        .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
    if items.len() > MAX_LOCATIONS {
        return Err(failed(format!(
            "LSP returned more than {MAX_LOCATIONS} locations; narrow the request"
        )));
    }
    let locations = items
        .iter()
        .map(normalize_location)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!(locations))
}

fn normalize_markup(value: &Value, what: &str) -> Result<Value, ExecutionError> {
    if let Value::String(text) = value {
        return Ok(json!(safe_text(text, MAX_DISPLAY_BYTES)));
    }
    let markup = object(value, what)?;
    let kind = string(
        markup
            .get("kind")
            .ok_or_else(|| failed(format!("invalid LSP {what} kind")))?,
        what,
    )?;
    if !matches!(kind, "markdown" | "plaintext") {
        return Err(failed(format!("unsupported LSP {what} kind")));
    }
    Ok(json!({
        "kind":kind,
        "value":safe_text(
            string(
                markup
                    .get("value")
                    .ok_or_else(|| failed(format!("invalid LSP {what} value")))?,
                what,
            )?,
            MAX_DISPLAY_BYTES,
        ),
    }))
}

fn normalize_hover(value: &Value) -> Result<Value, ExecutionError> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let hover = object(value, "hover")?;
    let contents = hover
        .get("contents")
        .ok_or_else(|| failed("invalid LSP hover contents"))?;
    let contents = match contents {
        Value::String(text) => json!(safe_text(text, MAX_DISPLAY_BYTES)),
        Value::Array(parts) => {
            if parts.len() > MAX_HOVER_PARTS {
                return Err(failed("LSP hover has too many parts"));
            }
            json!(
                parts
                    .iter()
                    .map(|part| {
                        if let Some(marked) = part.as_object()
                            && let Some(language) = marked.get("language")
                        {
                            return Ok(json!({
                                "language":safe_text(string(language, "hover language")?, 64),
                                "value":safe_text(
                                    string(
                                        marked
                                            .get("value")
                                            .ok_or_else(|| failed("invalid LSP hover value"))?,
                                        "hover",
                                    )?,
                                    MAX_DISPLAY_BYTES,
                                ),
                            }));
                        }
                        normalize_markup(part, "hover")
                    })
                    .collect::<Result<Vec<_>, ExecutionError>>()?
            )
        }
        Value::Object(marked) if marked.contains_key("language") => json!({
            "language":safe_text(string(
                marked
                    .get("language")
                    .ok_or_else(|| failed("invalid LSP hover language"))?,
                "hover language",
            )?, 64),
            "value":safe_text(string(
                marked
                    .get("value")
                    .ok_or_else(|| failed("invalid LSP hover value"))?,
                "hover",
            )?, MAX_DISPLAY_BYTES),
        }),
        _ => normalize_markup(contents, "hover")?,
    };
    let mut normalized = json!({"contents":contents});
    if let Some(range) = hover.get("range") {
        normalized["range"] = normalize_range(range, "hover")?;
    }
    Ok(normalized)
}

fn normalize_symbol_kind(value: Option<&Value>, what: &str) -> Result<u64, ExecutionError> {
    value
        .and_then(Value::as_u64)
        .filter(|kind| (1..=26).contains(kind))
        .ok_or_else(|| failed(format!("invalid LSP {what} kind")))
}

fn normalize_document_symbol(
    value: &Value,
    depth: usize,
    count: &mut usize,
) -> Result<Value, ExecutionError> {
    *count += 1;
    if *count > MAX_DOCUMENT_SYMBOLS {
        return Err(failed(format!(
            "LSP returned more than {MAX_DOCUMENT_SYMBOLS} document symbols"
        )));
    }
    let symbol = object(value, "document symbol")?;
    let name = safe_text(
        string(
            symbol
                .get("name")
                .ok_or_else(|| failed("invalid LSP document symbol name"))?,
            "document symbol",
        )?,
        MAX_DISPLAY_BYTES,
    );
    let kind = normalize_symbol_kind(symbol.get("kind"), "document symbol")?;
    let mut normalized = json!({"name":name,"kind":kind});
    if let Some(detail) = symbol.get("detail") {
        normalized["detail"] = json!(safe_text(
            string(detail, "document symbol detail")?,
            MAX_DISPLAY_BYTES
        ));
    }
    if let Some(location) = symbol.get("location") {
        normalized["location"] = normalize_location(location)?;
        if let Some(container) = symbol.get("containerName") {
            normalized["containerName"] = json!(safe_text(
                string(container, "document symbol container")?,
                MAX_DISPLAY_BYTES
            ));
        }
        return Ok(normalized);
    }
    normalized["range"] = normalize_range(
        symbol
            .get("range")
            .ok_or_else(|| failed("invalid LSP document symbol range"))?,
        "document symbol",
    )?;
    normalized["selectionRange"] = normalize_range(
        symbol
            .get("selectionRange")
            .ok_or_else(|| failed("invalid LSP document symbol selection range"))?,
        "document symbol selection",
    )?;
    if let Some(children) = symbol.get("children") {
        if depth >= MAX_SYMBOL_DEPTH {
            return Err(failed("LSP document symbol nesting is too deep"));
        }
        let children = children
            .as_array()
            .ok_or_else(|| failed("invalid LSP document symbol children"))?;
        normalized["children"] = json!(
            children
                .iter()
                .map(|child| normalize_document_symbol(child, depth + 1, count))
                .collect::<Result<Vec<_>, _>>()?
        );
    }
    Ok(normalized)
}

fn normalize_document_symbols(value: &Value) -> Result<Value, ExecutionError> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let symbols = value
        .as_array()
        .ok_or_else(|| failed("invalid LSP document symbols payload"))?;
    let mut count = 0;
    let normalized = symbols
        .iter()
        .map(|symbol| normalize_document_symbol(symbol, 0, &mut count))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!(normalized))
}

fn normalize_workspace_symbol(value: &Value) -> Result<Value, ExecutionError> {
    let symbol = object(value, "workspace symbol")?;
    let name = safe_text(
        string(
            symbol
                .get("name")
                .ok_or_else(|| failed("invalid LSP workspace symbol name"))?,
            "workspace symbol",
        )?,
        MAX_DISPLAY_BYTES,
    );
    let kind = normalize_symbol_kind(symbol.get("kind"), "workspace symbol")?;
    let location = object(
        symbol
            .get("location")
            .ok_or_else(|| failed("invalid LSP workspace symbol location"))?,
        "workspace symbol location",
    )?;
    let location = if location.contains_key("range") {
        normalize_location(symbol.get("location").expect("location is present"))?
    } else {
        json!({
            "uri":normalize_uri(
                location
                    .get("uri")
                    .ok_or_else(|| failed("invalid LSP workspace symbol URI"))?,
                "workspace symbol",
            )?,
        })
    };
    let mut normalized = json!({"name":name,"kind":kind,"location":location});
    if let Some(container) = symbol.get("containerName") {
        normalized["containerName"] = json!(safe_text(
            string(container, "workspace symbol container")?,
            MAX_DISPLAY_BYTES
        ));
    }
    Ok(normalized)
}

fn normalize_workspace_symbols(value: &Value) -> Result<(Value, bool), ExecutionError> {
    if value.is_null() {
        return Ok((json!([]), false));
    }
    let symbols = value
        .as_array()
        .ok_or_else(|| failed("invalid LSP workspace symbols payload"))?;
    let truncated = symbols.len() > MAX_WORKSPACE_SYMBOLS;
    let normalized = symbols
        .iter()
        .take(MAX_WORKSPACE_SYMBOLS)
        .map(normalize_workspace_symbol)
        .collect::<Result<Vec<_>, _>>()?;
    Ok((json!(normalized), truncated))
}

fn normalize_signature_label(value: &Value) -> Result<Value, ExecutionError> {
    if let Some(label) = value.as_str() {
        let label = safe_text(label, MAX_DISPLAY_BYTES);
        if label.is_empty() {
            return Err(failed("invalid empty LSP signature label"));
        }
        return Ok(json!(label));
    }
    let offsets = value
        .as_array()
        .filter(|offsets| offsets.len() == 2)
        .ok_or_else(|| failed("invalid LSP signature label"))?;
    let start = offsets[0]
        .as_u64()
        .filter(|offset| *offset <= MAX_DISPLAY_BYTES as u64)
        .ok_or_else(|| failed("invalid LSP signature label"))?;
    let end = offsets[1]
        .as_u64()
        .filter(|offset| *offset <= MAX_DISPLAY_BYTES as u64)
        .ok_or_else(|| failed("invalid LSP signature label"))?;
    if start > end {
        return Err(failed("invalid LSP signature label"));
    }
    Ok(json!([start, end]))
}

fn normalize_documentation(value: &Value) -> Result<Value, ExecutionError> {
    normalize_markup(value, "documentation")
}

fn normalize_signature(value: &Value) -> Result<Value, ExecutionError> {
    let signature = object(value, "signature")?;
    let mut normalized = json!({
        "label":normalize_signature_label(
            signature
                .get("label")
                .ok_or_else(|| failed("invalid LSP signature label"))?,
        )?,
    });
    if let Some(documentation) = signature.get("documentation") {
        normalized["documentation"] = normalize_documentation(documentation)?;
    }
    if let Some(parameters) = signature.get("parameters") {
        let parameters = parameters
            .as_array()
            .ok_or_else(|| failed("invalid LSP signature parameters"))?;
        if parameters.len() > MAX_SIGNATURE_PARAMETERS {
            return Err(failed(format!(
                "LSP signature has more than {MAX_SIGNATURE_PARAMETERS} parameters"
            )));
        }
        normalized["parameters"] = json!(
            parameters
                .iter()
                .map(|parameter| {
                    let parameter = object(parameter, "signature parameter")?;
                    let mut normalized = json!({
                        "label":normalize_signature_label(
                            parameter
                                .get("label")
                                .ok_or_else(|| failed("invalid LSP parameter label"))?,
                        )?,
                    });
                    if let Some(documentation) = parameter.get("documentation") {
                        normalized["documentation"] = normalize_documentation(documentation)?;
                    }
                    Ok(normalized)
                })
                .collect::<Result<Vec<_>, ExecutionError>>()?
        );
    }
    Ok(normalized)
}

fn normalize_signature_help(value: &Value) -> Result<Value, ExecutionError> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let help = object(value, "signature help")?;
    let signatures = help
        .get("signatures")
        .and_then(Value::as_array)
        .ok_or_else(|| failed("invalid LSP signature help payload"))?;
    if signatures.len() > MAX_SIGNATURES {
        return Err(failed(format!(
            "LSP returned more than {MAX_SIGNATURES} signatures"
        )));
    }
    let signatures = signatures
        .iter()
        .map(normalize_signature)
        .collect::<Result<Vec<_>, _>>()?;
    let active_signature = help
        .get("activeSignature")
        .and_then(Value::as_u64)
        .map(|active| {
            usize::try_from(active)
                .ok()
                .filter(|active| *active < signatures.len())
                .ok_or_else(|| failed("LSP active signature is out of range"))
        })
        .transpose()?;
    let mut normalized = json!({"signatures":signatures});
    if let Some(active) = active_signature {
        normalized["activeSignature"] = json!(active);
    }
    if let Some(active_parameter) = help.get("activeParameter").and_then(Value::as_u64) {
        let active = active_signature.unwrap_or(0);
        let parameters = normalized["signatures"][active]["parameters"]
            .as_array()
            .map_or(0, Vec::len);
        if active_parameter >= parameters as u64 {
            return Err(failed("LSP active parameter is out of range"));
        }
        normalized["activeParameter"] = json!(active_parameter);
    }
    Ok(normalized)
}

fn normalize_diagnostic(value: &Value) -> Result<Value, ExecutionError> {
    let diagnostic = object(value, "diagnostic")?;
    let mut normalized = diagnostic.clone();
    normalized.insert(
        "message".into(),
        json!(safe_text(
            string(
                diagnostic
                    .get("message")
                    .ok_or_else(|| failed("invalid LSP diagnostic message"))?,
                "diagnostic",
            )?,
            MAX_DISPLAY_BYTES,
        )),
    );
    normalized.insert(
        "range".into(),
        normalize_range(
            diagnostic
                .get("range")
                .ok_or_else(|| failed("invalid LSP diagnostic range"))?,
            "diagnostic",
        )?,
    );
    if let Some(related) = normalized
        .get_mut("relatedInformation")
        .and_then(Value::as_array_mut)
    {
        if related.len() > MAX_DIAGNOSTICS {
            return Err(failed("LSP diagnostic has too much related information"));
        }
        for item in related {
            let item = item
                .as_object_mut()
                .ok_or_else(|| failed("invalid LSP related diagnostic"))?;
            let message = item
                .get("message")
                .and_then(Value::as_str)
                .ok_or_else(|| failed("invalid LSP related diagnostic message"))?;
            item.insert(
                "message".into(),
                json!(safe_text(message, MAX_DISPLAY_BYTES)),
            );
        }
    }
    Ok(Value::Object(normalized))
}

fn normalize_diagnostic_items(value: &Value) -> Result<Value, ExecutionError> {
    let items = value
        .as_array()
        .ok_or_else(|| failed("invalid LSP diagnostic items"))?;
    if items.len() > MAX_DIAGNOSTICS {
        return Err(failed(format!(
            "LSP returned more than {MAX_DIAGNOSTICS} diagnostics"
        )));
    }
    Ok(json!(
        items
            .iter()
            .map(normalize_diagnostic)
            .collect::<Result<Vec<_>, _>>()?
    ))
}

fn normalize_diagnostics(value: &Value) -> Result<Value, ExecutionError> {
    if value.is_null() {
        return Ok(json!([]));
    }
    if value.is_array() {
        return normalize_diagnostic_items(value);
    }
    let report = object(value, "diagnostic report")?;
    let items = normalize_diagnostic_items(
        report
            .get("items")
            .ok_or_else(|| failed("invalid LSP diagnostic report"))?,
    )?;
    Ok(json!({"kind":"full","items":items}))
}

fn normalize_text_edit(value: &Value) -> Result<Value, ExecutionError> {
    let edit = object(value, "text edit")?;
    let text = string(
        edit.get("newText")
            .ok_or_else(|| failed("invalid LSP text edit"))?,
        "text edit",
    )?;
    if text.len() > MAX_EDIT_TEXT_BYTES || text.contains('\0') {
        return Err(failed("LSP text edit is oversized or contains NUL"));
    }
    Ok(json!({
        "range":normalize_range(
            edit.get("range")
                .ok_or_else(|| failed("invalid LSP text edit range"))?,
            "text edit",
        )?,
        "newText":text,
    }))
}

fn normalize_formatting(value: &Value) -> Result<Value, ExecutionError> {
    if value.is_null() {
        return Ok(json!([]));
    }
    let edits = value
        .as_array()
        .ok_or_else(|| failed("invalid LSP formatting payload"))?;
    if edits.len() > MAX_FORMAT_EDITS {
        return Err(failed(format!(
            "LSP returned more than {MAX_FORMAT_EDITS} formatting edits"
        )));
    }
    Ok(json!(
        edits
            .iter()
            .map(normalize_text_edit)
            .collect::<Result<Vec<_>, _>>()?
    ))
}

fn collect_rename_edits(
    workspace: &Path,
    uri: &str,
    edits: &Value,
    changes: &mut BTreeMap<String, Vec<Value>>,
    total: &mut usize,
) -> Result<(), ExecutionError> {
    let relative = workspace_relative(workspace, uri)?;
    if !changes.contains_key(&relative) && changes.len() >= MAX_RENAME_FILES {
        return Err(failed(format!(
            "rename preview touches more than {MAX_RENAME_FILES} files"
        )));
    }
    let edits = edits
        .as_array()
        .ok_or_else(|| failed("invalid LSP rename edits"))?;
    if *total + edits.len() > MAX_RENAME_EDITS {
        return Err(failed(format!(
            "rename preview contains more than {MAX_RENAME_EDITS} edits"
        )));
    }
    let edits = edits
        .iter()
        .map(normalize_text_edit)
        .collect::<Result<Vec<_>, _>>()?;
    *total += edits.len();
    changes.entry(relative).or_default().extend(edits);
    Ok(())
}

fn normalize_rename(value: &Value, workspace: &Path) -> Result<Value, ExecutionError> {
    let mut changes = BTreeMap::new();
    let mut total = 0;
    if value.is_null() {
        // A server may decline a rename without an error.
    } else {
        let edit = object(value, "rename")?;
        if edit.contains_key("changes") && edit.contains_key("documentChanges") {
            return Err(failed(
                "rename preview must not return both changes and documentChanges",
            ));
        }
        if let Some(change_map) = edit.get("changes") {
            let change_map = object(change_map, "rename changes")?;
            for (uri, edits) in change_map {
                collect_rename_edits(workspace, uri, edits, &mut changes, &mut total)?;
            }
        } else if let Some(document_changes) = edit.get("documentChanges") {
            let document_changes = document_changes
                .as_array()
                .ok_or_else(|| failed("invalid LSP rename documentChanges"))?;
            for change in document_changes {
                let change = object(change, "rename document change")?;
                let document = change.get("textDocument").and_then(Value::as_object).ok_or_else(
                    || {
                        failed(
                            "rename preview only supports text edits, not file create/rename/delete",
                        )
                    },
                )?;
                let uri = document
                    .get("uri")
                    .ok_or_else(|| failed("invalid LSP rename document URI"))?;
                let uri = string(uri, "rename document URI")?;
                collect_rename_edits(
                    workspace,
                    uri,
                    change
                        .get("edits")
                        .ok_or_else(|| failed("invalid LSP rename document edits"))?,
                    &mut changes,
                    &mut total,
                )?;
            }
        }
    }
    let file_count = changes.len();
    Ok(json!({
        "preview":true,
        "changes":changes,
        "file_count":file_count,
        "edit_count":total,
    }))
}

fn bounded_payload(value: &Value) -> Result<(), ExecutionError> {
    let size = serde_json::to_vec(value)
        .map_err(|error| failed(format!("invalid LSP result JSON: {error}")))?
        .len();
    if size > MAX_PAYLOAD_BYTES {
        return Err(failed(format!(
            "LSP result exceeds {MAX_PAYLOAD_BYTES} bytes; narrow the request"
        )));
    }
    Ok(())
}

fn validate_query(query: &str) -> Result<(), ExecutionError> {
    if query.is_empty()
        || query.trim() != query
        || query.len() > MAX_QUERY_BYTES
        || query.chars().any(char::is_control)
    {
        return Err(denied(
            "workspace_symbols requires a trimmed query of 1-256 bytes without control characters",
        ));
    }
    Ok(())
}

fn validate_new_name(new_name: &str) -> Result<(), ExecutionError> {
    if new_name.is_empty()
        || new_name.trim() != new_name
        || new_name.len() > MAX_NEW_NAME_BYTES
        || new_name.chars().any(char::is_control)
    {
        return Err(denied(
            "rename requires a trimmed new_name of 1-256 bytes without control characters",
        ));
    }
    Ok(())
}

fn uses_position(action: LspAction) -> bool {
    matches!(
        action,
        LspAction::Definition
            | LspAction::References
            | LspAction::Hover
            | LspAction::Implementation
            | LspAction::TypeDefinition
            | LspAction::SignatureHelp
            | LspAction::Rename
    )
}

fn method(action: LspAction) -> &'static str {
    match action {
        LspAction::Definition => "textDocument/definition",
        LspAction::References => "textDocument/references",
        LspAction::Hover => "textDocument/hover",
        LspAction::Symbols => "textDocument/documentSymbol",
        LspAction::Diagnostics => "textDocument/diagnostic",
        LspAction::Implementation => "textDocument/implementation",
        LspAction::TypeDefinition => "textDocument/typeDefinition",
        LspAction::SignatureHelp => "textDocument/signatureHelp",
        LspAction::WorkspaceSymbols => "workspace/symbol",
        LspAction::Formatting => "textDocument/formatting",
        LspAction::Rename => "textDocument/rename",
    }
}

fn request_params(
    action: LspAction,
    document: &str,
    line: u32,
    character: u32,
    query: &str,
    new_name: &str,
) -> Value {
    if uses_position(action) {
        let mut params = json!({
            "textDocument":{"uri":document},
            "position":{"line":line,"character":character},
        });
        if action == LspAction::References {
            params["context"] = json!({"includeDeclaration":true});
        }
        if action == LspAction::Rename {
            params["newName"] = json!(new_name);
        }
        return params;
    }
    match action {
        LspAction::WorkspaceSymbols => json!({"query":query}),
        LspAction::Formatting => json!({
            "textDocument":{"uri":document},
            "options":{"tabSize":4,"insertSpaces":true},
        }),
        _ => json!({"textDocument":{"uri":document}}),
    }
}

fn validate_fields(
    program: &Path,
    arguments: &[String],
    language: &str,
    action: LspAction,
    query: &str,
    new_name: &str,
) -> Result<(), ExecutionError> {
    if !program.is_absolute()
        || arguments.len() > 128
        || arguments
            .iter()
            .any(|argument| argument.len() > 4096 || argument.contains('\0'))
        || language.is_empty()
        || language.len() > 128
    {
        return Err(ExecutionError::Denied(
            "invalid approved LSP command".into(),
        ));
    }
    match action {
        LspAction::WorkspaceSymbols => validate_query(query)?,
        LspAction::Rename => validate_new_name(new_name)?,
        _ => {}
    }
    if action != LspAction::WorkspaceSymbols && !query.is_empty() {
        return Err(denied("query is only valid for workspace_symbols"));
    }
    if action != LspAction::Rename && !new_name.is_empty() {
        return Err(denied("new_name is only valid for rename"));
    }
    Ok(())
}

/// The position must name a line and a UTF-16 code unit boundary.
fn validate_position(text: &str, line: u32, character: u32) -> Result<(), ExecutionError> {
    let selected = text
        .split('\n')
        .nth(line as usize)
        .ok_or_else(|| failed("LSP line is out of range"))?;
    let mut units = 0;
    let mut valid = character == 0;
    for letter in selected.chars() {
        units += letter.len_utf16() as u32;
        valid |= units == character;
    }
    if valid {
        Ok(())
    } else {
        Err(failed("LSP position is not a UTF-16 boundary"))
    }
}

/// Normalize one server result. The flag marks a truncated symbol list.
fn normalize_result(
    action: LspAction,
    result: &Value,
    workspace: &Path,
) -> Result<(Value, bool), ExecutionError> {
    let value = match action {
        LspAction::Definition
        | LspAction::References
        | LspAction::Implementation
        | LspAction::TypeDefinition => normalize_locations(result)?,
        LspAction::Hover => normalize_hover(result)?,
        LspAction::Symbols => normalize_document_symbols(result)?,
        LspAction::Diagnostics => normalize_diagnostics(result)?,
        LspAction::SignatureHelp => normalize_signature_help(result)?,
        LspAction::WorkspaceSymbols => return normalize_workspace_symbols(result),
        LspAction::Formatting => normalize_formatting(result)?,
        LspAction::Rename => normalize_rename(result, workspace)?,
    };
    Ok((value, false))
}

/// Normalize a server result into the bounded tool output.
fn lsp_output(
    action: LspAction,
    result: &Value,
    workspace: &Path,
    query: &str,
) -> Result<ExecutionOutput, ExecutionError> {
    let (result, truncated) = normalize_result(action, result, workspace)?;
    // A truncated symbol list is already bounded by MAX_WORKSPACE_SYMBOLS,
    // so the output budget below is its remaining guard. Untruncated results
    // keep the smaller payload budget so a wide request is refused early.
    if !truncated {
        bounded_payload(&result)?;
    }
    let mut value = json!({
        "backend":"lsp",
        "action":action,
        "document_version":1,
        "position_encoding":"utf-16",
        "result":result,
    });
    if action == LspAction::WorkspaceSymbols {
        value["query"] = json!(query);
        if truncated {
            value["truncated"] = json!(true);
        }
    }
    if action == LspAction::Rename {
        value["preview"] = json!(true);
    }
    let stdout = value.to_string();
    if stdout.len() > MAX_OUTPUT_BYTES {
        return Err(failed(format!(
            "LSP result exceeds {MAX_OUTPUT_BYTES} bytes; narrow the request"
        )));
    }
    Ok(ExecutionOutput {
        stdout,
        stderr: String::new(),
        exit_code: 0,
        truncated: false,
    })
}

pub(crate) async fn run(
    profile: &ExecutionProfile,
    operation: Operation,
    cancel: CancellationToken,
    lifetime: CancellationToken,
    pool: &LspPool,
) -> Result<ExecutionOutput, ExecutionError> {
    let Operation::Lsp {
        path,
        program,
        arguments,
        language,
        action,
        line,
        character,
        query,
        new_name,
    } = operation
    else {
        return Err(failed("invalid LSP operation"));
    };
    if cancel.is_cancelled() || lifetime.is_cancelled() {
        return Err(ExecutionError::Cancelled);
    }
    validate_fields(&program, &arguments, &language, action, &query, &new_name)?;
    let path = resolve_path(profile, &path, false)?;
    let text = source(&path)?;
    if uses_position(action) {
        validate_position(&text, line, character)?;
    }
    let workspace = profile.workspace.canonicalize()?;
    let document = uri(&path)?;
    let root = uri(&workspace)?;
    let key = PoolKey {
        workspace: workspace.clone(),
        program,
        arguments,
    };
    let session = async {
        let mut state = pool.inner.lock().await;
        let mut warning = state.warnings.remove(&key);
        let mut server = match state.sessions.remove(&key) {
            Some(mut old) if old.last_used.elapsed() < IDLE_TIMEOUT => {
                if old.child.try_wait().ok().flatten().is_some() {
                    let (stderr, _) = old.stop_and_excerpt().await;
                    warning = Some(restart_warning(&stderr));
                    None
                } else {
                    Some(old)
                }
            }
            Some(mut old) => {
                old.close().await;
                None
            }
            None => None,
        };
        let mut server = match server.take() {
            Some(server) => server,
            None => {
                let mut spawned = Server::spawn(profile, key.clone())?;
                if let Err(error) = spawned.initialize(&root).await {
                    let (stderr, _) = spawned.stop_and_excerpt().await;
                    if !stderr.is_empty() {
                        return Err(ExecutionError::LanguageServer {
                            source: Box::new(error),
                            stderr,
                        });
                    }
                    return Err(error);
                }
                spawned
            }
        };
        let result = match server
            .request(
                action, &document, &language, &text, line, character, &query, &new_name,
            )
            .await
        {
            Ok(result) => result,
            Err(error) => {
                let (stderr, closed) = server.stop_and_excerpt().await;
                if !matches!(error, ExecutionError::Cancelled) {
                    state.warnings.insert(key.clone(), restart_warning(&stderr));
                }
                return Err(if !stderr.is_empty() {
                    ExecutionError::LanguageServer {
                        source: Box::new(error),
                        stderr,
                    }
                } else if !closed {
                    ExecutionError::LanguageServer {
                        source: Box::new(error),
                        stderr: "stderr did not close after process cleanup".into(),
                    }
                } else {
                    error
                });
            }
        };
        if source(&path)? != text {
            let _ = server.stop_and_excerpt().await;
            return Err(failed(
                "LSP source changed during the request; result is stale",
            ));
        }
        let output = match lsp_output(action, &result, &workspace, &query) {
            Ok(output) => output,
            Err(error) => {
                let _ = server.stop_and_excerpt().await;
                return Err(error);
            }
        };
        let mut output = output;
        let excerpt = server.take_stderr().await;
        if !excerpt.is_empty() {
            output.stderr = append_stderr(output.stderr, excerpt);
        }
        if let Some(warning) = warning {
            output.stderr = append_stderr(output.stderr, warning);
        }
        server.last_used = Instant::now();
        pool.schedule_idle(&mut server, &key);
        state.sessions.insert(key, server);
        Ok(output)
    };
    tokio::select! {
        result = session => result,
        _ = cancel.cancelled() => Err(ExecutionError::Cancelled),
        _ = lifetime.cancelled() => Err(ExecutionError::Cancelled),
        _ = tokio::time::sleep(Duration::from_secs(3)) => Err(failed("LSP request timed out")),
    }
}
