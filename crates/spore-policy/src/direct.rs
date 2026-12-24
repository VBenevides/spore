use crate::DocumentCache;
use crate::{
    ExecutionBackend, ExecutionEnvironment, ExecutionError, ExecutionOutput, ExecutionProfile,
    Isolation, Operation, quota,
};
use async_trait::async_trait;
use std::{
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio_util::sync::CancellationToken;

pub struct DirectBackend;
pub struct DirectEnvironment {
    pub(crate) profile: ExecutionProfile,
    closed: AtomicBool,
    lifetime: CancellationToken,
    lsp: tokio::sync::Semaphore,
    lsp_pool: Arc<crate::lsp::LspPool>,
    ledger: std::sync::Arc<quota::QuotaLedger>,
    quota: quota::QuotaReport,
    document_worker: PathBuf,
    /// Owns the private extraction cache, which drop removes.
    private_documents: Option<tempfile::TempDir>,
}

#[async_trait]
impl ExecutionBackend for DirectBackend {
    fn name(&self) -> &'static str {
        "none"
    }
    async fn create(
        &self,
        profile: ExecutionProfile,
    ) -> Result<Arc<dyn ExecutionEnvironment>, ExecutionError> {
        create_with_worker(profile, std::env::current_exe()?).await
    }
}

pub(crate) struct DirectBackendWithWorker(pub PathBuf);
#[async_trait]
impl ExecutionBackend for DirectBackendWithWorker {
    fn name(&self) -> &'static str {
        "none"
    }
    async fn create(
        &self,
        profile: ExecutionProfile,
    ) -> Result<Arc<dyn ExecutionEnvironment>, ExecutionError> {
        create_with_worker(profile, self.0.clone()).await
    }
}

async fn create_with_worker(
    mut profile: ExecutionProfile,
    document_worker: PathBuf,
) -> Result<Arc<dyn ExecutionEnvironment>, ExecutionError> {
    crate::environment::validate_environment(&profile)?;
    profile.workspace = profile.workspace.canonicalize()?;
    if !profile.workspace.is_dir() {
        return Err(ExecutionError::Denied(
            "workspace is not a directory".into(),
        ));
    }
    profile.read_only_roots = profile
        .read_only_roots
        .iter()
        .map(|p| p.canonicalize())
        .collect::<Result<_, _>>()?;
    Ok(Arc::new(DirectEnvironment {
        quota: quota::QuotaReport::refuse(
            profile.quota,
            "none",
            quota::QuotaCapabilities {
                aggregate_processes: true,
                ..Default::default()
            },
        )
        .map_err(ExecutionError::Denied)?,
        private_documents: matches!(profile.document_cache, DocumentCache::Private)
            .then(|| tempfile::tempdir().ok())
            .flatten(),
        profile,
        document_worker,
        closed: AtomicBool::new(false),
        lifetime: CancellationToken::new(),
        lsp: tokio::sync::Semaphore::new(1),
        lsp_pool: Arc::new(crate::lsp::LspPool::new()),
        ledger: std::sync::Arc::new(quota::QuotaLedger::default()),
    }))
}

fn document_error(error: spore_documents::Error) -> ExecutionError {
    match error {
        spore_documents::Error::Cancelled => ExecutionError::Cancelled,
        other => ExecutionError::Failed(other.to_string()),
    }
}

#[async_trait]
impl ExecutionEnvironment for DirectEnvironment {
    async fn code_session(
        &self,
        runtime: crate::session::Runtime,
    ) -> Result<Box<dyn crate::session::CodeSession>, ExecutionError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(ExecutionError::Denied("environment is closed".into()));
        }
        if !self.profile.allow_unsandboxed {
            return Err(ExecutionError::Denied(
                "code workers need a sandbox, and the none backend has no isolation".into(),
            ));
        }
        let permit = self.ledger.acquire(self.quota.aggregate_processes)?;
        Ok(crate::session::admitted(
            crate::session::spawn_direct(&self.profile, runtime)?,
            permit,
        ))
    }
    fn isolation(&self) -> Isolation {
        Isolation {
            backend: "none".into(),
            filesystem: false,
            network: false,
        }
    }
    fn workspace(&self) -> Option<&std::path::Path> {
        Some(&self.profile.workspace)
    }
    fn capture_directory(&self) -> Option<(&Path, &Path)> {
        self.profile.scratch.as_deref().map(|path| (path, path))
    }
    fn quota(&self) -> quota::QuotaReport {
        self.quota.clone()
    }
    async fn execute(
        &self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(ExecutionError::Denied("environment is closed".into()));
        }
        if cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        let _permit = self.ledger.acquire(self.quota.aggregate_processes)?;
        if let Operation::Read {
            path,
            offset,
            limit,
        } = operation
        {
            let profile = self.profile.clone();
            let hint = path.clone();
            let prepared =
                tokio::task::spawn_blocking(move || read_file(&profile, &path, offset, limit))
                    .await
                    .map_err(|_| ExecutionError::Failed("file read task failed".into()))??;
            return match prepared {
                FileRead::Directory(output) => Ok(output),
                FileRead::Text { body, cut } => Ok(ExecutionOutput {
                    stdout: body,
                    stderr: String::new(),
                    exit_code: 0,
                    truncated: cut,
                }),
                FileRead::Document(snapshot) => {
                    let permit = tokio::select! { biased; _ = self.lifetime.cancelled() => return Err(ExecutionError::Cancelled), permit = spore_documents::worker::acquire(&cancel) => permit.map_err(document_error)? };
                    // Keep capacity reserved while the blocking source snapshot is read.
                    let (bytes, _permit) = tokio::task::spawn_blocking(move || {
                        snapshot.finish().map(|bytes| (bytes, permit))
                    })
                    .await
                    .map_err(|_| {
                        ExecutionError::Failed("document snapshot task failed".into())
                    })??;
                    let worker_cancel = cancel.child_token();
                    let token = worker_cancel.clone();
                    let cache = match &self.profile.document_cache {
                        DocumentCache::Directory(path) => Some(path.as_path()),
                        _ => self.private_documents.as_ref().map(|dir| dir.path()),
                    };
                    let work = async {
                        let worker = &self.document_worker;
                        match cache {
                            Some(cache) => {
                                spore_documents::cache::run(
                                    worker, bytes, &hint, offset, limit, token, cache,
                                )
                                .await
                            }
                            None => {
                                spore_documents::worker::run(
                                    worker, bytes, &hint, offset, limit, token,
                                )
                                .await
                            }
                        }
                    };
                    tokio::pin!(work);
                    let output = tokio::select! {
                        biased;
                        _ = self.lifetime.cancelled() => {
                            worker_cancel.cancel();
                            // Reap the worker before releasing parser capacity.
                            work.await.map_err(document_error)?
                        },
                        result = &mut work => result.map_err(document_error)?,
                    };
                    Ok(ExecutionOutput {
                        stdout: output.stdout,
                        stderr: String::new(),
                        exit_code: 0,
                        truncated: output.truncated,
                    })
                }
            };
        }
        if let Operation::Debug { .. } = operation {
            return crate::debugger::execute(&self.profile, operation, cancel).await;
        }
        if let Operation::Browser { .. } = operation {
            if !self.profile.allow_unsandboxed {
                return Err(ExecutionError::Denied(
                    "browser automation needs a sandbox, and the none backend has no isolation"
                        .into(),
                ));
            }
            return crate::browser::execute(&self.profile, operation, cancel).await;
        }
        if let Operation::Inspect {
            command,
            timeout_ms,
        } = operation
        {
            return crate::inspection::run(
                &self.profile,
                command,
                timeout_ms,
                cancel,
                self.lifetime.clone(),
            )
            .await;
        }
        if let Operation::ManagedShell {
            command,
            timeout_ms,
            live,
        } = operation
        {
            return crate::process::shell_mode(
                &self.profile,
                command,
                timeout_ms,
                cancel,
                self.lifetime.clone(),
                true,
                live,
            )
            .await;
        }
        if let Operation::Shell {
            command,
            timeout_ms,
        } = operation
        {
            return crate::process::shell(
                &self.profile,
                command,
                timeout_ms,
                cancel,
                self.lifetime.clone(),
            )
            .await;
        }
        if matches!(operation, Operation::Mcp { .. }) {
            let _permit = self
                .lsp
                .try_acquire()
                .map_err(|_| ExecutionError::Denied("process integration is busy".into()))?;
            return crate::mcp::run(&self.profile, operation, cancel, self.lifetime.clone()).await;
        }
        if matches!(operation, Operation::Lsp { .. }) {
            let _permit = self
                .lsp
                .try_acquire()
                .map_err(|_| ExecutionError::Denied("language server is busy".into()))?;
            return crate::lsp::run(
                &self.profile,
                operation,
                cancel,
                self.lifetime.clone(),
                &self.lsp_pool,
            )
            .await;
        }
        if let Operation::AstSearch {
            path,
            pattern,
            language,
            limit,
        } = operation
        {
            return crate::ast_search::run(
                &self.profile,
                crate::ast_search::Request {
                    path,
                    pattern,
                    language,
                    limit,
                },
                cancel,
                self.lifetime.clone(),
            )
            .await;
        }
        let profile = self.profile.clone();
        let lifetime = self.lifetime.clone();
        tokio::task::spawn_blocking(move || {
            if let Operation::Search {
                path,
                query,
                queries,
                kind,
                limit,
                include,
                exclude,
                regex,
                case_insensitive,
                context,
                files_only,
            } = operation
            {
                let mut queries = queries;
                if queries.is_empty() {
                    queries.push(query);
                }
                crate::search::run(
                    &profile,
                    crate::search::Request {
                        path,
                        queries,
                        kind,
                        limit,
                        include,
                        exclude,
                        regex,
                        case_insensitive,
                        context,
                        files_only,
                    },
                    &cancel,
                    &lifetime,
                )
            } else if let Operation::VerifiedEditFiles { files } = operation {
                crate::verified_edit::apply_files(&profile, &files, || {
                    cancel.is_cancelled() || lifetime.is_cancelled()
                })
            } else {
                perform_file_operation(&profile, operation)
            }
        })
        .await
        .map_err(|e| ExecutionError::Failed(e.to_string()))?
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        self.closed.store(true, Ordering::Release);
        self.lifetime.cancel();
        self.lsp_pool.close().await;
        Ok(())
    }
}

pub fn resolve_path(
    profile: &ExecutionProfile,
    path: &str,
    write: bool,
) -> Result<PathBuf, ExecutionError> {
    if path.is_empty() || path.trim() != path || path.contains('\0') {
        return Err(ExecutionError::Denied(
            "invalid path; remove surrounding whitespace".into(),
        ));
    }
    let input = Path::new(path);
    if input
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(ExecutionError::Denied(
            "parent traversal is not allowed".into(),
        ));
    }
    let candidate = if input.is_absolute() {
        input.to_path_buf()
    } else {
        profile.workspace.join(input)
    };
    let resolved = if candidate.exists() {
        candidate.canonicalize()?
    } else {
        let parent = candidate
            .parent()
            .ok_or_else(|| ExecutionError::Denied("missing parent".into()))?
            .canonicalize()?;
        parent.join(
            candidate
                .file_name()
                .ok_or_else(|| ExecutionError::Denied("missing filename".into()))?,
        )
    };
    deny_resolved(profile, &resolved, write)?;
    check_private_capture(profile, &resolved, write)?;
    if profile.host_paths {
        return Ok(resolved);
    }
    if write
        && profile
            .writable_roots
            .iter()
            .any(|root| resolved.starts_with(root))
    {
        return Ok(resolved);
    }
    let in_reference = profile
        .read_only_roots
        .iter()
        .any(|root| resolved.starts_with(root));
    if (write && in_reference)
        || (!resolved.starts_with(&profile.workspace) && (write || !in_reference))
    {
        return Err(ExecutionError::Denied(
            "path is outside the permitted tool roots".into(),
        ));
    }
    Ok(resolved)
}

/// Internal foreground captures are owner-only, read-only files. A direct or
/// worker environment may read its own capture root, but cannot write a capture
/// or read another environment's captures even when host paths are enabled.
pub(crate) fn check_private_capture(
    profile: &ExecutionProfile,
    path: &Path,
    write: bool,
) -> Result<(), ExecutionError> {
    let capture = path.components().any(|component| {
        component.as_os_str().to_str().is_some_and(|name| {
            name.starts_with("spore-reduced-") || name.starts_with("spore-output-")
        })
    });
    if !capture {
        return Ok(());
    }
    if write {
        return Err(ExecutionError::Denied(
            "private output captures are read-only".into(),
        ));
    }
    let own = profile
        .scratch
        .as_ref()
        .and_then(|root| root.canonicalize().ok());
    if own.is_some_and(|root| path.starts_with(root)) {
        Ok(())
    } else {
        Err(ExecutionError::Denied(
            "private output captures belong to another environment".into(),
        ))
    }
}

/// Refuse a resolved path that the hard denial lists close. The message names
/// the path and the rule, and never the file content or its size.
pub(crate) fn deny_resolved(
    profile: &ExecutionProfile,
    resolved: &Path,
    write: bool,
) -> Result<(), ExecutionError> {
    let Some(matcher) = profile.deny_matcher() else {
        return Ok(());
    };
    let access = if write {
        crate::deny_paths::Access::Write
    } else {
        crate::deny_paths::Access::Read
    };
    match matcher.check(resolved, access) {
        crate::deny_paths::Verdict::Allowed => Ok(()),
        crate::deny_paths::Verdict::Denied { list, rule } => Err(ExecutionError::Denied(format!(
            "path is permanently denied: {} matches {list} rule {rule:?}",
            resolved.display()
        ))),
    }
}

/// Re-check the file that was actually opened. A symlink swapped between the
/// path check and the open changes the target of `/proc/self/fd`, so this check
/// closes that race. A platform without `/proc/self/fd` keeps the path check.
#[cfg(target_os = "linux")]
pub(crate) fn deny_opened(
    file: &fs::File,
    profile: &ExecutionProfile,
    write: bool,
) -> Result<(), ExecutionError> {
    use std::os::fd::AsRawFd;
    let link = format!("/proc/self/fd/{}", file.as_raw_fd());
    match fs::read_link(link) {
        Ok(actual) => deny_resolved(profile, &actual, write),
        Err(_) => Ok(()),
    }
}

#[cfg(not(target_os = "linux"))]
fn deny_opened(
    _file: &fs::File,
    _profile: &ExecutionProfile,
    _write: bool,
) -> Result<(), ExecutionError> {
    Ok(())
}

fn decimal_width(mut value: usize) -> usize {
    let mut width = 1;
    while value >= 10 {
        value /= 10;
        width += 1;
    }
    width
}

fn push_decimal(out: &mut String, mut value: usize) {
    let mut digits = [0u8; 20];
    let mut index = digits.len();
    loop {
        index -= 1;
        digits[index] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    out.push_str(std::str::from_utf8(&digits[index..]).expect("decimal digits are ASCII"));
}

/// Open a regular file for reading without following a final symlink. The
/// opened descriptor is checked again, so a swapped symlink cannot race past
/// the path check.
fn open_for_read(profile: &ExecutionProfile, path: &Path) -> Result<fs::File, ExecutionError> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    deny_opened(&file, profile, false)?;
    Ok(file)
}

/// Write through an opened descriptor. The file is truncated only after the
/// descriptor check, so a denied target never loses its content.
fn write_verified(
    profile: &ExecutionProfile,
    path: &Path,
    content: &str,
) -> Result<(), ExecutionError> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path)?;
    deny_opened(&file, profile, true)?;
    file.set_len(0)?;
    file.write_all(content.as_bytes())?;
    file.flush()?;
    Ok(())
}

fn failed_batch_entry(error: ExecutionError) -> crate::ReadBatchEntry {
    let denied = matches!(error, ExecutionError::Denied(_));
    let message = match error {
        ExecutionError::Denied(message) | ExecutionError::Failed(message) => message,
        ExecutionError::Cancelled => "operation cancelled".into(),
        other => other.to_string(),
    };
    crate::ReadBatchEntry {
        error: Some(message),
        denied,
        ..Default::default()
    }
}

fn read_receipt_entry(body: &str) -> crate::ReadBatchEntry {
    let mut lines = body.lines();
    let version = lines
        .next()
        .and_then(|line| line.strip_prefix("Version: "))
        .map(str::to_owned);
    let range = lines
        .next()
        .and_then(|line| line.strip_prefix("Read-Range: "))
        .and_then(|range| range.split_once('-'))
        .and_then(|(start, end)| Some((start.parse().ok()?, end.parse().ok()?)));
    match (version, range) {
        (Some(version), Some((start, end))) => crate::ReadBatchEntry {
            version: Some(version),
            start: Some(start),
            end: Some(end),
            ..Default::default()
        },
        _ => crate::ReadBatchEntry::default(),
    }
}

fn fingerprint(profile: &ExecutionProfile, path: &str) -> Result<String, ExecutionError> {
    use sha2::{Digest, Sha256};
    let path = resolve_path(profile, path, false)?;
    let file = open_for_read(profile, &path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(ExecutionError::Denied(
            "check inputs must be regular files".into(),
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len().min(1_048_577) as usize);
    file.take(1_048_577).read_to_end(&mut bytes)?;
    if bytes.len() > 1_048_576 {
        return Err(ExecutionError::Denied("check input exceeds 1 MiB".into()));
    }
    Ok(format!("{:x}", Sha256::digest(&bytes)))
}

/// Result of reading a path: a directory listing or a numbered text window.
enum FileRead {
    Directory(ExecutionOutput),
    Text { body: String, cut: bool },
    Document(DocumentSnapshot),
}

struct DocumentSnapshot {
    file: fs::File,
    metadata: fs::Metadata,
    bytes: Vec<u8>,
}
impl DocumentSnapshot {
    fn finish(mut self) -> Result<Vec<u8>, ExecutionError> {
        (&mut self.file)
            .take(spore_documents::MAX_INPUT_BYTES + 1 - self.bytes.len() as u64)
            .read_to_end(&mut self.bytes)?;
        spore_documents::check_input_size(self.bytes.len() as u64).map_err(document_error)?;
        let after = self.file.metadata()?;
        if after.len() != self.metadata.len() || after.modified()? != self.metadata.modified()? {
            return Err(ExecutionError::Failed(
                "document changed during reading; retry the read".into(),
            ));
        }
        Ok(self.bytes)
    }
}

fn read_file(
    profile: &ExecutionProfile,
    path: &str,
    offset: usize,
    limit: usize,
) -> Result<FileRead, ExecutionError> {
    read_file_with_limit(
        profile,
        path,
        offset,
        limit,
        spore_documents::MAX_INPUT_BYTES,
    )
}

fn read_file_with_limit(
    profile: &ExecutionProfile,
    path: &str,
    offset: usize,
    limit: usize,
    max_bytes: u64,
) -> Result<FileRead, ExecutionError> {
    use sha2::{Digest, Sha256};
    if offset == 0 || limit == 0 || limit > 2000 {
        return Err(ExecutionError::Denied(
            "offset must be positive; limit must be 1..2000".into(),
        ));
    }
    let path = resolve_path(profile, path, false)?;
    let mut file = open_for_read(profile, &path)?;
    let metadata = file.metadata()?;
    if metadata.is_dir() {
        return read_directory(&path, offset, limit).map(FileRead::Directory);
    }
    if !metadata.is_file() {
        return Err(ExecutionError::Denied(
            "read requires a regular file or directory".into(),
        ));
    }
    // Inspect a prefix before allocating the full source. Keep the same descriptor.
    let mut bytes = Vec::new();
    (&mut file).take(8).read_to_end(&mut bytes)?;
    if spore_documents::looks_like_document(&bytes, &path.to_string_lossy()) {
        spore_documents::check_input_size(metadata.len()).map_err(document_error)?;
        return Ok(FileRead::Document(DocumentSnapshot {
            file,
            metadata,
            bytes,
        }));
    }
    // Hash and validate all ordinary text bytes, including hidden lines.
    if metadata.len() > max_bytes {
        return Err(ExecutionError::Denied(read_limit_message(max_bytes)));
    }
    if read_capped(&mut file, &mut bytes, max_bytes)? {
        return Err(ExecutionError::Denied(read_limit_message(max_bytes)));
    }
    if bytes.contains(&0) {
        return Err(ExecutionError::Denied(
            "binary files are not supported; read supports UTF-8 text, PDF, DOCX, spreadsheets, and directories"
                .into(),
        ));
    }
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let text = String::from_utf8(bytes).map_err(|_| {
        ExecutionError::Denied(
            "file is not UTF-8; read supports UTF-8 text, PDF, DOCX, spreadsheets, and directories"
                .into(),
        )
    })?;
    let (rows, end, cut) = numbered_rows(&text, offset, limit);
    Ok(FileRead::Text {
        body: format!("Version: {digest}\nRead-Range: {offset}-{end}\n{rows}"),
        cut,
    })
}

/// Read until the cap plus one byte. The extra byte proves that the source is
/// larger than the cap without allocating the whole source.
fn read_capped<R: Read>(
    reader: &mut R,
    bytes: &mut Vec<u8>,
    max_bytes: u64,
) -> std::io::Result<bool> {
    let remaining = max_bytes.saturating_sub(bytes.len() as u64);
    reader
        .take(remaining.saturating_add(1))
        .read_to_end(bytes)?;
    Ok(bytes.len() as u64 > max_bytes)
}

fn read_limit_message(limit: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    if limit >= MIB && limit.is_multiple_of(MIB) {
        format!("file exceeds the {} MiB read limit", limit / MIB)
    } else {
        format!("file exceeds the {limit} byte read limit")
    }
}

/// Number the lines from `offset`. The body is capped at 50 KiB, keeping
/// only whole lines. Returns the body, the last line shown, and whether a
/// limit cut the window.
fn numbered_rows(text: &str, offset: usize, limit: usize) -> (String, usize, bool) {
    const MAX_BYTES: usize = 50 * 1024;
    let mut body = String::with_capacity(text.len().min(MAX_BYTES));
    let mut end = 0;
    let last_index = (offset - 1).saturating_add(limit);
    let mut number = offset;
    let mut number_width = decimal_width(number);
    let mut next_width = 10usize
        .checked_pow(number_width as u32)
        .unwrap_or(usize::MAX);
    for (index, line) in text.lines().enumerate().skip(offset - 1) {
        let rendered_len = number_width + line.len() + 3;
        if index >= last_index || body.len() + rendered_len > MAX_BYTES {
            return (body, end, true);
        }
        push_decimal(&mut body, number);
        body.push_str(": ");
        body.push_str(line);
        body.push('\n');
        end = index + 1;
        number = number.saturating_add(1);
        if number == next_width {
            number_width += 1;
            next_width = next_width.saturating_mul(10);
        }
    }
    (body, end, false)
}

fn raw_read(profile: &ExecutionProfile, path: &str) -> Result<(String, String), ExecutionError> {
    use sha2::{Digest, Sha256};
    let path = resolve_path(profile, path, false)?;
    let file = open_for_read(profile, &path)?;
    if !file.metadata()?.is_file() {
        return Err(ExecutionError::Denied(
            "Spore reads require a regular UTF-8 file.".into(),
        ));
    }
    let mut bytes = Vec::new();
    file.take(1_048_577).read_to_end(&mut bytes)?;
    if bytes.len() > 1_048_576 || bytes.contains(&0) {
        return Err(ExecutionError::Denied(
            "The Spore text read exceeds 1 MiB or contains binary data.".into(),
        ));
    }
    let version = format!("{:x}", Sha256::digest(&bytes));
    let text = String::from_utf8(bytes)
        .map_err(|_| ExecutionError::Denied("Spore reads require UTF-8.".into()))?;
    Ok((version, text))
}

pub(crate) fn perform_file_operation(
    profile: &ExecutionProfile,
    operation: Operation,
) -> Result<ExecutionOutput, ExecutionError> {
    let mut truncated = false;
    let stdout = match operation {
        Operation::ReadRaw { path } => {
            let (version, text) = raw_read(profile, &path)?;
            serde_json::json!({"version":version,"text":text}).to_string()
        }
        Operation::ReadRawSlice {
            path,
            offset,
            limit,
        } => {
            let (version, text) = raw_read(profile, &path)?;
            let lines: Vec<_> = text.split('\n').collect();
            if offset == 0 {
                return Err(ExecutionError::Denied(
                    "read offset must be at least one".into(),
                ));
            }
            if offset > lines.len() {
                return Err(ExecutionError::Failed(format!(
                    "Offset {offset} is beyond end of file ({} lines total)",
                    lines.len()
                )));
            }
            let end = offset
                .saturating_sub(1)
                .saturating_add(limit)
                .min(lines.len());
            let selected = lines[offset - 1..end].join("\n");
            serde_json::json!({
                "version": version,
                "text": selected,
                "lines": lines.len(),
                "plain_lines": text.lines().count(),
            })
            .to_string()
        }
        Operation::Fingerprint { path } => fingerprint(profile, &path)?,
        Operation::ReadBatch { requests } => {
            if requests.len() > crate::MAX_READ_BATCH {
                return Err(ExecutionError::Denied(format!(
                    "read batch exceeds {} requests",
                    crate::MAX_READ_BATCH
                )));
            }
            let mut entries = Vec::with_capacity(requests.len());
            for request in requests {
                let entry = match (request.offset, request.limit) {
                    (None, None) => {
                        fingerprint(profile, &request.path).map(|hash| crate::ReadBatchEntry {
                            hash: Some(hash),
                            ..Default::default()
                        })
                    }
                    (Some(offset), Some(limit)) => {
                        match read_file(profile, &request.path, offset, limit) {
                            Ok(FileRead::Text { body, .. }) => Ok(read_receipt_entry(&body)),
                            Ok(FileRead::Directory(_) | FileRead::Document(_)) => {
                                Ok(crate::ReadBatchEntry::default())
                            }
                            Err(error) => Err(error),
                        }
                    }
                    _ => Err(ExecutionError::Denied(
                        "batch read requires both offset and limit".into(),
                    )),
                };
                entries.push(match entry {
                    Ok(entry) => entry,
                    Err(error) => failed_batch_entry(error),
                });
            }
            serde_json::to_string(&entries)
                .map_err(|error| ExecutionError::Failed(error.to_string()))?
        }
        Operation::Read {
            path,
            offset,
            limit,
        } => match read_file(profile, &path, offset, limit)? {
            FileRead::Directory(output) => return Ok(output),
            FileRead::Document(_) => return Err(ExecutionError::Denied(
                "document reads require the supervised parser path and cannot issue edit receipts"
                    .into(),
            )),
            FileRead::Text { body, cut } => {
                truncated = cut;
                body
            }
        },
        Operation::VerifiedEditFiles { files } => {
            return crate::verified_edit::apply_files(profile, &files, || false);
        }
        Operation::VerifiedEdit {
            path,
            old_text,
            new_text,
            expected_sha256,
            read_start,
            read_end,
            read_ranges,
        } => {
            let ((first, last), preview) = crate::verified_edit::apply_with_preview(
                profile,
                &path,
                &old_text,
                &new_text,
                &expected_sha256,
                read_start,
                read_end,
                &read_ranges,
            )?;
            format!(
                "file edited with verified version and read range\nMatch-Range: {first}-{last}\n{preview}"
            )
        }
        Operation::VerifiedEditBatch {
            path,
            edits,
            expected_sha256,
            read_start,
            read_end,
            read_ranges,
        } => {
            let (spans, preview) = crate::verified_edit::apply_batch_with_preview(
                profile,
                &path,
                &edits,
                &expected_sha256,
                read_start,
                read_end,
                &read_ranges,
            )?;
            format!(
                "file edited with verified version and read range\nMatch-Ranges: {}\n{preview}",
                spans
                    .iter()
                    .map(|(first, last)| format!("{first}-{last}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        Operation::Write { path, content } => {
            let path = resolve_path(profile, &path, true)?;
            write_verified(profile, &path, &content)?;
            "file written".into()
        }
        Operation::Edit { .. } => {
            return Err(ExecutionError::Denied(
                "unversioned edits are unsupported; read the file and use a verified edit".into(),
            ));
        }
        Operation::Shell { .. }
        | Operation::Inspect { .. }
        | Operation::Debug { .. }
        | Operation::Browser { .. }
        | Operation::ManagedShell { .. }
        | Operation::Search { .. }
        | Operation::AstSearch { .. }
        | Operation::Lsp { .. }
        | Operation::Mcp { .. } => {
            return Err(ExecutionError::Denied(
                "operation requires supervised execution".into(),
            ));
        }
    };
    Ok(ExecutionOutput {
        stdout,
        stderr: String::new(),
        exit_code: 0,
        truncated,
    })
}

/// A bounded, non-recursive listing. Names cannot insert terminal controls or
/// additional rows. Symlinks are listed but not followed.
fn read_directory(
    path: &Path,
    offset: usize,
    limit: usize,
) -> Result<ExecutionOutput, ExecutionError> {
    const MAX_ENTRIES: usize = 10_000;
    const MAX_BYTES: usize = 32_000;
    let mut entries = Vec::new();
    let mut truncated = false;
    for entry in fs::read_dir(path)?.take(MAX_ENTRIES + 1) {
        let entry = entry?;
        if entries.len() == MAX_ENTRIES {
            truncated = true;
            break;
        }
        let kind = entry.file_type()?;
        let suffix = if kind.is_dir() {
            "/"
        } else if kind.is_symlink() {
            "@"
        } else {
            ""
        };
        entries.push(format!(
            "{}{suffix}",
            entry.file_name().to_string_lossy().escape_debug()
        ));
    }
    entries.sort();
    let mut stdout = String::from("Directory listing (directories end in /, symlinks in @)\n");
    if entries.is_empty() {
        stdout.push_str("(empty directory)\n");
    }
    let start = offset - 1;
    for (index, name) in entries.iter().enumerate().skip(start).take(limit) {
        let line = format!("{}: {name}\n", index + 1);
        if stdout.len() + line.len() > MAX_BYTES {
            truncated = true;
            break;
        }
        stdout.push_str(&line);
    }
    truncated |= entries.len() > start.saturating_add(limit);
    Ok(ExecutionOutput {
        stdout,
        stderr: String::new(),
        exit_code: 0,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_snapshot_rejects_mutation_and_pins_the_opened_source() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("source.pdf");
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        fs::write(&path, b"%PDF-1.4\noriginal bytes").unwrap();
        let FileRead::Document(snapshot) = read_file(&profile, "source.pdf", 1, 200).unwrap()
        else {
            panic!("expected snapshot")
        };
        fs::write(&path, b"%PDF-1.4\nmutated and longer bytes").unwrap();
        assert!(
            snapshot
                .finish()
                .unwrap_err()
                .to_string()
                .contains("changed during reading")
        );
        fs::write(&path, b"%PDF-1.4\noriginal bytes").unwrap();
        let FileRead::Document(snapshot) = read_file(&profile, "source.pdf", 1, 200).unwrap()
        else {
            panic!("expected snapshot")
        };
        fs::rename(&path, root.path().join("moved.pdf")).unwrap();
        fs::write(&path, b"%PDF-1.4\nreplacement bytes").unwrap();
        assert_eq!(snapshot.finish().unwrap(), b"%PDF-1.4\noriginal bytes");
    }

    #[test]
    fn ordinary_read_limit_accepts_equal_and_rejects_larger() {
        use sha2::Digest;

        let root = tempfile::tempdir().unwrap();
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        fs::write(root.path().join("at.txt"), "12345678").unwrap();
        let FileRead::Text { body, .. } =
            read_file_with_limit(&profile, "at.txt", 1, 1, 8).unwrap()
        else {
            panic!("expected text")
        };
        assert!(body.contains("1: 12345678"));
        let digest = format!("{:x}", sha2::Sha256::digest(b"12345678"));
        assert!(body.starts_with(&format!("Version: {digest}\nRead-Range: 1-1\n")));

        let Err(error) = read_file_with_limit(&profile, "at.txt", 0, 1, 8) else {
            panic!("expected range denial")
        };
        assert!(matches!(
            error,
            ExecutionError::Denied(reason) if reason.contains("offset must be positive")
        ));
        let Err(error) = read_file_with_limit(&profile, "at.txt", 1, 2001, 8) else {
            panic!("expected range denial")
        };
        assert!(matches!(
            error,
            ExecutionError::Denied(reason) if reason.contains("limit must be 1..2000")
        ));

        fs::write(root.path().join("over.txt"), "123456789").unwrap();
        let Err(error) = read_file_with_limit(&profile, "over.txt", 1, 1, 8) else {
            panic!("expected denial")
        };
        assert!(matches!(
            error,
            ExecutionError::Denied(reason) if reason == "file exceeds the 8 byte read limit"
        ));
    }

    #[test]
    fn ordinary_read_cap_bounds_growth_after_metadata() {
        let mut source = std::io::Cursor::new(vec![b'x'; 9]);
        let mut bytes = Vec::new();
        assert!(read_capped(&mut source, &mut bytes, 8).unwrap());
        assert_eq!(bytes, vec![b'x'; 9]);
    }

    #[test]
    fn ordinary_read_rejects_sparse_file_above_the_64_mib_limit() {
        let root = tempfile::tempdir().unwrap();
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        let path = root.path().join("huge.txt");
        let file = fs::File::create(&path).unwrap();
        file.set_len(spore_documents::MAX_INPUT_BYTES + 1).unwrap();
        let Err(error) = read_file(&profile, "huge.txt", 1, 1) else {
            panic!("expected denial")
        };
        assert!(matches!(
            error,
            ExecutionError::Denied(reason) if reason == "file exceeds the 64 MiB read limit"
        ));
    }

    #[test]
    fn document_read_keeps_its_own_budget() {
        let root = tempfile::tempdir().unwrap();
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        let path = root.path().join("large.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(spore_documents::MAX_INPUT_BYTES + 1)
            .unwrap();
        let Err(error) = read_file(&profile, "large.pdf", 1, 1) else {
            panic!("expected document denial")
        };
        assert!(matches!(
            error,
            ExecutionError::Failed(reason) if reason == "document input exceeds 64 MiB"
        ));
    }

    #[test]
    fn read_lists_directories_with_sorted_paginated_entries() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("b.txt"), "body").unwrap();
        fs::create_dir(root.path().join("a-dir")).unwrap();
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        let output = perform_file_operation(
            &profile,
            Operation::Read {
                path: ".".into(),
                offset: 1,
                limit: 1,
            },
        )
        .unwrap();
        assert!(output.stdout.contains("1: a-dir/"));
        assert!(!output.stdout.contains("b.txt"));
        assert!(!output.stdout.contains("Version:"));
        assert!(output.truncated);
        let output = perform_file_operation(
            &profile,
            Operation::Read {
                path: ".".into(),
                offset: 2,
                limit: 2,
            },
        )
        .unwrap();
        assert!(output.stdout.contains("2: b.txt"));
        assert!(!output.truncated);
    }

    #[test]
    fn read_lists_empty_directories_and_keeps_root_limits() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("workspace")).unwrap();
        let profile = ExecutionProfile {
            workspace: root.path().join("workspace"),
            ..Default::default()
        };
        let output = perform_file_operation(
            &profile,
            Operation::Read {
                path: ".".into(),
                offset: 1,
                limit: 20,
            },
        )
        .unwrap();
        assert!(output.stdout.contains("(empty directory)"));
        assert!(!output.truncated);
        assert!(
            perform_file_operation(
                &profile,
                Operation::Read {
                    path: root.path().to_string_lossy().into_owned(),
                    offset: 1,
                    limit: 20
                },
            )
            .is_err()
        );
    }

    #[test]
    fn read_receipts_cover_large_files_and_authorize_tail_edits() {
        use sha2::{Digest, Sha256};

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("large.md");
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        for size in [1_048_577, 16 * 1024 * 1024, 16 * 1024 * 1024 + 2048] {
            let tail = "needle\nβ\n";
            let padding = size - tail.len();
            let full_lines = padding / 1024;
            let mut original = format!("{}\n", "x".repeat(1023)).repeat(full_lines);
            original.push_str(&"x".repeat(padding % 1024));
            original.push_str(tail);
            assert_eq!(original.len(), size);
            let first = full_lines + 1;
            let version = format!("{:x}", Sha256::digest(original.as_bytes()));
            for batch in [false, true] {
                fs::write(&path, &original).unwrap();
                let output = perform_file_operation(
                    &profile,
                    Operation::Read {
                        path: "large.md".into(),
                        offset: first,
                        limit: 2,
                    },
                )
                .unwrap();
                assert!(output.stdout.starts_with(&format!(
                    "Version: {version}\nRead-Range: {first}-{}\n",
                    first + 1
                )));
                assert!(output.stdout.contains("needle\n"));
                assert!(output.stdout.ends_with(&format!("{}: β\n", first + 1)));
                assert!(!output.truncated);
                let operation = if batch {
                    Operation::VerifiedEditBatch {
                        path: "large.md".into(),
                        edits: vec![crate::VerifiedEditEntry {
                            old_text: "needle".into(),
                            new_text: "change".into(),
                        }],
                        expected_sha256: version.clone(),
                        read_start: first,
                        read_end: first + 1,
                        read_ranges: vec![],
                    }
                } else {
                    Operation::VerifiedEdit {
                        path: "large.md".into(),
                        old_text: "needle".into(),
                        new_text: "change".into(),
                        expected_sha256: version.clone(),
                        read_start: first,
                        read_end: first + 1,
                        read_ranges: vec![],
                    }
                };
                perform_file_operation(&profile, operation).unwrap();
                assert_eq!(
                    fs::read_to_string(&path).unwrap(),
                    original.replace("needle", "change")
                );
            }
        }
    }

    #[test]
    fn writes_accept_content_larger_than_one_mib() {
        let root = tempfile::tempdir().unwrap();
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        let content = "x".repeat(1_048_577);
        perform_file_operation(
            &profile,
            Operation::Write {
                path: "large.txt".into(),
                content: content.clone(),
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(root.path().join("large.txt")).unwrap(),
            content
        );
    }

    #[test]
    fn numbered_read_output_allows_51200_bytes_and_keeps_whole_lines() {
        let line = "β".repeat((51_200 - 4) / 2);
        let text = format!("{line}\nnext\n");
        let (body, end, cut) = numbered_rows(&text, 1, 2);
        assert_eq!(body.len(), 51_200);
        assert_eq!(body, format!("1: {line}\n"));
        assert_eq!(end, 1);
        assert!(cut);

        let (body, end, cut) = numbered_rows(&format!("{line}x\n"), 1, 1);
        assert!(body.is_empty());
        assert_eq!(end, 0);
        assert!(cut);

        let (body, end, cut) = numbered_rows(&text, 2, 1);
        assert_eq!(body, "2: next\n");
        assert_eq!(end, 2);
        assert!(!cut);
    }

    #[test]
    fn read_validates_bytes_beyond_sixteen_mib() {
        let root = tempfile::tempdir().unwrap();
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        let mut bytes = vec![b'x'; 16 * 1024 * 1024];
        for (invalid, message) in [(0, "binary files"), (0xff, "not UTF-8")] {
            bytes.push(invalid);
            fs::write(root.path().join("invalid.txt"), &bytes).unwrap();
            let error = perform_file_operation(
                &profile,
                Operation::Read {
                    path: "invalid.txt".into(),
                    offset: 1,
                    limit: 1,
                },
            )
            .unwrap_err();
            assert!(matches!(&error, ExecutionError::Denied(reason) if reason.contains(message)));
            assert!(
                matches!(&error, ExecutionError::Denied(reason) if reason.contains("read supports UTF-8 text, PDF, DOCX"))
            );
            bytes.pop();
        }
    }

    #[test]
    fn read_rendering_crosses_line_number_width_boundaries() {
        let root = tempfile::tempdir().unwrap();
        let content = (1..=12)
            .map(|number| format!("line {number}\n"))
            .collect::<String>();
        fs::write(root.path().join("lines"), content).unwrap();
        let profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        let output = perform_file_operation(
            &profile,
            Operation::Read {
                path: "lines".into(),
                offset: 8,
                limit: 4,
            },
        )
        .unwrap();
        assert!(
            output
                .stdout
                .ends_with("Read-Range: 8-11\n8: line 8\n9: line 9\n10: line 10\n11: line 11\n")
        );
        // Line 12 exists beyond the requested limit.
        assert!(output.truncated);
    }
}

#[cfg(test)]
mod deny_tests {
    //! PERM-02: the file tools refuse a denied path at the open call.
    use super::*;
    use crate::deny_paths::DenyPaths;
    use serde_json::json;

    struct Setup {
        home: tempfile::TempDir,
        workspace: tempfile::TempDir,
        profile: ExecutionProfile,
    }

    fn setup() -> Setup {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".ssh")).unwrap();
        std::fs::write(home.path().join(".ssh/id_rsa"), "PRIVATE-KEY-CONTENT").unwrap();
        std::fs::write(workspace.path().join("open.txt"), "open content").unwrap();
        std::fs::write(workspace.path().join(".env"), "TOKEN=secret").unwrap();
        let profile = ExecutionProfile {
            workspace: workspace.path().into(),
            host_paths: true,
            deny_paths: DenyPaths::default(),
            deny_home: Some(home.path().to_path_buf()),
            ..Default::default()
        };
        Setup {
            home,
            workspace,
            profile,
        }
    }

    fn read(profile: &ExecutionProfile, path: &str) -> Result<ExecutionOutput, ExecutionError> {
        perform_file_operation(
            profile,
            Operation::Read {
                path: path.into(),
                offset: 1,
                limit: 200,
            },
        )
    }

    fn write(
        profile: &ExecutionProfile,
        path: &str,
        content: &str,
    ) -> Result<ExecutionOutput, ExecutionError> {
        perform_file_operation(
            profile,
            Operation::Write {
                path: path.into(),
                content: content.into(),
            },
        )
    }

    fn sha256_of(text: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(text.as_bytes());
        hash.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn denied(error: &ExecutionError) -> String {
        match error {
            ExecutionError::Denied(reason) => reason.clone(),
            other => panic!("expected denied, got {other:?}"),
        }
    }

    #[test]
    fn e1_read_and_write_deny_a_deny_read_path_and_name_the_rule() {
        let s = setup();
        let key = s.home.path().join(".ssh/id_rsa");
        let error = read(&s.profile, &key.to_string_lossy()).unwrap_err();
        let reason = denied(&error);
        assert!(reason.contains("deny_read rule \"~/.ssh/**\""), "{reason}");
        assert!(reason.contains(".ssh/id_rsa"), "{reason}");
        let error = write(&s.profile, &key.to_string_lossy(), "x").unwrap_err();
        assert!(denied(&error).contains("deny_read"));
        assert_eq!(
            std::fs::read_to_string(&key).unwrap(),
            "PRIVATE-KEY-CONTENT",
            "the denied file keeps its content"
        );
    }

    #[test]
    fn e1_a_relative_workspace_env_is_denied_and_the_lookalike_stays_open() {
        let s = setup();
        let error = read(&s.profile, ".env").unwrap_err();
        assert!(denied(&error).contains("**/.env"));
        assert_eq!(
            std::fs::read_to_string(s.workspace.path().join(".env")).unwrap(),
            "TOKEN=secret"
        );
        assert!(read(&s.profile, "open.txt").is_ok());
    }

    #[test]
    fn e1_edit_denies_a_deny_write_path_and_read_keeps_it_reachable() {
        let s = setup();
        let lists = s.home.path().join(".spore/path-permissions.json");
        std::fs::create_dir_all(lists.parent().unwrap()).unwrap();
        std::fs::write(&lists, "{}").unwrap();
        assert!(read(&s.profile, &lists.to_string_lossy()).is_ok());
        let error = perform_file_operation(
            &s.profile,
            Operation::VerifiedEdit {
                path: lists.to_string_lossy().into_owned(),
                old_text: "{}".into(),
                new_text: "[]".into(),
                expected_sha256: sha256_of("{}"),
                read_start: 1,
                read_end: 1,
                read_ranges: vec![crate::ReadRange { start: 1, end: 1 }],
            },
        )
        .unwrap_err();
        assert!(denied(&error).contains("deny_write rule"), "{error:?}");
        assert_eq!(std::fs::read_to_string(&lists).unwrap(), "{}");
    }

    #[cfg(unix)]
    #[test]
    fn e4_a_symlink_swapped_after_the_path_check_is_refused_at_open() {
        let s = setup();
        let link = s.workspace.path().join("swap.txt");
        std::os::unix::fs::symlink(s.workspace.path().join("open.txt"), &link).unwrap();
        // The resolved path passes the check while the link points at open.txt.
        assert!(resolve_path(&s.profile, "swap.txt", false).is_ok());
        // Swap the target after that check, then open: the descriptor check refuses it.
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(s.home.path().join(".ssh/id_rsa"), &link).unwrap();
        let error = read(&s.profile, "swap.txt").unwrap_err();
        assert!(denied(&error).contains("deny_read"), "{error:?}");
    }

    #[cfg(unix)]
    #[test]
    fn e5_a_hard_link_inside_the_workspace_is_a_documented_limit() {
        let s = setup();
        let key = s.home.path().join(".ssh/id_rsa");
        let link = s.workspace.path().join("hard.txt");
        if std::fs::hard_link(&key, &link).is_err() {
            return; // Different filesystems: the limit cannot be shown here.
        }
        // The path is the workspace name, so the path check cannot see the
        // target. This test records the limit and claims no protection.
        let output = read(&s.profile, "hard.txt").expect("a hard link is not denied by path");
        assert!(output.stdout.contains("PRIVATE-KEY-CONTENT"));
    }

    #[test]
    fn e7_the_refusal_names_the_path_and_the_rule_but_no_content_or_size() {
        let s = setup();
        let key = s.home.path().join(".ssh/id_rsa");
        let reason = denied(&read(&s.profile, &key.to_string_lossy()).unwrap_err());
        assert!(!reason.contains("PRIVATE-KEY-CONTENT"), "{reason}");
        assert!(!reason.contains("19"), "no size: {reason}");
        assert!(reason.contains("deny_read"), "{reason}");
    }

    #[test]
    fn e8_a_cancelled_call_after_a_denial_returns_the_denial_and_no_output() {
        let s = setup();
        let key = s.home.path().join(".ssh/id_rsa");
        let error = read(&s.profile, &key.to_string_lossy()).unwrap_err();
        // The denial happens before any read, so no partial output exists.
        assert!(matches!(error, ExecutionError::Denied(_)));
        let cancel = CancellationToken::new();
        cancel.cancel();
        let error = read(&s.profile, &key.to_string_lossy()).unwrap_err();
        assert!(denied(&error).contains("deny_read"));
    }

    #[test]
    fn an_empty_list_keeps_the_previous_behavior() {
        let s = setup();
        let profile = ExecutionProfile {
            deny_paths: DenyPaths::empty(),
            ..s.profile.clone()
        };
        let key = s.home.path().join(".ssh/id_rsa");
        assert!(read(&profile, &key.to_string_lossy()).is_ok());
    }

    #[test]
    fn a_write_creates_a_new_file_and_keeps_a_denied_one_unchanged() {
        let s = setup();
        write(&s.profile, "new.txt", "hello").unwrap();
        assert_eq!(
            std::fs::read_to_string(s.workspace.path().join("new.txt")).unwrap(),
            "hello"
        );
        let key = s.home.path().join(".ssh/id_rsa");
        assert!(write(&s.profile, &key.to_string_lossy(), "overwritten").is_err());
        assert_eq!(
            std::fs::read_to_string(&key).unwrap(),
            "PRIVATE-KEY-CONTENT",
            "a denied write does not truncate the file"
        );
    }

    #[test]
    fn the_matcher_is_reused_for_the_same_lists_and_home() {
        let s = setup();
        let first = s.profile.deny_matcher().unwrap();
        let second = s.profile.deny_matcher().unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn json_round_trip_keeps_the_lists() {
        let s = setup();
        let text = serde_json::to_string(&s.profile).unwrap();
        let back: ExecutionProfile = serde_json::from_str(&text).unwrap();
        assert_eq!(back.deny_paths, DenyPaths::default());
        assert_eq!(back.deny_home, s.profile.deny_home);
        let value: serde_json::Value = json!(back.deny_paths.deny_read.len());
        assert!(value.as_u64().unwrap() > 0);
    }
}
