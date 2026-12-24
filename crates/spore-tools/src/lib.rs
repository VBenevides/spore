//! Built-in tools behind execution contracts.

use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::Tool;
use spore_models::ToolDefinition;
use spore_policy::{
    DEFAULT_SHELL_TIMEOUT_MS, ExecutionEnvironment, ExecutionError, MAX_SHELL_TIMEOUT_MS,
    Operation, inspection::Inspection,
};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

/// Enough room for the longest marker (`usize` digits plus fixed text).
const PREVIEW_MARKER_RESERVE: usize = 64;
/// Native search serializes at most 50 KiB; the renderer must not cut it again.
const STRUCTURED_STDOUT_LIMIT: usize = 50 * 1024;

fn push_preview(out: &mut String, text: &str, limit: usize) {
    if text.len() <= limit {
        out.push_str(text);
        return;
    }
    // The command itself is in the tool call, so diagnostics at the end of a
    // long result are more useful than a head-and-tail split.
    let tail = limit.saturating_sub(PREVIEW_MARKER_RESERVE);
    let mut start = text.len().saturating_sub(tail);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    writeln!(out, "[preview truncated: first {start} bytes omitted]")
        .expect("writing to a String cannot fail");
    out.push_str(&text[start..]);
}

mod interface;
mod reduction;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ShellStatus {
    Ok,
    NoMatch,
    SigPipe,
    Failed,
}

impl ShellStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NoMatch => "no_match",
            Self::SigPipe => "sigpipe",
            Self::Failed => "failed",
        }
    }
}

fn command_contains(command: &str, phrase: &str) -> bool {
    let mut offset = 0;
    while let Some(index) = command[offset..].find(phrase) {
        let index = offset + index;
        let before = command[..index].chars().next_back();
        let after = command[index + phrase.len()..].chars().next();
        let word = |character: Option<char>| {
            character.is_some_and(|character| character.is_ascii_alphanumeric() || character == '_')
        };
        if !word(before) && !word(after) {
            return true;
        }
        offset = index + 1;
    }
    false
}

const SLEEP_POLLING_MESSAGE: &str =
    "Use blocking jobs start for long-running work. Sleep-polling is not allowed.";

fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn sleep_seconds(value: &str) -> Option<u64> {
    let split = value
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(value.len());
    let number = value[..split].parse::<u64>().ok()?;
    let multiplier = match &value[split..] {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3_600,
        _ => return None,
    };
    number.checked_mul(multiplier)
}

/// Reject long sleeps and compound sleep-polling loops before execution. This
/// runs in the bash tool rather than only the guard because an `off` approval
/// policy bypasses `Guard::check_command`.
fn tail_follows(segment: &str) -> bool {
    segment.to_ascii_lowercase().split('|').any(|stage| {
        let mut words = stage.split_whitespace();
        let mut program = words.next().unwrap_or("");
        while is_env_assignment(program) {
            program = words.next().unwrap_or("");
        }
        let program = program.rsplit('/').next().unwrap_or(program);
        program == "tail"
            && words.any(|word| {
                matches!(word, "-f" | "-F" | "--follow") || word.starts_with("--follow=")
            })
    })
}

fn sleep_polling_denied(command: &str) -> bool {
    let normalized = command.replace("&&", ";").replace("||", ";");
    let segments: Vec<_> = normalized.split([';', '\n']).collect();
    let mut has_sleep = false;
    for segment in &segments {
        let mut words = segment.split_whitespace();
        let mut program = words.next().unwrap_or("");
        while is_env_assignment(program) {
            program = words.next().unwrap_or("");
        }
        if program == "sleep" || program.ends_with("/sleep") {
            has_sleep = true;
            if words
                .next()
                .and_then(sleep_seconds)
                .is_some_and(|seconds| seconds >= 60)
            {
                return true;
            }
        }
    }
    if !has_sleep {
        return false;
    }
    let lower = command.to_ascii_lowercase();
    lower.contains(".complete")
        || lower.contains("test -f")
        || lower.contains("pgrep")
        || lower.contains("ps -p")
        || lower.contains("kill -0")
        || segments.iter().any(|segment| tail_follows(segment))
        || segments.iter().any(|segment| {
            let mut words = segment.split_whitespace();
            let mut program = words.next().unwrap_or("");
            while is_env_assignment(program) {
                program = words.next().unwrap_or("");
            }
            program == "ls" && words.any(|word| word.contains("runs"))
        })
}

fn shell_status(command: &str, exit_code: i32, stderr: &str) -> ShellStatus {
    match exit_code {
        0 => ShellStatus::Ok,
        141 => ShellStatus::SigPipe,
        1 if stderr.is_empty()
            && (reduction::search_only(command) || reduction::search_pipeline_only(command)) =>
        {
            ShellStatus::NoMatch
        }
        _ => ShellStatus::Failed,
    }
}

const TEST_MARKERS: &[&str] = &[
    "pytest",
    "cargo test",
    "go test",
    "npm test",
    "pnpm test",
    "yarn test",
    "bun test",
    "make test",
    "ansible-test",
];

fn test_command(command: &str) -> bool {
    TEST_MARKERS
        .iter()
        .any(|phrase| command_contains(command, phrase))
}

/// True when the shell command appears to read a file's contents directly.
/// Commands outside the simple parser keep a hint that they create no receipt.
fn file_read_command(command: &str) -> bool {
    command.split([';', '&', '|']).any(|segment| {
        let mut words = segment.split_whitespace();
        let Some(program) = words.next() else {
            return false;
        };
        if !matches!(program, "cat" | "sed" | "head" | "tail") {
            return false;
        }
        if program == "sed" && segment.contains("-i") {
            return false;
        }
        words.any(|word| {
            !word.starts_with('-')
                && !word.starts_with('\'')
                && !word.starts_with('"')
                && !word.chars().all(|character| character.is_ascii_digit())
        })
    })
}

struct ShellRead {
    path: String,
    offset: usize,
    limit: usize,
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .or_else(|| {
            value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
        })
        .unwrap_or(value)
}

/// `sed` writes files with `-i`, clustered short forms such as `-ni`, or the
/// long `--in-place` form. None of them may be treated as a read.
fn sed_writes_in_place(token: &str) -> bool {
    token == "--in-place"
        || token.starts_with("--in-place=")
        || (token.starts_with('-') && !token.starts_with("--") && token[1..].contains('i'))
}

fn sed_range(value: &str) -> Option<(usize, usize)> {
    let value = value.strip_suffix('p').unwrap_or(value);
    let Some((start, end)) = value.split_once(',') else {
        let line = value.parse::<usize>().ok()?;
        return (line > 0).then_some((line, line));
    };
    if end == "$" {
        return None;
    }
    let start = start.parse::<usize>().ok()?;
    let end = end.parse::<usize>().ok()?;
    (start > 0 && end >= start).then_some((start, end))
}

fn join_shell_path(prefix: &str, path: &str) -> String {
    if path.starts_with('/') || prefix.is_empty() {
        path.to_owned()
    } else {
        format!("{prefix}/{path}")
    }
}

/// Detect a command that only reads file contents through `cat` or `sed -n`.
/// Such commands are better served by the `read` tool, which creates a receipt.
/// Track the directory that a `cd` segment selects.
fn change_prefix(prefix: &mut String, target: &str) {
    if target.is_empty() || target == "." {
        prefix.clear();
    } else if target.starts_with('/') || prefix.is_empty() {
        *prefix = target.to_owned();
    } else {
        *prefix = format!("{prefix}/{target}");
    }
}

fn cat_read(tokens: &[&str], prefix: &str) -> Option<ShellRead> {
    let paths = tokens[1..]
        .iter()
        .filter(|token| !token.starts_with('-'))
        .map(|token| unquote(token))
        .collect::<Vec<_>>();
    if paths.len() != 1 || paths[0].is_empty() || paths[0] == "-" {
        return None;
    }
    Some(ShellRead {
        path: join_shell_path(prefix, paths[0]),
        offset: 1,
        limit: 2000,
    })
}

/// A `sed -n 'A,Bp' FILE` segment as a bounded read.
fn sed_read(tokens: &[&str], prefix: &str) -> Option<ShellRead> {
    if tokens.iter().any(|token| sed_writes_in_place(token))
        || !tokens.iter().any(|token| token.starts_with("-n"))
    {
        return None;
    }
    let mut range = None;
    let mut paths = Vec::new();
    for token in &tokens[1..] {
        let token = unquote(token);
        if token.starts_with('-') {
            continue;
        }
        match sed_range(token).filter(|_| range.is_none()) {
            Some(parsed) => range = Some(parsed),
            None => paths.push(token),
        }
    }
    let (start, end) = range?;
    if paths.len() != 1 || paths[0].is_empty() {
        return None;
    }
    Some(ShellRead {
        path: join_shell_path(prefix, paths[0]),
        offset: start,
        limit: end.saturating_sub(start).saturating_add(1).min(2000),
    })
}

fn simple_shell_reads(command: &str) -> Option<Vec<ShellRead>> {
    if command.is_empty() || command.contains(['|', '>', '<', '`', '\n']) || command.contains("$(")
    {
        return None;
    }
    let mut reads = Vec::new();
    let mut prefix = String::new();
    for segment in command.split("&&").flat_map(|part| part.split(';')) {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        let tokens = segment.split_whitespace().collect::<Vec<_>>();
        let program = unquote(tokens.first()?);
        match program {
            "cd" => change_prefix(
                &mut prefix,
                tokens.get(1).map_or("", |token| unquote(token)),
            ),
            "echo" => {}
            "cat" => reads.push(cat_read(&tokens, &prefix)?),
            "sed" => reads.push(sed_read(&tokens, &prefix)?),
            _ => return None,
        }
    }
    (!reads.is_empty()).then_some(reads)
}

async fn read_batch(
    environment: &dyn ExecutionEnvironment,
    requests: Vec<spore_policy::ReadBatchRequest>,
    cancel: &CancellationToken,
) -> Result<Vec<spore_policy::ReadBatchEntry>, ExecutionError> {
    let output = environment
        .execute(Operation::ReadBatch { requests }, cancel.clone())
        .await?;
    if output.exit_code != 0 {
        return Err(ExecutionError::Failed(format!(
            "batch read exited with code {}",
            output.exit_code
        )));
    }
    serde_json::from_str(&output.stdout)
        .map_err(|error| ExecutionError::Failed(format!("invalid batch read result: {error}")))
}

async fn readable_shell_paths(
    environment: &dyn ExecutionEnvironment,
    reads: &[ShellRead],
    cancel: &CancellationToken,
) -> bool {
    let requests = reads
        .iter()
        .map(|read| spore_policy::ReadBatchRequest::text(read.path.clone(), 1, 1))
        .collect();
    let Ok(entries) = read_batch(environment, requests, cancel).await else {
        return false;
    };
    entries.len() == reads.len() && entries.iter().all(|entry| entry.error.is_none())
}

fn shell_read_notice(reads: &[ShellRead]) -> String {
    let mut message = String::from(
        "shell read output was truncated, so no edit receipts were recorded. Complete simple shell reads can record receipts, but this output cannot authorize edits. Call the `read` tool with each JSON argument object below; preserve offset and limit to read the requested ranges rather than the start of the file:\n",
    );
    for read in reads {
        let arguments = json!({"path": read.path, "offset": read.offset, "limit": read.limit});
        message.push_str(&format!("  {arguments}\n"));
    }
    message
}

/// Key used for receipt bookkeeping. The same workspace file must share a key
/// whether the caller names it relatively or by its absolute workspace path.
fn receipt_key(environment: &dyn ExecutionEnvironment, path: &str) -> String {
    let Some(workspace) = environment.workspace() else {
        return path.to_owned();
    };
    let path = std::path::Path::new(path);
    if !path.is_absolute() {
        return path.to_string_lossy().into_owned();
    }
    match path.strip_prefix(workspace) {
        Ok(relative) => relative.to_string_lossy().into_owned(),
        Err(_) => path.to_string_lossy().into_owned(),
    }
}

/// Re-read each displayed range to obtain the authoritative version and the
/// range actually returned (which is clamped at end of file). A failure only
/// skips the receipt; the shell command itself already succeeded.
async fn record_shell_read_receipts(
    environment: &dyn ExecutionEnvironment,
    receipts: &Receipts,
    reads: &[ShellRead],
    cancel: &CancellationToken,
) -> Vec<String> {
    let mut notes = Vec::new();
    let requests = reads
        .iter()
        .map(|read| {
            spore_policy::ReadBatchRequest::text(read.path.clone(), read.offset, read.limit)
        })
        .collect();
    let Ok(entries) = read_batch(environment, requests, cancel).await else {
        return notes;
    };
    for (read, entry) in reads.iter().zip(entries) {
        if entry.error.is_some() {
            continue;
        }
        let (Some(version), Some(start), Some(end)) = (entry.version, entry.start, entry.end)
        else {
            continue;
        };
        let Some(receipt) =
            parse_read_receipt(&format!("Version: {version}\nRead-Range: {start}-{end}\n"))
        else {
            continue;
        };
        let range = (receipt.start, receipt.end);
        let key = receipt_key(environment, &read.path);
        let Ok(mut book) = receipts.lock() else {
            continue;
        };
        let event = book.begin_read(&key);
        book.record_read(&key, receipt, event);
        notes.push(format!(
            "note: recorded edit receipt for {:?} Read-Range: {}-{}\n",
            read.path, range.0, range.1
        ));
    }
    notes
}

/// First line that looks like the cause of a failure, else the last non-empty
/// line. The error preview shows it above the bounded output, so a truncated or
/// filtered result still names what failed.
fn failure_evidence(stdout: &str, stderr: &str) -> Option<String> {
    const MARKERS: [&str; 5] = ["error", "failed", "panic", "fatal", "denied"];
    fn marker(text: &str) -> Option<String> {
        text.lines()
            .map(str::trim)
            .find(|line| {
                !line.is_empty()
                    && MARKERS
                        .iter()
                        .any(|marker| line.to_ascii_lowercase().contains(marker))
            })
            .map(str::to_owned)
    }
    fn last(text: &str) -> Option<String> {
        text.lines()
            .map(str::trim)
            .rev()
            .find(|line| !line.is_empty())
            .map(str::to_owned)
    }
    let line = marker(stderr)
        .or_else(|| marker(stdout))
        .or_else(|| last(stderr))
        .or_else(|| last(stdout))?;
    Some(if line.chars().count() > 160 {
        let mut line = line.chars().take(159).collect::<String>();
        line.push('…');
        line
    } else {
        line
    })
}

/// A `|` that is not part of `||`.
fn has_pipeline(command: &str) -> bool {
    command.split("||").any(|part| part.contains('|'))
}

fn push_shell_status(
    rendered: &mut String,
    command: &str,
    status: ShellStatus,
    exit_code: i32,
    stdout: &str,
    stderr: &str,
) {
    writeln!(rendered, "status: {}", status.label()).expect("writing to a String cannot fail");
    match status {
        ShellStatus::NoMatch => {
            rendered.push_str("note: no matches; exit status 1 is a normal search result\n")
        }
        ShellStatus::SigPipe => {
            rendered.push_str("note: a pipeline reader exited early; output may be truncated\n")
        }
        ShellStatus::Failed => {
            if let Some(evidence) = failure_evidence(stdout, stderr) {
                writeln!(rendered, "failure: exit {exit_code} · {evidence}")
                    .expect("writing to a String cannot fail");
            }
            if has_pipeline(command) {
                rendered.push_str(
                    "note: a pipeline determines this status; with pipefail, the rightmost failing stage decides\n",
                );
            } else if command.contains(';') || command.contains("&&") || command.contains("||") {
                rendered.push_str(
                    "note: a compound shell's final or short-circuited command determined this status\n",
                );
            }
        }
        ShellStatus::Ok => {}
    }
}

#[derive(Clone)]
struct Receipt {
    version: String,
    start: usize,
    end: usize,
}

/// Maximum distinct read ranges retained for one file version.
const MAX_RECEIPTS_PER_PATH: usize = 16;

#[derive(Default)]
struct ReceiptBook {
    /// Pi views must not turn omitted output into an implicit read grant.
    explicit_edits_only: bool,
    receipts: BTreeMap<String, Vec<Receipt>>,
    events: BTreeMap<String, u64>,
    next_event: u64,
}

impl ReceiptBook {
    /// Reads of one file may overlap, so they share the current generation and
    /// append distinct ranges instead of replacing each other.
    fn begin_read(&mut self, path: &str) -> u64 {
        *self.events.entry(path.to_owned()).or_insert(0)
    }

    /// A write or edit starts a new generation and consumes every range for
    /// the path. On a no-change failure the ranges can be restored.
    fn begin_mutation(&mut self, path: &str) -> (Vec<Receipt>, u64) {
        self.next_event = self.next_event.wrapping_add(1);
        let event = self.next_event;
        self.events.insert(path.to_owned(), event);
        (self.receipts.remove(path).unwrap_or_default(), event)
    }

    fn record_read(&mut self, path: &str, receipt: Receipt, event: u64) {
        // A newer write or edit started for this path; drop the stale read.
        if self.events.get(path).copied().unwrap_or(0) != event {
            return;
        }
        if !self.receipts.contains_key(path) && self.receipts.len() >= 128 {
            self.receipts.clear();
            self.events.clear();
            self.events.insert(path.to_owned(), event);
        }
        let entry = self.receipts.entry(path.to_owned()).or_default();
        if entry
            .first()
            .is_some_and(|existing| existing.version != receipt.version)
        {
            entry.clear();
        }
        entry.push(receipt);
        entry.sort_by_key(|receipt| receipt.start);
        let mut merged: Vec<Receipt> = Vec::with_capacity(entry.len());
        for receipt in entry.drain(..) {
            if let Some(existing) = merged.last_mut()
                && receipt.start <= existing.end.saturating_add(1)
                && existing.start <= receipt.end.saturating_add(1)
            {
                existing.start = existing.start.min(receipt.start);
                existing.end = existing.end.max(receipt.end);
            } else {
                merged.push(receipt);
            }
        }
        if merged.len() > MAX_RECEIPTS_PER_PATH {
            merged.drain(..merged.len() - MAX_RECEIPTS_PER_PATH);
        }
        *entry = merged;
    }

    fn restore(&mut self, path: &str, receipts: &[Receipt], event: u64) {
        // Only restore if no newer activity for the path replaced the ranges.
        if self.events.get(path).copied() != Some(event) || self.receipts.contains_key(path) {
            return;
        }
        if self.receipts.len() >= 128 {
            self.receipts.clear();
            self.events.clear();
            self.events.insert(path.to_owned(), event);
        }
        self.receipts.insert(path.to_owned(), receipts.to_vec());
    }

    fn clear(&mut self) {
        self.receipts.clear();
        self.events.clear();
        self.next_event = 0;
    }
}

type Receipts = Arc<Mutex<ReceiptBook>>;

fn parse_read_receipt(stdout: &str) -> Option<Receipt> {
    let mut lines = stdout.lines();
    let version = lines.next()?.strip_prefix("Version: ")?;
    let (start, end) = lines
        .next()?
        .strip_prefix("Read-Range: ")?
        .split_once('-')?;
    let start = start.parse::<usize>().ok()?;
    let end = end.parse::<usize>().ok()?;
    let empty = start == 1 && end == 0;
    if version.len() != 64
        || !version.bytes().all(|byte| byte.is_ascii_hexdigit())
        || start == 0
        || !(end >= start || empty)
    {
        return None;
    }
    Some(Receipt {
        version: version.into(),
        start,
        end,
    })
}

fn missing_receipt_error(path: &str, reason: &str) -> ExecutionError {
    ExecutionError::Denied(format!(
        "read receipt missing for {path:?}: {reason}. Use the `read` tool for {path:?} with an offset and limit whose returned Read-Range covers every line of old_text, then retry. The required read range must include the entire edit (a verified empty file reports Read-Range: 1-0 and requires empty old_text)."
    ))
}

async fn internal_read_receipt(
    environment: &dyn ExecutionEnvironment,
    path: &str,
    cancel: CancellationToken,
) -> Result<Receipt, ExecutionError> {
    let output = match environment
        .execute(
            Operation::Read {
                path: path.to_owned(),
                offset: 1,
                limit: 2000,
            },
            cancel,
        )
        .await
    {
        Ok(output) => output,
        Err(ExecutionError::Cancelled) => return Err(ExecutionError::Cancelled),
        Err(error) => {
            return Err(missing_receipt_error(
                path,
                &format!("automatic read failed: {error}"),
            ));
        }
    };
    if output.exit_code != 0 {
        return Err(missing_receipt_error(
            path,
            &format!("automatic read exited with code {}", output.exit_code),
        ));
    }
    if output.stdout.starts_with("Document-Format: ") {
        return Err(ExecutionError::Denied("extracted documents do not authorize verified edits; use an explicitly authorized whole-file write".into()));
    }
    let receipt = parse_read_receipt(&output.stdout).ok_or_else(|| {
        missing_receipt_error(
            path,
            "automatic read returned invalid Version/Read-Range headers",
        )
    })?;
    if output.truncated {
        let next = receipt.end.saturating_add(1);
        return Err(missing_receipt_error(
            path,
            &format!(
                "automatic read was truncated at Read-Range: {}-{}; a truncated automatic read cannot authorize an edit. Read the exact old_text range with `read`, or continue from offset {} with limit 2000 and repeat until the returned range covers old_text, then retry the edit",
                receipt.start, receipt.end, next
            ),
        ));
    }
    Ok(receipt)
}

fn restore_edit_receipt(
    receipts: &Receipts,
    path: &str,
    receipt: &[Receipt],
    explicit: bool,
    event: u64,
) {
    // Only ranges consumed from the book may return to it. An automatic read
    // exists solely for the current edit and must not become reusable.
    if !explicit || receipt.is_empty() {
        return;
    }
    if let Ok(mut book) = receipts.lock() {
        book.restore(path, receipt, event);
    }
}

fn edit_failure(path: &str, receipts: &[Receipt], error: ExecutionError) -> ExecutionError {
    let (message, failed) = match &error {
        ExecutionError::Denied(message) => (message.as_str(), false),
        ExecutionError::Failed(message) => (message.as_str(), true),
        _ => return error,
    };
    let core = message
        .strip_prefix("execution denied: ")
        .or_else(|| message.strip_prefix("execution failed: "))
        .unwrap_or(message);
    let range = if receipts.is_empty() {
        "the last read range".to_owned()
    } else if receipts.len() == 1 {
        format!("Read-Range: {}-{}", receipts[0].start, receipts[0].end)
    } else {
        format!(
            "Read-Ranges: {}",
            receipts
                .iter()
                .map(|receipt| format!("{}-{}", receipt.start, receipt.end))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    // The policy adds a nearest-text hint after a newline. Keep it intact.
    let (core, hint) = match core.strip_prefix("edit text was not found\n") {
        Some(hint) => ("edit text was not found", Some(hint)),
        None => (core, None),
    };
    let detail = match core {
        "edit text was not found" => {
            let base = format!(
                "edit text was not found in {path:?}: the file version is unchanged, but old_text did not match the last read range ({range}). Retry with old_text inside one of those ranges or read {path:?} again."
            );
            match hint {
                Some(hint) => format!("{base}\n{hint}"),
                None => base,
            }
        }
        "edit match must occur exactly once" => format!(
            "edit match must occur exactly once in {path:?} within {range}; add surrounding context or read {path:?} again."
        ),
        "edit is outside the last authorized read range" => format!(
            "edit is outside the last authorized read range in {path:?} ({range}); read the affected range of {path:?} again."
        ),
        "file version changed; reread before editing" => {
            format!("file version changed for {path:?}; read {path:?} again before editing.")
        }
        // Policy errors name the failing hunk and keep the actionable match
        // span and suggested read range, so pass them through intact.
        core if core.starts_with("edit ") => core.to_owned(),
        _ => return error,
    };
    if failed {
        ExecutionError::Failed(detail)
    } else {
        ExecutionError::Denied(detail)
    }
}

fn single_edit_pair(has_old_text: bool, has_new_text: bool) -> Result<(), ExecutionError> {
    let message = match (has_old_text, has_new_text) {
        (true, true) => return Ok(()),
        (true, false) => "edit is missing new_text; provide both old_text and new_text",
        (false, true) => "edit is missing old_text; provide both old_text and new_text",
        (false, false) => "edit requires either old_text and new_text, or a non-empty edits array",
    };
    Err(ExecutionError::Denied(message.into()))
}

fn validate_edit_entry(index: usize, edit: &Value) -> Result<(), ExecutionError> {
    let edit = edit.as_object().ok_or_else(|| {
        ExecutionError::Denied(format!(
            "edits[{index}] must be an object with old_text and new_text"
        ))
    })?;
    if let Some(key) = edit
        .keys()
        .find(|key| !["old_text", "new_text"].contains(&key.as_str()))
    {
        return Err(ExecutionError::Denied(format!(
            "edits[{index}] has unexpected field {key:?}; only old_text and new_text are allowed"
        )));
    }
    for field in ["old_text", "new_text"] {
        if !edit.get(field).is_some_and(Value::is_string) {
            return Err(ExecutionError::Denied(format!(
                "edits[{index}] is missing string field {field}"
            )));
        }
    }
    Ok(())
}

fn validate_edit_arguments(map: &serde_json::Map<String, Value>) -> Result<bool, ExecutionError> {
    if let Some(key) = map
        .keys()
        .find(|key| !["path", "old_text", "new_text", "edits"].contains(&key.as_str()))
    {
        return Err(ExecutionError::Denied(format!(
            "unexpected edit field {key:?}; use \"path\" with old_text/new_text or edits[], or a script for several files"
        )));
    }
    let has_old_text = map.contains_key("old_text");
    let has_new_text = map.contains_key("new_text");
    if !map.contains_key("edits") {
        return single_edit_pair(has_old_text, has_new_text).map(|()| false);
    }
    if has_old_text || has_new_text {
        return Err(ExecutionError::Denied(
            "edit accepts either old_text/new_text or edits[], not both".into(),
        ));
    }
    let edits = map.get("edits").and_then(Value::as_array).ok_or_else(|| {
        ExecutionError::Denied("edits must be an array of {old_text,new_text} objects".into())
    })?;
    if edits.is_empty() {
        return Err(ExecutionError::Denied("edits must not be empty".into()));
    }
    for (index, edit) in edits.iter().enumerate() {
        validate_edit_entry(index, edit)?;
    }
    Ok(true)
}

/// Fill the optional arguments of each built-in tool.
fn apply_defaults(name: &str, map: &mut serde_json::Map<String, Value>) {
    match name {
        "read" => {
            map.entry("offset").or_insert(json!(1));
            map.entry("limit")
                .or_insert(json!(interface::READ_LINE_CAP));
        }
        "ast_search" => {
            map.entry("limit").or_insert(json!(100));
        }
        "search" => {
            map.entry("kind").or_insert(json!("text"));
            map.entry("limit").or_insert(json!(100));
            map.entry("include").or_insert(json!([]));
            map.entry("exclude").or_insert(json!([]));
            map.entry("regex").or_insert(json!(false));
            map.entry("case_insensitive").or_insert(json!(false));
            map.entry("context").or_insert(json!(0));
            map.entry("files_only").or_insert(json!(false));
        }
        _ => {}
    }
}

/// Remove the `reduce_output` flag. It defaults to on and must be boolean.
fn take_reduce_output(map: &mut serde_json::Map<String, Value>) -> Result<bool, ExecutionError> {
    match map.remove("reduce_output") {
        Some(Value::Bool(value)) => Ok(value),
        None => Ok(true),
        _ => Err(ExecutionError::Denied(
            "reduce_output must be boolean".into(),
        )),
    }
}

fn optional_text<'a>(
    map: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, ExecutionError> {
    match map.get(key) {
        Some(Value::String(text)) => Ok(Some(text.as_str())),
        Some(_) => Err(ExecutionError::Denied(format!(
            "inspect argument \"{key}\" must be a string"
        ))),
        None => Ok(None),
    }
}

/// Validate the `inspect` arguments and build the host inspection.
fn parse_inspection(arguments: &Value) -> Result<(&str, Inspection), ExecutionError> {
    let map = arguments.as_object().ok_or_else(|| {
        ExecutionError::Denied(
            "inspect arguments must be an object with an \"operation\" field".into(),
        )
    })?;
    if let Some(field) = map
        .keys()
        .find(|key| !["operation", "path", "unit"].contains(&key.as_str()))
    {
        return Err(ExecutionError::Denied(format!(
            "inspect does not accept argument {field:?}; expected only \"operation\", optional \"path\" for list_dir, and optional \"unit\" for systemctl_status"
        )));
    }
    let expected = inspect_operation_list();
    let name = match map.get("operation") {
        Some(Value::String(name)) => name.as_str(),
        Some(_) => {
            return Err(ExecutionError::Denied(format!(
                "inspect argument \"operation\" must be a string; expected one of: {expected}"
            )));
        }
        None => {
            return Err(ExecutionError::Denied(format!(
                "inspect is missing required argument \"operation\"; expected one of: {expected}"
            )));
        }
    };
    let path = optional_text(map, "path")?;
    let unit = optional_text(map, "unit")?;
    if !INSPECT_OPERATIONS.contains(&name) {
        return Err(ExecutionError::Denied(format!(
            "inspect operation {name:?} is not supported; expected one of: {expected}"
        )));
    }
    if name != "list_dir" && path.is_some() {
        return Err(ExecutionError::Denied(format!(
            "inspect operation {name:?} does not accept \"path\"; only list_dir accepts \"path\""
        )));
    }
    if name != "systemctl_status" && unit.is_some() {
        return Err(ExecutionError::Denied(format!(
            "inspect operation {name:?} does not accept \"unit\"; only systemctl_status accepts \"unit\""
        )));
    }
    let command = match name {
        "uname" => Inspection::Uname,
        "whoami" => Inspection::WhoAmI,
        "id" => Inspection::Id,
        "os_release" => Inspection::OsRelease,
        "disk_usage" => Inspection::DiskUsage,
        "memory" => Inspection::Memory,
        "uptime" => Inspection::Uptime,
        "processes" => Inspection::Processes,
        "list_dir" => {
            let path = path.ok_or_else(|| {
                ExecutionError::Denied(format!(
                    "inspect operation \"list_dir\" requires argument \"path\"; expected an absolute path under one of: {}",
                    spore_policy::inspection::LIST_DIR_ROOTS.join(", ")
                ))
            })?;
            spore_policy::inspection::validate_list_dir_path(path).map_err(|reason| {
                ExecutionError::Denied(format!(
                    "inspect argument \"path\" is not allowed for list_dir: {reason}"
                ))
            })?;
            Inspection::ListDir {
                path: path.to_owned(),
            }
        }
        "systemctl_status" => {
            let unit = unit.ok_or_else(|| {
                ExecutionError::Denied(
                    "inspect operation \"systemctl_status\" requires argument \"unit\"; expected a unit name such as \"nginx.service\""
                        .into(),
                )
            })?;
            spore_policy::inspection::validate_systemctl_unit(unit).map_err(|reason| {
                ExecutionError::Denied(format!(
                    "inspect argument \"unit\" is not allowed for systemctl_status: {reason}"
                ))
            })?;
            Inspection::SystemctlStatus {
                unit: unit.to_owned(),
            }
        }
        _ => {
            return Err(ExecutionError::Denied(format!(
                "inspect operation {name:?} is not supported; expected one of: {expected}"
            )));
        }
    };
    Ok((name, command))
}

struct Builtin(&'static str, Receipts);

/// Remove field descriptions from a nested schema so a repeated entry costs
/// only its structure. The top-level fields keep the full text.
fn strip_descriptions(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("description");
            map.values_mut().for_each(strip_descriptions);
        }
        Value::Array(items) => items.iter_mut().for_each(strip_descriptions),
        _ => {}
    }
}

pub mod native;

pub fn builtins() -> Vec<Arc<dyn Tool>> {
    let receipts = Arc::new(Mutex::new(ReceiptBook::default()));
    ["read", "write", "edit", "bash", "search", "ast_search"]
        .into_iter()
        .map(|name| Arc::new(Builtin(name, receipts.clone())) as Arc<dyn Tool>)
        .collect()
}

#[async_trait]
impl Tool for Builtin {
    fn definition(&self) -> ToolDefinition {
        let (description, mut properties, required) = match self.0 {
            "read" => (
                "Read UTF-8, PDF/DOCX/spreadsheets or directories; offset/limit paginate; files[] up to 16. UTF-8 reads issue versioned edit receipts.",
                json!({
                    "path":{"type":"string"},
                    "offset":{"type":"integer","minimum":1},
                    "limit":{"type":"integer","minimum":1,"default":interface::READ_LINE_CAP},
                    "files":{
                        "type":"array","minItems":1,"maxItems":interface::MAX_READ_FILES,
                        "items":{
                            "type":"object",
                            "properties":{
                                "path":{"type":"string"},
                                "offset":{"type":"integer","minimum":1},
                                "limit":{"type":"integer","minimum":1}
                            },
                            "required":["path"]
                        }
                    }
                }),
                vec![],
            ),
            "ast_search" => (
                "Read-only parser-backed AST pattern search through host-installed ast-grep. Optional: enable in trusted tool configuration. Never loads project parser configuration. Ranges are zero-based.",
                json!({"path":{"type":"string"},"pattern":{"type":"string","maxLength":4096},"language":{"type":"string","enum":["rust","python","javascript","typescript","go","json"]},"limit":{"type":"integer","minimum":1,"maximum":200}}),
                vec!["path", "pattern", "language"],
            ),
            "search" => (
                "Search: query/queries[] (16), files/text/declarations, globs, regex, case, context, files_only; reports outcome.",
                json!({"path":{"type":"string"},"query":{"type":"string","maxLength":1024},"queries":{"type":"array","minItems":1,"maxItems":16,"items":{"type":"string","maxLength":1024}},"kind":{"type":"string","enum":["files","text","declarations"]},"limit":{"type":"integer","minimum":1},"include":{"type":"array","maxItems":64,"items":{"type":"string"}},"exclude":{"type":"array","maxItems":64,"items":{"type":"string"}},"regex":{"type":"boolean"},"case_insensitive":{"type":"boolean"},"context":{"type":"integer","minimum":0,"maximum":20},"files_only":{"type":"boolean"}}),
                vec!["path"],
            ),
            "write" => (
                "Create/replace UTF-8; parent must exist.",
                json!({"path":{"type":"string"},"content":{"type":"string"}}),
                vec!["path", "content"],
            ),
            "edit" => (
                "Exact edits: path + edits[{oldText,newText}], or files[] (16 files/64 hunks maximum). Read complete matches first: exact version, unique matches, no overlaps. Attempts consume read ranges. Displayed changed lines authorize follow-up edits. Batch preflight precedes ordered, not atomic, writes.",
                json!({
                    "path":{"type":"string"},
                    "edits":{"type":"array","minItems":1,"items":{
                        "type":"object",
                        "properties":{
                            "oldText":{"type":"string","description":"Exact unique text. Empty only with Read-Range: 1-0."},
                            "newText":{"type":"string"}
                        },
                        "required":["oldText","newText"]
                    }}
                }),
                vec![],
            ),
            _ => (
                "Run commands (300000 ms default). timeout seconds OR timeout_ms. Long work: jobs. Background children die on return. Foreground output has a private raw capture; read it, not log wrappers.",
                json!({"command":{"type":"string"},"timeout":{"type":"integer","minimum":1,"maximum":MAX_SHELL_TIMEOUT_MS / 1000},"timeout_ms":{"type":"integer","minimum":1,"maximum":MAX_SHELL_TIMEOUT_MS,"default":DEFAULT_SHELL_TIMEOUT_MS},"reduce_output":{"type":"boolean","default":true,"description":"False keeps raw output."}}),
                vec!["command"],
            ),
        };
        if self.0 == "edit" {
            let mut nested = properties.clone();
            strip_descriptions(&mut nested);
            let entry = json!({"type":"object","properties":nested,"required":["path"]});
            properties["files"] = json!({"type":"array","minItems":1,"maxItems":16,"items":entry});
        }
        if self.0 == "read" {
            let mut schema = json!({"type":"object","properties":properties});
            schema["anyOf"] = json!([
                {"required":["path"]},
                {"required":["files"]}
            ]);
            return ToolDefinition {
                name: self.0.into(),
                description: description.into(),
                parameters: schema,
            };
        }
        ToolDefinition {
            name: self.0.into(),
            description: description.into(),
            parameters: if required.is_empty() {
                json!({"type":"object","properties":properties})
            } else {
                json!({"type":"object","properties":properties,"required":required})
            },
        }
    }
    fn reset_session(&self) {
        if let Ok(mut receipts) = self.1.lock() {
            receipts.clear();
        }
    }
    fn read_only(&self) -> bool {
        matches!(self.0, "read" | "search" | "ast_search")
    }
    fn parallel_safe(&self) -> bool {
        // Receipt updates are mutex-guarded, and search only reads through the
        // bounded content cache. AST search shells out, so it remains a barrier.
        matches!(self.0, "read" | "search")
    }
    fn early_start(&self) -> bool {
        // Search has no edit receipt or other observable session side effect.
        self.0 == "search"
    }
    fn prompt_snippet(&self) -> Option<&'static str> {
        Some(match self.0 {
            "read" => {
                "Read text, documents, or directories; only UTF-8 source reads issue edit receipts."
            }
            "write" => "Create or fully replace a UTF-8 file.",
            "edit" => {
                "Edit path + edits[{oldText,newText}] or files[] for a preflighted batch. Attempts consume read ranges. Inspect changed lines; reread omitted/stale ranges. Empty oldText: Read-Range: 1-0."
            }
            "bash" => {
                "Run shell searches, builds, and tests; use jobs for long commands and read for file contents."
            }
            "search" => {
                "Prefer native search for files, text, regexes, or declarations. No rg dependency."
            }
            "ast_search" => "Parser-backed AST pattern search through installed ast-grep.",
            _ => return None,
        })
    }
    async fn execute(
        &self,
        arguments: Value,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        let arguments = interface::arguments(self.0, arguments)?;
        if self.0 == "edit" && arguments.get("files").is_some() {
            return self.execute_files(arguments, environment, cancel).await;
        }
        if self.0 == "read" && arguments.get("files").is_some() {
            return self
                .execute_read_files(arguments, environment, cancel)
                .await;
        }
        let mut map = arguments
            .as_object()
            .cloned()
            .ok_or_else(|| ExecutionError::Denied("tool arguments must be an object".into()))?;
        if map.contains_key("operation") {
            return Err(ExecutionError::Denied(
                "operation is not a tool argument".into(),
            ));
        }
        let path = map
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let receipt_path = receipt_key(environment, &path);
        let mut edit = EditState::default();
        let mut read_event = 0u64;
        if self.0 == "edit" {
            edit = self
                .begin_edit(&mut map, environment, &path, &receipt_path, &cancel)
                .await?;
        } else {
            read_event = self.begin_plain_receipt(&receipt_path)?;
        }
        apply_defaults(self.0, &mut map);
        let (reduction, shell_command) = self.shell_request(&mut map)?;
        let operation = match self.parse_operation(map, &edit) {
            Ok(operation) => operation,
            Err(error) => {
                edit.restore(&self.1, &receipt_path);
                return Err(error);
            }
        };
        if let Operation::Shell {
            ref command,
            timeout_ms,
        } = operation
        {
            validate_shell_request(command, timeout_ms)?;
        }
        // Shell reads of files the `read` tool can access either become edit
        // receipts when the output is complete, or are redirected to `read`
        // when it is truncated. Probing does not replace execution: a successful
        // command stays successful even when its output cannot issue receipts.
        let shell_reads = probe_shell_reads(&operation, environment, &cancel).await;
        let operation = classify_inspection(operation);
        let mut output = match environment.execute(operation, cancel.clone()).await {
            Ok(output) => output,
            Err(error) => {
                edit.restore(&self.1, &receipt_path);
                let error = if self.0 == "read" {
                    capture_unavailable_error(&path, error)
                } else {
                    error
                };
                return Err(self.failure_error(&path, &edit, error));
            }
        };
        if output.exit_code == 0 {
            self.record_success(&receipt_path, &edit, (&output.stdout, read_event))?;
        }
        let mut capture_warning = None;
        let capture = if shell_command.is_some() {
            match reduction::capture_and_reduce(
                reduction,
                &mut output,
                environment.capture_directory(),
            ) {
                Ok(capture) => Some(capture),
                Err(error) => {
                    capture_warning = Some(format!(
                        "Private raw capture unavailable; output was not changed: {error}"
                    ));
                    None
                }
            }
        } else {
            None
        };
        let capture_presentation = match (&capture, capture_warning.as_deref()) {
            (Some(capture), _) => Some(CapturePresentation::Captured(capture)),
            (None, Some(warning)) => Some(CapturePresentation::Unavailable(warning)),
            (None, None) => None,
        };
        let rendered = self
            .render_result(
                &output,
                shell_command.as_deref(),
                shell_reads.as_deref(),
                capture_presentation,
                environment,
                &cancel,
            )
            .await?;
        if rendered.failed {
            edit.restore(&self.1, &receipt_path);
            return Err(ExecutionError::Failed(rendered.text));
        }
        if matches!(self.0, "search" | "ast_search") {
            return Ok(output.stdout);
        }
        Ok(rendered.text)
    }
}

/// A missing foreground capture has an explicit recovery limitation. Other
/// file errors keep their original cause, and no command is replayed.
fn capture_unavailable_error(path: &str, error: ExecutionError) -> ExecutionError {
    let capture = path
        .split(['/', '\\'])
        .any(|part| part.starts_with("spore-reduced-") || part.starts_with("spore-output-"));
    if capture
        && matches!(&error, ExecutionError::Io(io) if io.kind() == std::io::ErrorKind::NotFound)
    {
        return ExecutionError::Failed(format!(
            "Private raw capture is unavailable or expired: {path}. The command was not rerun."
        ));
    }
    error
}

impl Builtin {
    async fn execute_read_files(
        &self,
        arguments: Value,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        struct Request {
            path: String,
            offset: usize,
            limit: usize,
            key: String,
        }
        enum Outcome {
            Error { message: String, denied: bool },
            Document { text: String, truncated: bool },
            Directory { text: String, truncated: bool },
            Text {
                version: String,
                start: usize,
                end: usize,
                rows: Vec<String>,
                truncated: bool,
            },
            Raw { text: String, truncated: bool },
        }
        fn parse_text(stdout: &str) -> Option<(String, usize, usize, Vec<String>)> {
            let mut lines = stdout.split_inclusive('\n');
            let version = lines
                .next()?
                .strip_prefix("Version: ")?
                .trim_end_matches('\n');
            if version.len() != 64 || !version.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            let range = lines.next()?.strip_prefix("Read-Range: ")?.trim_end_matches('\n');
            let (start, end) = range.split_once('-')?;
            let start = start.parse::<usize>().ok()?;
            let end = end.parse::<usize>().ok()?;
            let rows = lines.map(str::to_owned).collect::<Vec<_>>();
            Some((version.to_owned(), start, end, rows))
        }
        fn row_number(line: &str) -> Option<usize> {
            line.split_once(": ")?.0.parse::<usize>().ok()
        }
        fn truncate_text(text: &str, limit: usize) -> (String, bool) {
            if text.len() <= limit {
                return (text.to_owned(), false);
            }
            let mut end = limit;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            if let Some(newline) = text[..end].rfind('\n') {
                end = newline + 1;
            }
            (text[..end].to_owned(), true)
        }
        fn display_path(path: &str) -> String {
            let escaped = path.escape_debug().to_string();
            if escaped.len() <= 240 {
                return escaped;
            }
            let mut end = 240;
            while end > 0 && !escaped.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}...", &escaped[..end])
        }
        fn bounded_message(message: &str) -> String {
            let trimmed = message.trim();
            if trimmed.len() <= 2048 {
                return trimmed.to_owned();
            }
            let mut end = 2048;
            while end > 0 && !trimmed.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}...", &trimmed[..end])
        }

        let files = arguments["files"]
            .as_array()
            .ok_or_else(|| ExecutionError::Denied("files must be an array".into()))?;
        let mut requests = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for entry in files {
            let entry = entry
                .as_object()
                .ok_or_else(|| ExecutionError::Denied("each files entry must be an object".into()))?;
            let path = entry["path"]
                .as_str()
                .ok_or_else(|| ExecutionError::Denied("read requires a string path".into()))?
                .to_owned();
            let offset = entry
                .get("offset")
                .and_then(Value::as_u64)
                .map_or(1usize, |value| value as usize);
            let limit = entry
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(interface::READ_LINE_CAP as usize, |value| value as usize);
            let key = receipt_key(environment, &path);
            if seen.insert((key.clone(), offset, limit)) {
                requests.push(Request {
                    path,
                    offset,
                    limit,
                    key,
                });
            }
        }
        let mut events = BTreeMap::new();
        {
            let mut book = self
                .1
                .lock()
                .map_err(|_| ExecutionError::Denied("read receipt lock failed".into()))?;
            for request in &requests {
                if !events.contains_key(&request.key) {
                    events.insert(request.key.clone(), book.begin_read(&request.key));
                }
            }
        }
        let mut outcomes = Vec::with_capacity(requests.len());
        for request in &requests {
            if cancel.is_cancelled() {
                return Err(ExecutionError::Cancelled);
            }
            let result = environment
                .execute(
                    Operation::Read {
                        path: request.path.clone(),
                        offset: request.offset,
                        limit: request.limit,
                    },
                    cancel.clone(),
                )
                .await;
            if cancel.is_cancelled() {
                return Err(ExecutionError::Cancelled);
            }
            outcomes.push(match result {
                Ok(output) if output.exit_code != 0 => Outcome::Error {
                    message: if !output.stderr.trim().is_empty() {
                        output.stderr
                    } else if !output.stdout.trim().is_empty() {
                        output.stdout
                    } else {
                        format!("read exited with code {}", output.exit_code)
                    },
                    denied: false,
                },
                Ok(output) => {
                    let stdout = output.stdout;
                    if stdout.starts_with("Document-Format: ") {
                        Outcome::Document {
                            text: stdout,
                            truncated: output.truncated,
                        }
                    } else if stdout.starts_with("Directory listing (") {
                        Outcome::Directory {
                            text: stdout,
                            truncated: output.truncated,
                        }
                    } else if let Some((version, start, end, rows)) = parse_text(&stdout) {
                        Outcome::Text {
                            version,
                            start,
                            end,
                            rows,
                            truncated: output.truncated,
                        }
                    } else {
                        Outcome::Raw {
                            text: stdout,
                            truncated: output.truncated,
                        }
                    }
                }
                Err(ExecutionError::Cancelled) => return Err(ExecutionError::Cancelled),
                Err(error) => {
                    let denied = matches!(error, ExecutionError::Denied(_));
                    Outcome::Error {
                        message: error.to_string(),
                        denied,
                    }
                }
            });
        }
        if cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        const LAYOUT_RESERVE: usize = 256;
        let budget = STRUCTURED_STDOUT_LIMIT.saturating_sub(LAYOUT_RESERVE);
        let labels: Vec<String> = requests
            .iter()
            .enumerate()
            .map(|(index, request)| {
                format!(
                    "=== [{}] {} ===\n",
                    index + 1,
                    display_path(&request.path)
                )
            })
            .collect();
        let estimates: Vec<usize> = outcomes
            .iter()
            .enumerate()
            .map(|(index, outcome)| {
                let label = labels[index].len();
                match outcome {
                    Outcome::Error { message, .. } => label + 220 + message.trim().len().min(2048),
                    Outcome::Document { text, .. } | Outcome::Directory { text, .. } => {
                        label + 240 + text.len()
                    }
                    Outcome::Text { rows, .. } => {
                        label + 240 + rows.iter().map(String::len).sum::<usize>()
                    }
                    Outcome::Raw { text, .. } => label + 160 + text.len(),
                }
            })
            .collect();
        let mut reserve_after = vec![0usize; estimates.len()];
        let mut reserve = 0usize;
        for index in (0..estimates.len()).rev() {
            reserve_after[index] = reserve;
            reserve = reserve.saturating_add(estimates[index].min(512));
        }
        let mut body = String::new();
        let mut pending = Vec::<(String, Receipt)>::new();
        let mut documents = Vec::new();
        let mut truncated_any = false;
        let mut errors = 0usize;
        for (index, ((request, outcome), label)) in requests
            .iter()
            .zip(outcomes)
            .zip(labels)
            .enumerate()
        {
            let remaining = budget.saturating_sub(body.len());
            if label.len() >= remaining {
                break;
            }
            let entry_remaining = remaining.saturating_sub(reserve_after[index]).max(label.len() + 1).min(remaining);
            match outcome {
                Outcome::Error { message, denied } => {
                    errors += 1;
                    let mut entry = label;
                    let message = bounded_message(&message);
                    entry.push_str("error: ");
                    entry.push_str(&message);
                    entry.push('\n');
                    if denied {
                        entry.push_str("denied: true\n");
                    }
                    if entry.len() > entry_remaining {
                        let (entry, _) = truncate_text(&entry, entry_remaining);
                        body.push_str(&entry);
                    } else {
                        body.push_str(&entry);
                    }
                }
                Outcome::Document { text, truncated } => {
                    let available = entry_remaining.saturating_sub(label.len() + 160);
                    let (content, cut) = truncate_text(&text, available);
                    let mut entry = label;
                    entry.push_str(&content);
                    if !content.is_empty() && !content.ends_with('\n') {
                        entry.push('\n');
                    }
                    if cut || truncated {
                        truncated_any = true;
                        entry.push_str("truncated: true\n");
                        entry.push_str(&format!("continue: offset={}, limit={}\n", request.offset, request.limit));
                    }
                    if entry.len() > remaining {
                        let (entry, _) = truncate_text(&entry, remaining);
                        body.push_str(&entry);
                    } else {
                        body.push_str(&entry);
                    }
                    documents.push(request.key.clone());
                }
                Outcome::Directory { text, truncated } => {
                    let available = entry_remaining.saturating_sub(label.len() + 160);
                    let (content, cut) = truncate_text(&text, available);
                    let mut entry = label;
                    entry.push_str(&content);
                    if !content.is_empty() && !content.ends_with('\n') {
                        entry.push('\n');
                    }
                    if cut || truncated {
                        truncated_any = true;
                        let next = content
                            .lines()
                            .filter_map(row_number)
                            .next_back()
                            .map_or(request.offset, |last| last + 1);
                        entry.push_str("truncated: true\n");
                        entry.push_str(&format!(
                            "continue: offset={next}, limit={}\n",
                            request.limit
                        ));
                    }
                    if entry.len() > remaining {
                        let (entry, _) = truncate_text(&entry, remaining);
                        body.push_str(&entry);
                    } else {
                        body.push_str(&entry);
                    }
                }
                Outcome::Raw { text, truncated } => {
                    let available = entry_remaining.saturating_sub(label.len() + 96);
                    let (content, cut) = truncate_text(&text, available);
                    let mut entry = label;
                    entry.push_str(&content);
                    if !content.is_empty() && !content.ends_with('\n') {
                        entry.push('\n');
                    }
                    if cut || truncated {
                        truncated_any = true;
                        entry.push_str("truncated: true\n");
                    }
                    if entry.len() > remaining {
                        let (entry, _) = truncate_text(&entry, remaining);
                        body.push_str(&entry);
                    } else {
                        body.push_str(&entry);
                    }
                }
                Outcome::Text {
                    version,
                    start,
                    end,
                    rows,
                    truncated,
                } => {
                    let prefix = format!("{label}Version: {version}\n");
                    let fixed = prefix.len() + 192;
                    let available = entry_remaining.saturating_sub(fixed + 48);
                    let mut kept = Vec::new();
                    let mut used = 0usize;
                    for row in &rows {
                        if used + row.len() > available {
                            break;
                        }
                        used += row.len();
                        kept.push(row);
                    }
                    let shared_cut = kept.len() < rows.len();
                    let visible_end = kept
                        .last()
                        .and_then(|row| row_number(row))
                        .unwrap_or(if kept.is_empty() { 0 } else { end });
                    let entry_truncated = truncated || shared_cut;
                    let mut entry = prefix;
                    entry.push_str(&format!("Read-Range: {start}-{visible_end}\n"));
                    for row in &kept {
                        entry.push_str(row);
                    }
                    if entry_truncated {
                        let next = if kept.is_empty() {
                            request.offset
                        } else {
                            visible_end.saturating_add(1)
                        };
                        entry.push_str(&format!(
                            "truncated: true\ncontinue: offset={next}, limit={}\n",
                            request.limit
                        ));
                    }
                    if entry.len() > remaining {
                        let (entry, _) = truncate_text(&entry, remaining);
                        truncated_any = true;
                        body.push_str(&entry);
                        continue;
                    }
                    if entry_truncated {
                        truncated_any = true;
                    }
                    let empty_receipt = rows.is_empty() && !truncated && start == 1 && end == 0;
                    if version.len() == 64 && (visible_end >= start || empty_receipt) {
                        pending.push((
                            request.key.clone(),
                            Receipt {
                                version,
                                start,
                                end: visible_end,
                            },
                        ));
                    }
                    body.push_str(&entry);
                }
            }
        }
        if !cancel.is_cancelled() {
            let mut book = self
                .1
                .lock()
                .map_err(|_| ExecutionError::Denied("read receipt lock failed".into()))?;
            for (key, receipt) in pending {
                if let Some(event) = events.get(&key) {
                    book.record_read(&key, receipt, *event);
                }
            }
            for key in documents {
                let _ = book.begin_mutation(&key);
            }
        }
        if cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        let mut output = String::from("exit_code: 0\n");
        if truncated_any {
            output.push_str("truncated: true\n");
        }
        if errors > 0 {
            output.push_str(&format!("errors: {errors}\n"));
        }
        output.push_str(&body);
        Ok(output)
    }

    async fn execute_files(
        &self,
        arguments: Value,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        let map = arguments.as_object().expect("files argument is an object");
        if map.len() != 1 {
            return Err(ExecutionError::Denied(
                "files cannot be combined with single-file arguments".into(),
            ));
        }
        let files = map["files"]
            .as_array()
            .filter(|files| !files.is_empty() && files.len() <= 16)
            .ok_or_else(|| {
                ExecutionError::Denied("files must contain between 1 and 16 entries".into())
            })?;
        let mut paths = std::collections::HashSet::new();
        let mut count = 0;
        // Validate the full public shape before consuming any receipts.
        for file in files {
            let file = file.as_object().ok_or_else(|| {
                ExecutionError::Denied("each files entry must be an object".into())
            })?;
            validate_edit_arguments(file)?;
            let path = file.get("path").and_then(Value::as_str).ok_or_else(|| {
                ExecutionError::Denied("each files entry requires string path".into())
            })?;
            if !paths.insert(receipt_key(environment, path)) {
                return Err(ExecutionError::Denied(
                    "files contains duplicate paths".into(),
                ));
            }
            count += file
                .get("edits")
                .and_then(Value::as_array)
                .map_or(1, Vec::len);
        }
        if count > 64 {
            return Err(ExecutionError::Denied("files exceeds 64 edit hunks".into()));
        }
        let mut states = Vec::<(String, EditState)>::new();
        let mut operations = Vec::new();
        for file in files {
            let mut file = file.as_object().expect("validated file").clone();
            let path = file["path"].as_str().expect("validated path").to_owned();
            let key = receipt_key(environment, &path);
            let prepared = self
                .begin_edit(&mut file, environment, &path, &key, &cancel)
                .await;
            let result = prepared.and_then(|state| {
                let operation = self.parse_operation(file, &state);
                states.push((key, state));
                operation
            });
            match result {
                Ok(operation) => operations.push(operation),
                Err(error) => {
                    for (key, state) in &states {
                        state.restore(&self.1, key);
                    }
                    return Err(error);
                }
            }
        }
        let output = match environment
            .execute(Operation::VerifiedEditFiles { files: operations }, cancel)
            .await
        {
            Ok(output) => output,
            Err(error @ (ExecutionError::Denied(_) | ExecutionError::Cancelled)) => {
                // A denied or preflight-cancelled batch wrote nothing, so the
                // previous receipts remain valid for a later retry.
                for (key, state) in &states {
                    state.restore(&self.1, key);
                }
                return Err(error);
            }
            Err(error) => {
                return Err(ExecutionError::Failed(format!(
                    "Batch interrupted: {error}. Application state is unknown. Reread all affected paths before retrying."
                )));
            }
        };
        // Use the index, not backend-translated paths, to identify receipt keys.
        if output.exit_code == 0
            && !output.truncated
            && output.stdout.len() <= STRUCTURED_STDOUT_LIMIT
        {
            for section in output.stdout.split("\nFile-Index: ").skip(1) {
                if let Some((index, body)) = section.split_once('\n')
                    && let Ok(index) = index.parse::<usize>()
                    && let Some((key, state)) = states.get(index)
                {
                    self.record_edit_preview(key, body, state.event, state.explicit);
                }
            }
        }
        let rendered = render_output(
            None,
            None,
            false,
            &[],
            &output,
            output.truncated || output.stdout.len() > STRUCTURED_STDOUT_LIMIT,
            None,
        );
        if output.exit_code != 0 {
            return Err(ExecutionError::Failed(rendered));
        }
        Ok(rendered)
    }

    /// Only complete numbered lines in the returned backend preview authorize
    /// another edit. A new event prevents a concurrent read from being replaced.
    pub(crate) fn record_edit_preview(&self, path: &str, stdout: &str, event: u64, carry: bool) {
        if stdout.len() > STRUCTURED_STDOUT_LIMIT {
            return;
        }
        let line_count = stdout.lines().count();
        let mut lines = stdout.lines();
        let mut version = None;
        let mut receipts = Vec::new();
        while let Some(line) = lines.next() {
            if let Some(value) = line.strip_prefix("Version: ") {
                if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    version = Some(value.to_owned());
                }
            } else if carry && let Some(range) = line.strip_prefix("Carried-Range: ") {
                if let Some((a, b)) = range.split_once('-')
                    && let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>())
                    && a > 0
                    && b >= a
                {
                    receipts.push((a, b));
                }
            } else if let Some(range) = line.strip_prefix("Changed-Range: ") {
                let Some((first, last)) = range.split_once('-') else {
                    continue;
                };
                let (Ok(start), Ok(end)) = (first.parse::<usize>(), last.parse::<usize>()) else {
                    continue;
                };
                if start == 0
                    || (end < start && (start, end) != (1, 0))
                    || end.saturating_sub(start) > line_count
                {
                    continue;
                }
                let mut complete = true;
                for number in start..=end {
                    if !lines
                        .next()
                        .is_some_and(|line| line.starts_with(&format!("{number}: ")))
                    {
                        complete = false;
                        break;
                    }
                }
                if complete {
                    receipts.push((start, end));
                }
            }
        }
        let Some(version) = version else { return };
        if let Ok(mut book) = self.1.lock() {
            for (start, end) in receipts {
                book.record_read(
                    path,
                    Receipt {
                        version: version.clone(),
                        start,
                        end,
                    },
                    event,
                );
            }
        }
    }

    /// Name the failed edit path in an edit error.
    fn failure_error(&self, path: &str, edit: &EditState, error: ExecutionError) -> ExecutionError {
        if self.0 == "edit" {
            edit_failure(path, &edit.receipts, error)
        } else {
            error
        }
    }

    /// Record receipts after a call that exited with zero.
    fn record_success(
        &self,
        receipt_path: &str,
        edit: &EditState,
        read: (&str, u64),
    ) -> Result<(), ExecutionError> {
        if self.0 == "read" {
            self.record_read_output(receipt_path, read.0, read.1)?;
        }
        if self.0 == "edit" {
            self.record_edit_preview(receipt_path, read.0, edit.event, edit.explicit);
        }
        Ok(())
    }
}

/// The rendered result of one call and whether it failed.
struct Rendered {
    text: String,
    failed: bool,
}

#[derive(Clone, Copy)]
enum CapturePresentation<'a> {
    Captured(&'a reduction::Capture),
    Unavailable(&'a str),
}

impl Builtin {
    /// Render the output. Shell reads that the `read` tool serves become edit
    /// receipts when the output is complete.
    async fn render_result(
        &self,
        output: &spore_policy::ExecutionOutput,
        shell_command: Option<&str>,
        shell_reads: Option<&[ShellRead]>,
        capture_presentation: Option<CapturePresentation<'_>>,
        environment: &dyn ExecutionEnvironment,
        cancel: &CancellationToken,
    ) -> Result<Rendered, ExecutionError> {
        if self.0 == "read" {
            // The backend bounds complete lines. Do not shorten the visible
            // range after its receipt has been recorded.
            return Ok(Rendered {
                text: format!(
                    "exit_code: {}\n{}{}",
                    output.exit_code,
                    if output.truncated {
                        "truncated: true\n"
                    } else {
                        ""
                    },
                    output.stdout
                ),
                failed: output.exit_code != 0,
            });
        }
        // Keep stderr and its recovery reference before the bounded stdout preview.
        let truncated = output.truncated
            || if shell_command.is_some() {
                shell_tail_start(&shell_body(output)) > 0
            } else {
                output.stdout.len() > STRUCTURED_STDOUT_LIMIT || output.stderr.len() > 12_000
            };
        let mut receipt_notes = Vec::new();
        let capture = match capture_presentation {
            Some(CapturePresentation::Captured(capture)) => Some(capture),
            Some(CapturePresentation::Unavailable(warning)) => {
                receipt_notes.push(warning.to_owned());
                None
            }
            None => None,
        };
        if output.exit_code == 0
            && let Some(reads) = shell_reads
        {
            if truncated {
                receipt_notes.push(format!("note: {}", shell_read_notice(reads)));
            } else {
                receipt_notes =
                    record_shell_read_receipts(environment, &self.1, reads, cancel).await;
            }
        }
        let status =
            shell_command.map(|command| shell_status(command, output.exit_code, &output.stderr));
        let text = render_output(
            shell_command,
            status,
            shell_reads.is_none(),
            &receipt_notes,
            output,
            truncated,
            capture,
        );
        let failed = match status {
            Some(ShellStatus::Ok | ShellStatus::NoMatch | ShellStatus::SigPipe) => false,
            Some(ShellStatus::Failed) => true,
            None => output.exit_code != 0,
        };
        Ok(Rendered { text, failed })
    }
}

impl Builtin {
    /// Prepare shell arguments. Returns the output reduction profile and the command.
    fn shell_request(
        &self,
        map: &mut serde_json::Map<String, Value>,
    ) -> Result<(Option<reduction::Profile>, Option<String>), ExecutionError> {
        if self.0 != "bash" {
            return Ok((None, None));
        }
        if map.get("timeout_ms").and_then(Value::as_u64) == Some(0) {
            return Err(ExecutionError::Denied(format!(
                "shell timeout_ms must be between 1 and {MAX_SHELL_TIMEOUT_MS}; omit it for the {DEFAULT_SHELL_TIMEOUT_MS} ms default"
            )));
        }
        // An omitted timeout uses the default; zero is never an accepted explicit argument.
        map.entry("timeout_ms")
            .or_insert(json!(DEFAULT_SHELL_TIMEOUT_MS));
        // Reject negative values before unsigned deserialization, with a
        // diagnostic that names the accepted explicit range.
        if map
            .get("timeout_ms")
            .and_then(Value::as_i64)
            .is_some_and(|value| value < 0)
        {
            return Err(ExecutionError::Denied(format!(
                "shell timeout_ms must be between 1 and {MAX_SHELL_TIMEOUT_MS}"
            )));
        }
        let reduce_output = take_reduce_output(map)?;
        let command = map.get("command").and_then(Value::as_str);
        let reduction = if reduce_output {
            command.and_then(reduction::classify)
        } else {
            None
        };
        Ok((reduction, command.map(str::to_owned)))
    }

    /// Build the typed operation from the prepared arguments.
    fn parse_operation(
        &self,
        mut map: serde_json::Map<String, Value>,
        edit: &EditState,
    ) -> Result<Operation, ExecutionError> {
        map.insert(
            "operation".into(),
            json!(match self.0 {
                "bash" => "shell",
                "edit" if edit.batch => "verified_edit_batch",
                "edit" => "verified_edit",
                name => name,
            }),
        );
        serde_json::from_value(Value::Object(map)).map_err(|error| {
            ExecutionError::Denied(format!("arguments do not match the tool schema: {error}"))
        })
    }

    /// Open the receipt event for a plain read or write call.
    fn begin_plain_receipt(&self, receipt_path: &str) -> Result<u64, ExecutionError> {
        if self.0 != "read" && self.0 != "write" {
            return Ok(0);
        }
        let mut book = self
            .1
            .lock()
            .map_err(|_| ExecutionError::Denied("read receipt lock failed".into()))?;
        Ok(if self.0 == "read" {
            book.begin_read(receipt_path)
        } else {
            let _ = book.begin_mutation(receipt_path);
            0
        })
    }

    /// Record the receipt of a complete read result.
    fn record_read_output(
        &self,
        receipt_path: &str,
        stdout: &str,
        event: u64,
    ) -> Result<(), ExecutionError> {
        if stdout.starts_with("Document-Format: ") {
            let mut book = self
                .1
                .lock()
                .map_err(|_| ExecutionError::Denied("read receipt lock failed".into()))?;
            if book.events.get(receipt_path).copied().unwrap_or(0) == event {
                let _ = book.begin_mutation(receipt_path);
            }
            return Ok(());
        }
        let Some(receipt) = parse_read_receipt(stdout) else {
            return Ok(());
        };
        let mut book = self
            .1
            .lock()
            .map_err(|_| ExecutionError::Denied("read receipt lock failed".into()))?;
        book.record_read(receipt_path, receipt, event);
        Ok(())
    }
}

/// Find shell reads that the `read` tool can serve.
async fn probe_shell_reads(
    operation: &Operation,
    environment: &dyn ExecutionEnvironment,
    cancel: &CancellationToken,
) -> Option<Vec<ShellRead>> {
    let Operation::Shell { command, .. } = operation else {
        return None;
    };
    let reads = simple_shell_reads(command)?;
    readable_shell_paths(environment, &reads, cancel)
        .await
        .then_some(reads)
}

/// Route read-only shell commands to the inspection operation.
fn classify_inspection(operation: Operation) -> Operation {
    let Operation::Shell {
        command,
        timeout_ms,
    } = operation
    else {
        return operation;
    };
    match spore_policy::inspection::classify(&command) {
        Some(command) => Operation::Inspect {
            command,
            timeout_ms: if timeout_ms == 0 {
                10_000
            } else {
                timeout_ms.min(spore_policy::inspection::MAX_INSPECTION_TIMEOUT_MS)
            },
        },
        None => Operation::Shell {
            command,
            timeout_ms,
        },
    }
}

/// The read receipts consumed by one edit call and how to give them back.
#[derive(Default)]
struct EditState {
    receipts: Vec<Receipt>,
    explicit: bool,
    event: u64,
    batch: bool,
}

impl EditState {
    fn restore(&self, book: &Receipts, path: &str) {
        restore_edit_receipt(book, path, &self.receipts, self.explicit, self.event);
    }
}

impl Builtin {
    /// Take the read receipts for an edit and add them to the arguments.
    async fn begin_edit(
        &self,
        map: &mut serde_json::Map<String, Value>,
        environment: &dyn ExecutionEnvironment,
        path: &str,
        receipt_path: &str,
        cancel: &CancellationToken,
    ) -> Result<EditState, ExecutionError> {
        let batch = validate_edit_arguments(map)?;
        let (receipts, event) = {
            let mut book = self
                .1
                .lock()
                .map_err(|_| ExecutionError::Denied("read receipt lock failed".into()))?;
            let taken = book.begin_mutation(receipt_path);
            if book.explicit_edits_only && taken.0.is_empty() {
                return Err(missing_receipt_error(
                    path,
                    "Spore edits require a displayed read range.",
                ));
            }
            taken
        };
        let explicit = !receipts.is_empty();
        let receipts = if explicit {
            receipts
        } else {
            vec![internal_read_receipt(environment, path, cancel.clone()).await?]
        };
        let first = receipts
            .first()
            .ok_or_else(|| ExecutionError::Denied("edit has no read range".into()))?;
        map.insert("expected_sha256".into(), json!(first.version.clone()));
        map.insert("read_start".into(), json!(first.start));
        map.insert("read_end".into(), json!(first.end));
        map.insert(
            "read_ranges".into(),
            json!(
                receipts
                    .iter()
                    .map(|receipt| json!({"start":receipt.start,"end":receipt.end}))
                    .collect::<Vec<_>>()
            ),
        );
        Ok(EditState {
            receipts,
            explicit,
            event,
            batch,
        })
    }
}

fn validate_shell_request(command: &str, timeout_ms: u64) -> Result<(), ExecutionError> {
    if command.is_empty() {
        return Err(ExecutionError::Denied(
            "shell command must not be empty".into(),
        ));
    }
    if command.len() > 65_536 {
        return Err(ExecutionError::Denied(format!(
            "shell command is {} bytes; the maximum is 65536",
            command.len()
        )));
    }
    if sleep_polling_denied(command) {
        return Err(ExecutionError::Denied(SLEEP_POLLING_MESSAGE.into()));
    }
    if timeout_ms > MAX_SHELL_TIMEOUT_MS {
        return Err(ExecutionError::Denied(format!(
            "shell timeout_ms must be between 1 and {MAX_SHELL_TIMEOUT_MS}; got {timeout_ms}. Omit it for the {DEFAULT_SHELL_TIMEOUT_MS} ms default."
        )));
    }
    Ok(())
}

fn shell_body(output: &spore_policy::ExecutionOutput) -> String {
    let mut body = String::new();
    if !output.stderr.trim().is_empty() {
        body.push_str("stderr:\n");
        body.push_str(&output.stderr);
        if !body.ends_with('\n') {
            body.push('\n');
        }
    }
    if !output.stdout.trim().is_empty() {
        body.push_str("stdout:\n");
        body.push_str(&output.stdout);
    }
    body
}

/// Pi's shell preview keeps the last 2,000 lines or 50 KiB.
fn shell_tail_start(text: &str) -> usize {
    let mut start = text.len().saturating_sub(50 * 1024);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let line_start = text
        .strip_suffix('\n')
        .unwrap_or(text)
        .match_indices('\n')
        .rev()
        .nth(1999)
        .map_or(0, |(index, _)| index + 1);
    start.max(line_start)
}

/// Render the model-visible text of one tool result.
fn render_output(
    shell_command: Option<&str>,
    status: Option<ShellStatus>,
    plain_read: bool,
    receipt_notes: &[String],
    output: &spore_policy::ExecutionOutput,
    truncated: bool,
    capture: Option<&reduction::Capture>,
) -> String {
    let mut rendered = String::with_capacity(
        64 + output.stderr.len().min(12_000) + output.stdout.len().min(STRUCTURED_STDOUT_LIMIT),
    );
    if let (Some(command), Some(status)) = (shell_command, status) {
        push_shell_status(
            &mut rendered,
            command,
            status,
            output.exit_code,
            &output.stdout,
            &output.stderr,
        );
        if matches!(status, ShellStatus::Ok) && test_command(command) {
            rendered.push_str(
                "note: command exited 0. Inspect runner summaries before claiming test success. Stop after implementation, passing affected checks, and diff review. Report adjacent work as follow-ups.\n",
            );
        }
        if matches!(status, ShellStatus::Ok | ShellStatus::NoMatch)
            && (reduction::search_only(command) || reduction::search_pipeline_only(command))
        {
            rendered.push_str("note: use native `search` when advertised for bounded matches\n");
        }
        if plain_read && file_read_command(command) {
            rendered.push_str(
                "note: shell file reads do not create edit receipts; use `read` for files you intend to edit\n",
            );
        }
    }
    for note in receipt_notes {
        rendered.push_str(note);
    }
    writeln!(rendered, "exit_code: {}", output.exit_code).expect("writing to a String cannot fail");
    if truncated {
        rendered.push_str("truncated: true\n");
    }
    if shell_command.is_some() {
        let body = shell_body(output);
        let start = shell_tail_start(&body);
        if (start > 0 || output.truncated)
            && let Some(reference) = output
                .stderr
                .lines()
                .rev()
                .find(|line| line.starts_with("Full output: "))
        {
            push_preview(&mut rendered, reference, 1024);
            rendered.push('\n');
        }
        if let Some(capture) = capture.filter(|capture| !capture.reduced) {
            writeln!(
                rendered,
                "Private raw capture: {}. Retained until host removal.",
                capture.reference.display()
            )
            .expect("writing to a String cannot fail");
        }
        rendered.push_str(&body[start..]);
        return rendered;
    }
    let has_stderr = !output.stderr.trim().is_empty();
    if has_stderr {
        rendered.push_str("stderr:\n");
        push_preview(&mut rendered, &output.stderr, 12_000);
    }
    if !output.stdout.trim().is_empty() {
        if has_stderr && !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        rendered.push_str("stdout:\n");
        push_preview(&mut rendered, &output.stdout, STRUCTURED_STDOUT_LIMIT);
    }
    rendered
}

const INSPECT_OPERATIONS: [&str; 10] = [
    "uname",
    "whoami",
    "id",
    "os_release",
    "disk_usage",
    "memory",
    "uptime",
    "processes",
    "list_dir",
    "systemctl_status",
];

const INSPECT_OUTPUT_LIMIT: usize = 32_768;

fn inspect_operation_list() -> String {
    INSPECT_OPERATIONS
        .iter()
        .map(|name| format!("{name:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}

struct Inspect;

/// Read-only host inspection with fixed argv. Deliberately absent from
/// `builtins()`; the host appends it only in forced inspection mode.
pub fn inspect() -> Arc<dyn Tool> {
    Arc::new(Inspect)
}

#[async_trait]
impl Tool for Inspect {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "inspect".into(),
            description: "Read-only host inspection with fixed operations: uname, whoami, id, os_release, disk_usage, memory, uptime, processes, list_dir, systemctl_status. No shell, no file writes, and no arbitrary command execution are available. list_dir is limited to system roots (/etc, /proc, /sys, /var/log, /usr, /opt, /srv) and rejects the home directory and workspace.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "operation": {
                        "type": "string",
                        "enum": INSPECT_OPERATIONS,
                        "description": "Fixed inspection to run."
                    },
                    "path": {
                        "type": "string",
                        "maxLength": 1024,
                        "description": "Required for list_dir: an absolute path under /etc, /proc, /sys, /var/log, /usr, /opt, or /srv. Not accepted for any other operation."
                    },
                    "unit": {
                        "type": "string",
                        "maxLength": 256,
                        "description": "Required for systemctl_status: a unit name. Not accepted for any other operation."
                    }
                },
                "required": ["operation"],
                "additionalProperties": false
            }),
        }
    }
    fn read_only(&self) -> bool {
        true
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    fn prompt_snippet(&self) -> Option<&'static str> {
        Some(
            "Read-only host inspection with fixed operations; no shell, writes, or arbitrary commands, and list_dir stays inside system roots.",
        )
    }
    async fn execute(
        &self,
        arguments: Value,
        environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        let (name, command) = parse_inspection(&arguments)?;
        let output = environment
            .execute(
                Operation::Inspect {
                    command,
                    timeout_ms: 10_000,
                },
                cancel,
            )
            .await?;
        let truncated = output.truncated
            || output.stdout.len() > INSPECT_OUTPUT_LIMIT
            || output.stderr.len() > INSPECT_OUTPUT_LIMIT;
        let mut rendered = String::with_capacity(
            64 + output.stdout.len().min(INSPECT_OUTPUT_LIMIT)
                + output.stderr.len().min(INSPECT_OUTPUT_LIMIT),
        );
        writeln!(rendered, "operation: {name}").expect("writing to a String cannot fail");
        if !output.stdout.is_empty() {
            push_preview(&mut rendered, &output.stdout, INSPECT_OUTPUT_LIMIT);
            if !rendered.ends_with('\n') {
                rendered.push('\n');
            }
        }
        if !output.stderr.is_empty() {
            rendered.push_str("stderr:\n");
            push_preview(&mut rendered, &output.stderr, INSPECT_OUTPUT_LIMIT);
            if !rendered.ends_with('\n') {
                rendered.push('\n');
            }
        }
        if truncated {
            rendered.push_str("truncated: true\n");
        }
        if output.exit_code != 0 {
            return Err(ExecutionError::Failed(rendered));
        }
        Ok(rendered)
    }
}

#[cfg(test)]
mod tests {
    use super::parse_read_receipt;
    use super::{Receipt, ReceiptBook, record_shell_read_receipts, simple_shell_reads};
    use spore_policy::{ExecutionOutput, fake::FakeEnvironment};
    use std::sync::{Arc, Mutex};
    use tokio_util::sync::CancellationToken;

    const VERSION: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn parse(version: &str, range: &str) -> Option<Receipt> {
        parse_read_receipt(&format!("Version: {version}\nRead-Range: {range}\n"))
    }

    #[test]
    fn accepts_canonical_non_empty_and_exact_empty_ranges() {
        let receipt = parse(VERSION, "2-9").expect("canonical non-empty range");
        assert_eq!(receipt.version, VERSION);
        assert_eq!((receipt.start, receipt.end), (2, 9));

        let receipt = parse(VERSION, "1-0").expect("exact empty-file range");
        assert_eq!(receipt.version, VERSION);
        assert_eq!((receipt.start, receipt.end), (1, 0));
    }

    #[test]
    fn rejects_non_hex_versions() {
        let version = format!("{}g", "0".repeat(63));
        assert_eq!(version.len(), 64);
        assert!(parse(&version, "1-1").is_none());
    }

    #[test]
    fn rejects_inverted_impossible_and_malformed_ranges() {
        for range in ["0-1", "5-4", "2-1", "1-2-3", "1-", "-1", "1--2", "1 -2"] {
            assert!(parse(VERSION, range).is_none(), "accepted {range:?}");
        }
    }

    #[test]
    fn rejects_missing_or_malformed_headers() {
        for text in [
            String::new(),
            format!("Version: {VERSION}\n"),
            "Read-Range: 1-1\n".to_owned(),
            format!("Version: {VERSION}\nRange: 1-1\n"),
            format!("Version:{VERSION}\nRead-Range: 1-1\n"),
            format!("Version: {VERSION}\nRead-Range:1-1\n"),
        ] {
            assert!(parse_read_receipt(&text).is_none(), "accepted {text:?}");
        }
    }

    #[test]
    fn in_place_sed_forms_are_never_treated_as_reads() {
        for command in [
            "sed --in-place -n '1,2p' file",
            "sed --in-place=.bak -n '1,2p' file",
            "sed -ni '1,2p' file",
            "sed -Ei 's/a/b/' file",
        ] {
            assert!(
                simple_shell_reads(command).is_none(),
                "accepted {command:?}"
            );
        }
        assert!(simple_shell_reads("sed -n '1,2p' file").is_some());
    }

    #[tokio::test]
    async fn batch_receipt_records_the_version_read_after_a_change() {
        let changed = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
            stdout: format!(r#"[{{"version":"{changed}","start":1,"end":2}}]"#),
            stderr: String::new(),
            exit_code: 0,
            truncated: false,
        }]);
        let reads = simple_shell_reads("cat file").unwrap();
        let receipts = Arc::new(Mutex::new(ReceiptBook::default()));
        let notes =
            record_shell_read_receipts(&environment, &receipts, &reads, &CancellationToken::new())
                .await;
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("Read-Range: 1-2"));
        let book = receipts.lock().unwrap();
        assert_eq!(book.receipts["file"][0].version, changed);
        assert_eq!(
            (book.receipts["file"][0].start, book.receipts["file"][0].end),
            (1, 2)
        );
    }

    #[test]
    fn adjacent_and_overlapping_ranges_merge() {
        let mut book = ReceiptBook::default();
        let event = book.begin_read("file");
        for (start, end) in [(1, 3), (4, 6), (10, 12), (11, 15)] {
            book.record_read(
                "file",
                Receipt {
                    version: VERSION.into(),
                    start,
                    end,
                },
                event,
            );
        }
        let ranges = book.receipts.get("file").expect("recorded ranges");
        assert_eq!(
            ranges
                .iter()
                .map(|receipt| (receipt.start, receipt.end))
                .collect::<Vec<_>>(),
            vec![(1, 6), (10, 15)]
        );
    }

    #[test]
    fn a_new_version_replaces_old_ranges_instead_of_merging() {
        let mut book = ReceiptBook::default();
        let first = book.begin_read("file");
        book.record_read(
            "file",
            Receipt {
                version: VERSION.into(),
                start: 1,
                end: 3,
            },
            first,
        );
        let second = book.begin_read("file");
        book.record_read(
            "file",
            Receipt {
                version: "f".repeat(64),
                start: 4,
                end: 6,
            },
            second,
        );
        let ranges = book.receipts.get("file").expect("recorded ranges");
        assert_eq!(ranges.len(), 1);
        assert_eq!((ranges[0].start, ranges[0].end), (4, 6));
        assert_eq!(ranges[0].version, "f".repeat(64));
    }

    #[test]
    fn sleep_polling_is_rejected_without_banning_short_backoff() {
        for command in [
            "sleep 115; test -f .ouro/runs/x/.complete",
            "sleep 60",
            "sleep 2m",
            "sleep 1; pgrep foo",
            "FOO=bar sleep 60 && true",
            "sleep 1 || ps -p 42",
            "sleep 1\nls .ouro/runs",
            "sleep 1; tail -f run.log",
        ] {
            assert!(super::sleep_polling_denied(command), "accepted {command:?}");
        }
        for command in [
            "sleep 2; retry",
            "sleep 1",
            "cargo test",
            "echo sleep 60",
            "sleep 30; cargo check",
            "sleep 2; cargo test 2>&1 | tail -20",
        ] {
            assert!(
                !super::sleep_polling_denied(command),
                "rejected {command:?}"
            );
        }
    }
}

#[cfg(test)]
mod deny_tests {
    //! PERM-02: the agent-level file tools refuse a denied path at the open call.
    use crate::builtins;
    use serde_json::json;
    use spore_agent::Tool;
    use spore_policy::ExecutionProfile;
    use spore_policy::deny_paths::DenyPaths;
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    async fn environment(
        workspace: &std::path::Path,
        home: &std::path::Path,
    ) -> Arc<dyn spore_policy::ExecutionEnvironment> {
        spore_policy::select_backend("none")
            .unwrap()
            .create(ExecutionProfile {
                workspace: workspace.into(),
                host_paths: true,
                deny_paths: DenyPaths::default(),
                deny_home: Some(home.into()),
                ..Default::default()
            })
            .await
            .unwrap()
    }

    fn tool(name: &str) -> Arc<dyn Tool> {
        builtins()
            .into_iter()
            .find(|tool| tool.definition().name == name)
            .unwrap()
    }

    async fn call(
        name: &str,
        arguments: serde_json::Value,
        environment: &dyn spore_policy::ExecutionEnvironment,
    ) -> Result<String, spore_policy::ExecutionError> {
        tool(name)
            .execute(arguments, environment, CancellationToken::new())
            .await
    }

    #[tokio::test]
    async fn e1_every_file_tool_refuses_a_denied_read_path() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".ssh")).unwrap();
        std::fs::write(home.path().join(".ssh/id_rsa"), "PRIVATE-KEY-CONTENT").unwrap();
        let environment = environment(workspace.path(), home.path()).await;
        let key = home
            .path()
            .join(".ssh/id_rsa")
            .to_string_lossy()
            .into_owned();
        let denied_root = home.path().join(".ssh").to_string_lossy().into_owned();
        for (name, arguments) in [
            ("read", json!({"path": key, "offset": 1, "limit": 10})),
            ("write", json!({"path": key, "content": "x"})),
            (
                "edit",
                json!({"path": key, "old_text": "PRIVATE", "new_text": "x"}),
            ),
            ("search", json!({"path": denied_root, "query": "PRIVATE"})),
            (
                "ast_search",
                json!({"path": denied_root, "pattern": "x", "language": "rust"}),
            ),
        ] {
            let result = call(name, arguments, environment.as_ref()).await;
            match result {
                Err(spore_policy::ExecutionError::Denied(reason)) => {
                    assert!(
                        reason.contains("permanently denied") || reason.contains("denied"),
                        "{name}: {reason}"
                    );
                    assert!(!reason.contains("PRIVATE-KEY-CONTENT"), "{name}: {reason}");
                }
                other => panic!("{name}: expected a denial, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn e6_a_denied_read_leaves_no_receipt_for_the_edit_tool() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".ssh")).unwrap();
        let key = home.path().join(".ssh/id_rsa");
        std::fs::write(&key, "PRIVATE-KEY-CONTENT").unwrap();
        let environment = environment(workspace.path(), home.path()).await;
        let path = key.to_string_lossy().into_owned();
        let read = call(
            "read",
            json!({"path": path, "offset": 1, "limit": 10}),
            environment.as_ref(),
        )
        .await;
        assert!(read.is_err(), "the read is denied");
        // No receipt exists, so the edit is refused for the missing read.
        let edit = call(
            "edit",
            json!({"path": path, "old_text": "PRIVATE", "new_text": "x"}),
            environment.as_ref(),
        )
        .await;
        let error = format!("{:?}", edit.unwrap_err());
        assert!(error.contains("denied"), "{error}");
        assert_eq!(
            std::fs::read_to_string(&key).unwrap(),
            "PRIVATE-KEY-CONTENT"
        );
    }

    #[tokio::test]
    async fn a_normal_read_and_edit_still_work_for_an_allowed_path() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("note.txt"), "alpha beta\n").unwrap();
        let environment = environment(workspace.path(), home.path()).await;
        let read = call(
            "read",
            json!({"path": "note.txt", "offset": 1, "limit": 10}),
            environment.as_ref(),
        )
        .await
        .unwrap();
        assert!(read.contains("alpha beta"), "{read}");
        let edit = call(
            "edit",
            json!({"path": "note.txt", "old_text": "alpha", "new_text": "gamma"}),
            environment.as_ref(),
        )
        .await
        .unwrap();
        assert!(edit.contains("file edited"), "{edit}");
        assert_eq!(
            std::fs::read_to_string(workspace.path().join("note.txt")).unwrap(),
            "gamma beta\n"
        );
    }
}
