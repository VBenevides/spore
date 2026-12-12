//! Bounded write/edit previews shared by display surfaces.
//!
//! Write previews show plain file content. Edit previews are line-level
//! unified-style diffs built with an LCS, with common prefix/suffix trimming so
//! unchanged regions collapse into context. Both previews are capped so one
//! very large tool call cannot crowd the conversation.
//!
//! This module is display-only: none of these helpers produce wire data.

use serde_json::Value;

/// Maximum body lines retained for a write/edit preview.
const MAX_PREVIEW_LINES: usize = 200;
/// Maximum body bytes retained for a write/edit preview.
const MAX_PREVIEW_BYTES: usize = 32 * 1024;
/// Largest LCS dynamic-programming table considered. Above this the fragment is
/// emitted as all-removed then all-added lines instead.
const MAX_DIFF_CELLS: usize = 40_000;
/// Error text appended when an edit/write tool fails is capped separately.
const MAX_ERROR_OUTPUT_BYTES: usize = 8 * 1024;
const WRITE_TRUNCATED: &str = "… write preview truncated";
const EDIT_TRUNCATED: &str = "… edit preview truncated";

/// A bounded line-level diff.
#[derive(Debug, PartialEq, Eq)]
struct Diff {
    /// Lines already prefixed with ` `, `-`, or `+`.
    lines: Vec<String>,
    /// More diff lines existed than `max_lines` allowed.
    truncated: bool,
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// Accumulates preview body lines under the shared line and byte bounds.
struct PreviewBody {
    text: String,
    lines: usize,
    bytes: usize,
    truncated: bool,
}

impl PreviewBody {
    fn new(header: String) -> Self {
        Self {
            text: header,
            lines: 0,
            bytes: 0,
            truncated: false,
        }
    }

    /// Append one body line. A line too large for the remaining byte budget is
    /// cut on a character boundary. Returns false when the preview is full.
    fn push(&mut self, line: &str) -> bool {
        if self.lines >= MAX_PREVIEW_LINES {
            self.truncated = true;
            return false;
        }
        let needed = line.len() + 1;
        let available = MAX_PREVIEW_BYTES.saturating_sub(self.bytes);
        if needed > available {
            if available > 1 {
                let cut = floor_char_boundary(line, available - 1);
                self.text.push('\n');
                self.text.push_str(&line[..cut]);
                self.bytes = self.bytes.saturating_add(cut + 1);
                self.lines += 1;
            }
            self.truncated = true;
            return false;
        }
        self.text.push('\n');
        self.text.push_str(line);
        self.bytes = self.bytes.saturating_add(needed);
        self.lines += 1;
        true
    }

    fn finish(mut self, marker: &str) -> String {
        if self.truncated {
            self.text.push('\n');
            self.text.push_str(marker);
        }
        self.text
    }
}

/// Build a write preview: the new file content as plain, unprefixed lines.
pub fn write_preview(path: &str, content: &str) -> String {
    let mut body = PreviewBody::new(format!("write {path} · running"));
    for line in content.lines() {
        if !body.push(line) {
            break;
        }
    }
    body.finish(WRITE_TRUNCATED)
}

/// Push the header of one hunk. `false` means the preview is full.
fn push_hunk_header(body: &mut PreviewBody, path: &str, index: usize, batch: bool) -> bool {
    if batch {
        return body.push(&format!("@@ edit {} @@", index + 1));
    }
    body.push(&format!("--- {path}")) && body.push(&format!("+++ {path}"))
}

/// Build an edit preview from one or more `(old_text, new_text)` hunks.
pub fn edit_preview(path: &str, hunks: &[(&str, &str)]) -> String {
    let mut body = PreviewBody::new(format!("edit {path} · running"));
    let batch = hunks.len() > 1;
    for (index, (old, new)) in hunks.iter().enumerate() {
        if !push_hunk_header(&mut body, path, index, batch) {
            break;
        }
        let remaining = MAX_PREVIEW_LINES.saturating_sub(body.lines);
        let diff = diff_lines_limited(old, new, remaining);
        let full = !diff.lines.iter().all(|line| body.push(line));
        if full || diff.truncated {
            break;
        }
    }
    body.finish(EDIT_TRUNCATED)
}

/// Edit arguments carry either a single `old_text`/`new_text` pair or a batch
/// of `edits[]` entries. Only the first 64 hunks are previewed.
pub fn edit_hunks(arguments: &Value) -> Option<Vec<(&str, &str)>> {
    if let Some(edits) = arguments["edits"].as_array()
        && !edits.is_empty()
    {
        let hunks = edits
            .iter()
            .take(64)
            .filter_map(|edit| Some((edit["old_text"].as_str()?, edit["new_text"].as_str()?)))
            .collect::<Vec<_>>();
        if !hunks.is_empty() {
            return Some(hunks);
        }
    }
    Some(vec![(
        arguments["old_text"].as_str()?,
        arguments["new_text"].as_str()?,
    )])
}

/// Pig-style edit/write preview built from the tool arguments. The final tool
/// result is summarized on the first line; the preview body stays available for
/// the collapsible block. Large previews are bounded rather than dropped.
pub fn tool_preview(name: &str, arguments: &Value) -> Option<String> {
    let path = arguments["path"].as_str()?.trim();
    if path.is_empty() || path.len() > 1024 {
        return None;
    }
    match name {
        "write" => Some(write_preview(
            path,
            arguments["content"].as_str().unwrap_or_default(),
        )),
        "edit" => {
            let hunks = edit_hunks(arguments)?;
            Some(edit_preview(path, &hunks))
        }
        _ => None,
    }
}

fn clip(text: &str, limit: usize) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    let line = line.trim();
    if line.chars().count() <= limit {
        return line.to_owned();
    }
    let mut clipped: String = line.chars().take(limit).collect();
    clipped.push('…');
    clipped
}

/// One-line header for a `delegate` call. A `spawn` keeps the task text in the
/// body so the block can be folded and read in full.
pub fn delegate_call(arguments: &Value) -> String {
    let action = arguments["action"].as_str().unwrap_or("?");
    let id = arguments["id"].as_str().unwrap_or_default();
    let mut header = format!("delegate {action}");
    if !id.is_empty() {
        header.push_str(&format!(" {id}"));
    }
    header.push_str(" · running");
    match arguments["task"]
        .as_str()
        .filter(|task| !task.trim().is_empty())
    {
        Some(task) => {
            let mut lines = vec![header];
            lines.extend(task.lines().map(|line| format!("    {line}")));
            lines.join("\n")
        }
        None => header,
    }
}

/// Lines of one child reply shown under its agent. The block still folds, so
/// this bounds one rendered block rather than the reply itself.
const AGENT_OUTPUT_LINES: usize = 2_000;

fn indent(text: &str, limit: usize) -> String {
    let mut lines: Vec<String> = text
        .lines()
        .take(limit)
        .map(|line| format!("    {line}"))
        .collect();
    if text.lines().count() > limit {
        lines.push("    …".to_owned());
    }
    lines.join("\n")
}

fn agent_line(agent: &Value) -> String {
    let id = agent["id"].as_str().unwrap_or("?");
    let status = agent["status"].as_str().unwrap_or("?");
    let mark = match status {
        "running" => "◐",
        "completed" => "●",
        _ => "✗",
    };
    let started = agent["started"].as_u64().unwrap_or(0);
    let finished = agent["finished"].as_u64().unwrap_or(0);
    let time = if started > 0 && finished >= started {
        format!(" · {}s", finished - started)
    } else {
        String::new()
    };
    let mut line = format!("{mark} {id} {status}{time}");
    if let Some(error) = agent["error"].as_str().filter(|error| !error.is_empty()) {
        line.push_str(&format!("\n    error: {}", clip(error, 120)));
    }
    if let Some(output) = agent["output"]
        .as_str()
        .filter(|output| !output.trim().is_empty())
    {
        line.push_str(&format!("\n{}", indent(output, AGENT_OUTPUT_LINES)));
    }
    line
}

/// Readable lines for a successful `delegate` result, or `None` when the
/// output is not a known delegate JSON shape.
pub fn delegate_result(output: &str) -> Option<String> {
    let value: Value = serde_json::from_str(output).ok()?;
    let mut lines = Vec::new();
    if let Some(events) = value["events"]
        .as_array()
        .or_else(|| value["agents"].as_array())
    {
        if events.is_empty() {
            lines.push("no agent events".to_owned());
        }
        lines.extend(events.iter().map(agent_line));
    } else if value["event"].is_object() {
        lines.push(agent_line(&value["event"]));
    } else if value["discarded"].as_bool() == Some(true) {
        lines.push(format!("discarded {}", value["id"].as_str().unwrap_or("?")));
    } else if let Some(id) = value["id"].as_str() {
        let status = value["status"].as_str().unwrap_or("done");
        lines.push(format!("{id} {status}"));
    } else {
        return None;
    }
    if let Some(changes) = value["changes"].as_array() {
        let applied = value["applied"].as_bool() == Some(true);
        lines.push(format!(
            "{} changed path(s){}",
            changes.len(),
            if applied { " · applied" } else { "" }
        ));
        for change in changes.iter().take(8) {
            lines.push(format!(
                "    {} {}",
                change["kind"].as_str().unwrap_or("?"),
                change["path"].as_str().unwrap_or("?")
            ));
        }
    }
    Some(lines.join("\n"))
}

/// Readable lines for a tool result whose payload is JSON, or `None` when the
/// tool has no formatter or the output is not a recognized shape.
pub fn readable_output(name: &str, output: &str) -> Option<String> {
    match name {
        "delegate" => delegate_result(output),
        "discover_tools" => discover_result(output),
        "resources" | "jobs" | "mcp" => {
            let value: Value = serde_json::from_str(output).ok()?;
            if !value.is_object() && !value.is_array() {
                return None;
            }
            Some(json_lines(&value, 0))
        }
        _ => None,
    }
}

fn json_lines(value: &Value, depth: usize) -> String {
    let pad = "    ".repeat(depth);
    match value {
        Value::Object(entries) => entries
            .iter()
            .map(|(key, value)| match value {
                Value::Object(_) | Value::Array(_) => {
                    format!("{pad}{key}\n{}", json_lines(value, depth + 1))
                }
                _ => format!("{pad}{key}: {}", scalar(value)),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Array(items) => items
            .iter()
            .take(40)
            .map(|item| match item {
                Value::Object(_) | Value::Array(_) => {
                    format!("{pad}-\n{}", json_lines(item, depth + 1))
                }
                _ => format!("{pad}- {}", scalar(item)),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => format!("{pad}{}", scalar(value)),
    }
}

fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "none".to_owned(),
        other => other.to_string(),
    }
}

fn discover_result(output: &str) -> Option<String> {
    let value: Value = serde_json::from_str(output).ok()?;
    if let Some(results) = value["results"].as_array() {
        let scope = value["catalog_scope"].as_str().unwrap_or("session catalog");
        let mut lines = vec![format!("{} matching tool(s) · {scope}", results.len())];
        for result in results.iter().take(20) {
            let name = result["name"].as_str().unwrap_or("?");
            let loaded = if result["loaded"].as_bool() == Some(true) {
                " · loaded"
            } else {
                ""
            };
            lines.push(format!("{name}{loaded}"));
            lines.push(format!(
                "    {}",
                clip(result["description"].as_str().unwrap_or(""), 160)
            ));
        }
        return Some(lines.join("\n"));
    }
    let name = value["name"].as_str()?;
    let mut lines = vec![name.to_owned()];
    if let Some(description) = value["description"].as_str() {
        lines.push(format!("    {}", clip(description, 200)));
    }
    if let Some(properties) = value["parameters"]["properties"].as_object() {
        let required: Vec<&str> = value["parameters"]["required"]
            .as_array()
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        lines.push("    parameters".to_owned());
        for (field, schema) in properties {
            let kind = schema["type"].as_str().unwrap_or("any");
            let choices: Vec<&str> = schema["enum"]
                .as_array()
                .map(|items| items.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let choices = if choices.is_empty() {
                String::new()
            } else {
                format!(" ({})", choices.join("|"))
            };
            let required = if required.contains(&field.as_str()) {
                " required"
            } else {
                ""
            };
            lines.push(format!("        {field}: {kind}{choices}{required}"));
        }
    }
    Some(lines.join("\n"))
}

/// Parse the one-based match span(s) reported by a successful verified edit.
pub fn match_ranges(output: &str) -> Option<Vec<(usize, usize)>> {
    let mut ranges = None;
    for line in output.lines() {
        let Some(spans) = line
            .strip_prefix("Match-Range: ")
            .or_else(|| line.strip_prefix("Match-Ranges: "))
        else {
            continue;
        };
        if ranges.is_some() {
            return None;
        }
        let parsed = spans
            .split(',')
            .map(str::trim)
            .map(|span| {
                let (first, last) = span.split_once('-')?;
                let first = first.parse::<usize>().ok()?;
                let last = last.parse::<usize>().ok()?;
                (first > 0 && first <= last).then_some((first, last))
            })
            .collect::<Option<Vec<_>>>()?;
        if parsed.is_empty() {
            return None;
        }
        ranges = Some(parsed);
    }
    ranges
}

/// Running line counters while a preview is numbered.
#[derive(Default)]
struct Numbering {
    next_range: usize,
    active: bool,
    old: usize,
    new: usize,
}

impl Numbering {
    fn start(&mut self, first: usize) {
        (self.old, self.new) = (first, first);
        self.active = true;
    }

    /// Append one preview line, numbered when it is diff content.
    fn line(&mut self, line: &str, batch: bool, ranges: &[(usize, usize)], out: &mut String) {
        if batch && line.starts_with("@@ edit ") {
            self.start(ranges[self.next_range].0);
            self.next_range += 1;
            out.push_str(line);
        } else if !batch && !self.active && line.starts_with("+++") {
            self.start(ranges[0].0);
            out.push_str(line);
        } else if !self.active {
            out.push_str(line);
        } else if let Some(text) = line.strip_prefix('-') {
            out.push_str(&format!("-{}: {text}", self.old));
            self.old += 1;
        } else if let Some(text) = line.strip_prefix('+') {
            out.push_str(&format!("+{}: {text}", self.new));
            self.new += 1;
        } else if let Some(text) = line.strip_prefix(' ') {
            out.push_str(&format!(" {}: {text}", self.old));
            self.old += 1;
            self.new += 1;
        } else {
            out.push_str(line);
        }
    }
}

/// Annotate diff content lines with absolute one-based file lines. The preview
/// is returned unchanged when the range count does not match its hunk count,
/// so an incomplete tool result never invents line numbers.
pub fn number_preview(preview: &str, ranges: &[(usize, usize)]) -> String {
    let hunk_headers = preview
        .lines()
        .filter(|line| line.starts_with("@@ edit "))
        .count();
    let hunks = hunk_headers.max(1);
    if ranges.len() != hunks {
        return preview.to_owned();
    }
    let batch = hunk_headers > 0;

    let mut numbered = String::with_capacity(preview.len());
    let mut state = Numbering::default();
    for (index, line) in preview.split('\n').enumerate() {
        if index > 0 {
            numbered.push('\n');
        }
        state.line(line, batch, ranges, &mut numbered);
    }
    numbered
}

/// Diff two strings, bounded by the global preview line bound.
#[cfg(test)]
fn diff_lines(old: &str, new: &str) -> Diff {
    diff_lines_limited(old, new, MAX_PREVIEW_LINES)
}

fn diff_lines_limited(old: &str, new: &str, max_lines: usize) -> Diff {
    let old_lines = old.lines().collect::<Vec<_>>();
    let new_lines = new.lines().collect::<Vec<_>>();

    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old_lines.len().saturating_sub(prefix)
        && suffix < new_lines.len().saturating_sub(prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_middle = &old_lines[prefix..old_lines.len() - suffix];
    let new_middle = &new_lines[prefix..new_lines.len() - suffix];

    let mut lines = Vec::new();
    let cap = max_lines.saturating_add(1);
    lines.extend(
        old_lines[..prefix]
            .iter()
            .take(cap)
            .map(|line| format!(" {line}")),
    );
    lines.extend(middle_lines(old_middle, new_middle));
    lines.extend(
        old_lines[old_lines.len() - suffix..]
            .iter()
            .take(cap)
            .map(|line| format!(" {line}")),
    );
    let truncated = lines.len() > max_lines;
    lines.truncate(max_lines);
    Diff { lines, truncated }
}

/// Diff lines for the changed middle of two texts.
fn middle_lines(old_middle: &[&str], new_middle: &[&str]) -> Vec<String> {
    let removed = |lines: &[&str]| {
        lines
            .iter()
            .map(|line| format!("-{line}"))
            .collect::<Vec<_>>()
    };
    let added = |lines: &[&str]| {
        lines
            .iter()
            .map(|line| format!("+{line}"))
            .collect::<Vec<_>>()
    };
    if old_middle.is_empty() || new_middle.is_empty() {
        let mut lines = added(new_middle);
        lines.extend(removed(old_middle));
        return lines;
    }
    if old_middle.len().saturating_mul(new_middle.len()) <= MAX_DIFF_CELLS {
        return lcs_operations(old_middle, new_middle)
            .into_iter()
            .map(|(kind, line)| format!("{kind}{line}"))
            .collect();
    }
    // Too large for the DP table: keep the bounded all-removed then
    // all-added fallback rather than dropping the preview entirely.
    let mut lines = removed(old_middle);
    lines.extend(added(new_middle));
    lines
}

fn lcs_operations<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(char, &'a str)> {
    let rows = old.len();
    let columns = new.len();
    let stride = columns + 1;
    let mut table = vec![0u32; (rows + 1) * stride];
    for i in (0..rows).rev() {
        for j in (0..columns).rev() {
            table[i * stride + j] = if old[i] == new[j] {
                table[(i + 1) * stride + j + 1] + 1
            } else {
                table[(i + 1) * stride + j].max(table[i * stride + j + 1])
            };
        }
    }

    let mut operations = Vec::with_capacity(rows + columns);
    let (mut i, mut j) = (0, 0);
    while i < rows && j < columns {
        if old[i] == new[j] {
            operations.push((' ', old[i]));
            i += 1;
            j += 1;
        } else if table[(i + 1) * stride + j] >= table[i * stride + j + 1] {
            operations.push(('-', old[i]));
            i += 1;
        } else {
            operations.push(('+', new[j]));
            j += 1;
        }
    }
    while i < rows {
        operations.push(('-', old[i]));
        i += 1;
    }
    while j < columns {
        operations.push(('+', new[j]));
        j += 1;
    }
    operations
}

/// Append a failed tool's error text, keeping the stored entry bounded.
pub fn append_error_output(text: &mut String, output: &str) {
    text.push('\n');
    if output.len() <= MAX_ERROR_OUTPUT_BYTES {
        text.push_str(output);
        return;
    }
    let cut = floor_char_boundary(output, MAX_ERROR_OUTPUT_BYTES);
    text.push_str(&output[..cut]);
    text.push_str("\n… error output truncated");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegate_calls_and_results_are_readable() {
        let call = delegate_call(&serde_json::json!({"action":"spawn","task":"Read a file\nmore"}));
        assert_eq!(call, "delegate spawn · running\n    Read a file\n    more");
        assert_eq!(
            delegate_call(&serde_json::json!({"action":"wait"})),
            "delegate wait · running"
        );
        assert_eq!(
            delegate_call(&serde_json::json!({"action":"discard","id":"agent-2"})),
            "delegate discard agent-2 · running"
        );
        let spawn = delegate_result(r#"{"id":"agent-1","status":"running"}"#).unwrap();
        assert_eq!(spawn, "agent-1 running");
        let waited = delegate_result(
            r#"{"events":[{"id":"agent-1","status":"completed","started":10,"finished":24,"output":"Result line\nrest","error":null}]}"#,
        )
        .unwrap();
        assert_eq!(
            waited,
            "● agent-1 completed · 14s\n    Result line\n    rest"
        );
        let applied = delegate_result(
            r#"{"applied":true,"id":"agent-1","changes":[{"kind":"modified","path":"a.rs"}]}"#,
        )
        .unwrap();
        assert!(applied.contains("1 changed path(s) · applied"));
        assert!(applied.contains("modified a.rs"));
        assert_eq!(
            delegate_result(r#"{"discarded":true,"id":"agent-1"}"#).unwrap(),
            "discarded agent-1"
        );
        assert!(delegate_result("not json").is_none());
    }

    #[test]
    fn json_tool_results_render_as_text() {
        let loaded = readable_output(
            "discover_tools",
            r#"{"name":"delegate","description":"Bounded isolated agents.","parameters":{"type":"object","properties":{"action":{"enum":["spawn","wait"]},"task":{"type":"string"}},"required":["action"]}}"#,
        )
        .unwrap();
        assert!(loaded.starts_with("delegate\n    Bounded isolated agents."));
        assert!(loaded.contains("        action: any (spawn|wait) required"));
        assert!(loaded.contains("        task: string"));
        let found = readable_output(
            "discover_tools",
            r#"{"results":[{"name":"delegate","description":"Bounded agents","loaded":true}],"limit":20,"catalog_scope":"current session only"}"#,
        )
        .unwrap();
        assert_eq!(
            found,
            "1 matching tool(s) · current session only\ndelegate · loaded\n    Bounded agents"
        );
        let jobs = readable_output("jobs", r#"{"jobs":[{"id":"j1","status":"running"}]}"#).unwrap();
        assert_eq!(jobs, "jobs\n    -\n        id: j1\n        status: running");
        assert!(readable_output("bash", r#"{"a":1}"#).is_none());
        assert!(readable_output("jobs", "not json").is_none());
    }

    #[test]
    fn match_ranges_parses_single_and_batch_output() {
        assert_eq!(
            match_ranges("file edited with verified version and read range\nMatch-Range: 56-56"),
            Some(vec![(56, 56)])
        );
        assert_eq!(
            match_ranges(
                "file edited with verified version and read range\nMatch-Ranges: 3-4, 9-9"
            ),
            Some(vec![(3, 4), (9, 9)])
        );
        assert_eq!(match_ranges("edited src/main.rs"), None);
        assert_eq!(match_ranges("Match-Range: 0-1"), None);
        assert_eq!(match_ranges("Match-Range: 3-2"), None);
    }

    #[test]
    fn number_preview_annotates_content_and_preserves_headers() {
        let preview = "edit src/main.rs · completed\n--- src/main.rs\n+++ src/main.rs\n shared\n-old\n+new\n end\n… edit preview truncated";
        assert_eq!(
            number_preview(preview, &[(4, 6)]),
            "edit src/main.rs · completed\n--- src/main.rs\n+++ src/main.rs\n 4: shared\n-5: old\n+5: new\n 6: end\n… edit preview truncated"
        );
    }

    #[test]
    fn number_preview_restarts_counters_per_batch_hunk() {
        let preview = "edit p · completed\n@@ edit 1 @@\n alpha\n-beta\n+gamma\n@@ edit 2 @@\n-delta\n+epsilon\n+zeta";
        assert_eq!(
            number_preview(preview, &[(5, 6), (20, 20)]),
            "edit p · completed\n@@ edit 1 @@\n 5: alpha\n-6: beta\n+6: gamma\n@@ edit 2 @@\n-20: delta\n+20: epsilon\n+21: zeta"
        );
    }

    #[test]
    fn number_preview_leaves_mismatched_hunks_unnumbered() {
        let preview = "edit p · completed\n--- p\n+++ p\n-old\n+new";
        assert_eq!(number_preview(preview, &[(1, 1), (2, 2)]), preview);
    }

    #[test]
    fn replacement_keeps_shared_context() {
        let diff = diff_lines("shared\nold line\nend", "shared\nnew line\nend");
        assert!(!diff.truncated);
        assert_eq!(diff.lines, [" shared", "-old line", "+new line", " end"]);
    }

    #[test]
    fn insertion_is_added_between_context() {
        let diff = diff_lines("first\nlast", "first\ninserted\nlast");
        assert!(!diff.truncated);
        assert_eq!(diff.lines, [" first", "+inserted", " last"]);
    }

    #[test]
    fn deletion_is_removed_between_context() {
        let diff = diff_lines("first\nremoved\nlast", "first\nlast");
        assert!(!diff.truncated);
        assert_eq!(diff.lines, [" first", "-removed", " last"]);
    }

    #[test]
    fn oversized_fragments_fall_back_to_removals_then_additions() {
        let old = (0..50)
            .map(|index| format!("old {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let new = (0..1_000)
            .map(|index| format!("new {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let diff = diff_lines(&old, &new);
        assert!(diff.truncated);
        assert_eq!(diff.lines.len(), MAX_PREVIEW_LINES);
        assert!(diff.lines.iter().take(50).all(|line| line.starts_with('-')));
        assert!(diff.lines.iter().skip(50).all(|line| line.starts_with('+')));
    }

    #[test]
    fn pure_insertion_and_deletion_handle_empty_sides() {
        let inserted = diff_lines("", "one\ntwo");
        assert!(!inserted.truncated);
        assert_eq!(inserted.lines, ["+one", "+two"]);
        let deleted = diff_lines("one\ntwo", "");
        assert!(!deleted.truncated);
        assert_eq!(deleted.lines, ["-one", "-two"]);
    }
}
