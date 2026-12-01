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
    ledger: std::sync::Arc<quota::QuotaLedger>,
    quota: quota::QuotaReport,
}

#[async_trait]
impl ExecutionBackend for DirectBackend {
    fn name(&self) -> &'static str {
        "none"
    }
    async fn create(
        &self,
        mut profile: ExecutionProfile,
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
            profile,
            closed: AtomicBool::new(false),
            lifetime: CancellationToken::new(),
            lsp: tokio::sync::Semaphore::new(1),
            ledger: std::sync::Arc::new(quota::QuotaLedger::default()),
        }))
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
            return crate::lsp::run(&self.profile, operation, cancel, self.lifetime.clone()).await;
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
                kind,
                limit,
                exclude,
                regex,
                case_insensitive,
            } = operation
            {
                crate::search::run(
                    &profile,
                    crate::search::Request {
                        path,
                        query,
                        kind,
                        limit,
                        exclude,
                        regex,
                        case_insensitive,
                    },
                    &cancel,
                    &lifetime,
                )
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
    if profile.host_paths {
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

/// Open a regular file for reading without following a final symlink.
fn open_for_read(path: &Path) -> Result<fs::File, ExecutionError> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    Ok(options.open(path)?)
}

fn fingerprint(profile: &ExecutionProfile, path: &str) -> Result<String, ExecutionError> {
    use sha2::{Digest, Sha256};
    let path = resolve_path(profile, path, false)?;
    let file = open_for_read(&path)?;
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
}

fn read_file(
    profile: &ExecutionProfile,
    path: &str,
    offset: usize,
    limit: usize,
) -> Result<FileRead, ExecutionError> {
    use sha2::{Digest, Sha256};
    if offset == 0 || limit == 0 || limit > 2000 {
        return Err(ExecutionError::Denied(
            "offset must be positive; limit must be 1..2000".into(),
        ));
    }
    let path = resolve_path(profile, path, false)?;
    let file = open_for_read(&path)?;
    let metadata = file.metadata()?;
    if metadata.is_dir() {
        return read_directory(&path, offset, limit).map(FileRead::Directory);
    }
    if !metadata.is_file() {
        return Err(ExecutionError::Denied(
            "read requires a regular file or directory".into(),
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len().min(1_048_577) as usize);
    file.take(1_048_577).read_to_end(&mut bytes)?;
    let mut cut = bytes.len() > 1_048_576;
    bytes.truncate(1_048_576);
    if bytes.contains(&0) {
        return Err(ExecutionError::Denied(
            "binary files are not supported".into(),
        ));
    }
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let text =
        String::from_utf8(bytes).map_err(|_| ExecutionError::Denied("file is not UTF-8".into()))?;
    let (rows, end, rows_cut) = numbered_rows(&text, offset, limit);
    cut |= rows_cut;
    Ok(FileRead::Text {
        body: format!("Version: {digest}\nRead-Range: {offset}-{end}\n{rows}"),
        cut,
    })
}

/// Number the lines from `offset`. The body is capped at 32 KiB, so the
/// reservation is bounded even for a full 1 MiB input. Returns the body, the
/// last line shown, and whether a limit cut the window.
fn numbered_rows(text: &str, offset: usize, limit: usize) -> (String, usize, bool) {
    let mut body = String::with_capacity(text.len().min(32_000));
    let mut end = 0;
    let last_index = (offset - 1).saturating_add(limit);
    let mut number = offset;
    let mut number_width = decimal_width(number);
    let mut next_width = 10usize
        .checked_pow(number_width as u32)
        .unwrap_or(usize::MAX);
    for (index, line) in text.lines().enumerate().skip(offset - 1) {
        let rendered_len = number_width + line.len() + 3;
        if index >= last_index || body.len() + rendered_len > 32_000 {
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

pub(crate) fn perform_file_operation(
    profile: &ExecutionProfile,
    operation: Operation,
) -> Result<ExecutionOutput, ExecutionError> {
    let mut truncated = false;
    let stdout = match operation {
        Operation::Fingerprint { path } => fingerprint(profile, &path)?,
        Operation::Read {
            path,
            offset,
            limit,
        } => match read_file(profile, &path, offset, limit)? {
            FileRead::Directory(output) => return Ok(output),
            FileRead::Text { body, cut } => {
                truncated = cut;
                body
            }
        },
        Operation::VerifiedEdit {
            path,
            old_text,
            new_text,
            expected_sha256,
            read_start,
            read_end,
            read_ranges,
        } => {
            let (first, last) = crate::verified_edit::apply(
                profile,
                &path,
                &old_text,
                &new_text,
                &expected_sha256,
                read_start,
                read_end,
                &read_ranges,
            )?;
            format!("file edited with verified version and read range\nMatch-Range: {first}-{last}")
        }
        Operation::VerifiedEditBatch {
            path,
            edits,
            expected_sha256,
            read_start,
            read_end,
            read_ranges,
        } => {
            let spans = crate::verified_edit::apply_batch(
                profile,
                &path,
                &edits,
                &expected_sha256,
                read_start,
                read_end,
                &read_ranges,
            )?;
            format!(
                "file edited with verified version and read range\nMatch-Ranges: {}",
                spans
                    .iter()
                    .map(|(first, last)| format!("{first}-{last}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        Operation::Write { path, content } => {
            if content.len() > 1_048_576 {
                return Err(ExecutionError::Denied("write exceeds 1 MiB".into()));
            }
            let path = resolve_path(profile, &path, true)?;
            fs::write(path, content)?;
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
