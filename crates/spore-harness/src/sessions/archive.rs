//! Load a journal without the bulk of the records the model can no longer see.
//!
//! A context checkpoint covers every record before its `active_from`. Those
//! archived records never reach a request. They are only displayed, and only
//! when a user opens an old page. This loader finds the boundary with a cheap
//! first pass. It then parses each line once and replaces every archived record
//! with a small stub at once, so the peak stays near the live set instead of
//! holding the whole parsed journal.
//!
//! A stub keeps its place, its type, and every field that page metadata,
//! checkpoint validation, tool-call pairing, and usage totals read. It carries
//! `archived_stub`, so a writer or a branch can detect it. The original record
//! stays on disk. [`ArchiveReader`] reads it back by byte offset when a page, a
//! branch, or a context reset needs it.

use super::Record;
use serde::Deserialize;
use serde_json::{Map, Value};
use spore_models::{Message, ToolCall};
use std::{
    borrow::Cow,
    fs::File,
    io::{self, BufRead, BufReader, Read},
    sync::Arc,
};

/// Marker on a record whose bulk was dropped. Nothing may write or copy it.
pub const STUB_KEY: &str = "archived_stub";

/// Journals smaller than this load completely. The saving is too small to
/// justify a second code path.
pub(super) const MIN_JOURNAL_BYTES: u64 = 1024 * 1024;

const PLACEHOLDER: &str = "[archived]";

/// Where the archive ends, found by a cheap first pass.
pub(super) struct Plan {
    /// Records before this index are archived.
    pub boundary: usize,
}

/// True when `haystack` holds `needle`. A checkpoint line is rare, so the scan
/// only has to be fast on lines that do not match.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[derive(Deserialize)]
struct Light<'a> {
    #[serde(borrow)]
    entry: LightEntry<'a>,
}

#[derive(Deserialize)]
struct LightEntry<'a> {
    #[serde(rename = "type", default, borrow)]
    kind: Option<Cow<'a, str>>,
    #[serde(default)]
    active_from: Option<u64>,
}

/// Find the archive boundary. Only lines that name a checkpoint are parsed.
/// `None` means there is nothing to archive, or this pass cannot read the
/// journal. The caller then loads it in full, and the normal parser reports a
/// real error. The caller also checks the plan against the loaded records, so a
/// missed line can never strip a record the model needs.
pub(super) fn scan(read: &mut impl BufRead) -> Option<Plan> {
    const NEEDLE: &[u8] = b"\"type\":\"context_checkpoint";
    let mut line = Vec::with_capacity(64 * 1024);
    let mut latest: Option<u64> = None;
    loop {
        line.clear();
        let bytes = read.read_until(b'\n', &mut line).ok()?;
        if bytes == 0 || line.last() != Some(&b'\n') {
            break;
        }
        if !contains(&line, NEEDLE) {
            continue;
        }
        let light: Light = serde_json::from_slice(&line).ok()?;
        match light.entry.kind.as_deref() {
            Some("context_checkpoint_reset") => latest = None,
            Some("context_checkpoint") => latest = Some(light.entry.active_from?),
            _ => {}
        }
    }
    let boundary = usize::try_from(latest?.checked_sub(1)?).ok()?;
    (boundary > 0).then_some(Plan { boundary })
}

/// True for a line that may hold a tool outcome. A cheap test that avoids a
/// parse of every other line.
pub(super) fn is_tool_outcome_line(line: &[u8]) -> bool {
    contains(line, b"\"type\":\"tool_outcome\"")
}

fn small(entry: &Value, keys: &[&str]) -> Map<String, Value> {
    let mut kept = Map::new();
    for key in keys {
        if let Some(value) = entry.get(*key) {
            kept.insert((*key).into(), value.clone());
        }
    }
    kept
}

/// Replace one archived record with its stub. Roles, identities, tool call
/// pairing, user text, usage, and every small control record stay as they are.
/// A stub keeps the role and the tool call identities flat, because validation
/// and recovery read pairing and nothing else. One map with short entries costs
/// far less than a nested message object for every archived record.
pub(super) fn stub(entry: Value) -> Value {
    let kind = entry["type"].as_str().unwrap_or("").to_owned();
    let mut kept = match kind.as_str() {
        "message" if entry["message"]["role"] != "user" => {
            let mut kept = small(&entry, &["type"]);
            pairing(&mut kept, &entry["message"]);
            kept
        }
        "tool_outcome" => {
            let mut kept = small(&entry, &["type", "id"]);
            pairing(&mut kept, &entry["message"]);
            kept
        }
        "reasoning" => small(&entry, &["type"]),
        // An older checkpoint only has to pass validation. Its record rejects
        // unknown fields, so it takes no marker.
        "context_checkpoint" => {
            let mut entry = entry;
            if let Some(object) = entry.as_object_mut() {
                object.insert("summary".into(), Value::String(PLACEHOLDER.into()));
            }
            return entry;
        }
        _ => return entry,
    };
    kept.insert(STUB_KEY.into(), Value::Bool(true));
    Value::Object(kept)
}

/// The message fields that pairing reads: the role, the call an outcome answers,
/// and the calls a request announces.
fn pairing(kept: &mut Map<String, Value>, message: &Value) {
    if let Some(role) = message["role"].as_str() {
        kept.insert("role".into(), Value::String(role.into()));
    }
    if let Some(call) = message["tool_call_id"].as_str() {
        kept.insert("call".into(), Value::String(call.into()));
    }
    if let Some(calls) = message["tool_calls"]
        .as_array()
        .filter(|calls| !calls.is_empty())
    {
        let ids = calls
            .iter()
            .filter_map(|call| call["id"].as_str())
            .map(|id| Value::String(id.into()))
            .collect();
        kept.insert("calls".into(), Value::Array(ids));
    }
}

/// The message of a record. A stub keeps only the role and the tool call
/// identities, so a caller that needs pairing reads it here. `None` means the
/// record carries no message.
pub fn message(record: &Value) -> io::Result<Option<Message>> {
    if !matches!(record["type"].as_str(), Some("message" | "tool_outcome")) {
        return Ok(None);
    }
    if let Some(stored) = record.get("message") {
        return Message::deserialize(stored)
            .map(Some)
            .map_err(io::Error::other);
    }
    if !is_stub(record) {
        return Err(io::Error::other("message record has no message"));
    }
    let calls = record["calls"]
        .as_array()
        .map(|calls| {
            calls
                .iter()
                .filter_map(|id| id.as_str())
                .map(|id| ToolCall {
                    id: id.into(),
                    name: String::new(),
                    arguments: Value::Null,
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Some(Message {
        role: record["role"].as_str().unwrap_or_default().into(),
        text: String::new(),
        tool_calls: calls,
        tool_call_id: record["call"].as_str().map(str::to_owned),
        is_error: false,
        images: Vec::new(),
        provider_data: None,
    }))
}

/// True for a record that [`stub`] replaced.
pub fn is_stub(entry: &Value) -> bool {
    entry.get(STUB_KEY) == Some(&Value::Bool(true))
}

pub(super) struct Lite {
    pub records: Vec<Value>,
    pub offsets: Vec<u64>,
    pub durable: u64,
    pub complete: bool,
}

/// Parse a journal one line at a time. Records before the boundary become
/// stubs as they arrive. The chain checks match the full parser.
pub(super) fn parse(read: &mut impl BufRead, plan: &Plan) -> io::Result<Lite> {
    let mut records = Vec::new();
    let mut offsets = Vec::new();
    let mut durable = 0u64;
    let mut line = Vec::with_capacity(64 * 1024);
    loop {
        line.clear();
        let bytes = read.read_until(b'\n', &mut line)?;
        let complete = bytes == 0;
        if complete || line.last() != Some(&b'\n') {
            return Ok(Lite {
                records,
                offsets,
                durable,
                complete,
            });
        }
        let record: Record = serde_json::from_slice(&line).map_err(io::Error::other)?;
        if record.version != 1
            || record.id != records.len() + 1
            || record.parent != records.len().checked_sub(1).map(|i| i + 1)
        {
            return Err(io::Error::other(
                "unsupported version or corrupt session chain",
            ));
        }
        offsets.push(durable);
        records.push(if records.len() < plan.boundary {
            // A stub drops the text, so check the full message first. A record
            // that the full parser would refuse sends the caller to that parser.
            if matches!(
                record.entry["type"].as_str(),
                Some("message" | "tool_outcome")
            ) {
                Message::deserialize(&record.entry["message"]).map_err(io::Error::other)?;
            }
            stub(record.entry)
        } else {
            record.entry
        });
        durable += bytes as u64;
    }
}

#[cfg(unix)]
fn read_at(file: &File, buffer: &mut [u8], position: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buffer, position)
}

#[cfg(windows)]
fn read_at(file: &File, buffer: &mut [u8], position: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buffer, position)
}

#[cfg(not(any(unix, windows)))]
fn read_at(_: &File, _: &mut [u8], _: u64) -> io::Result<usize> {
    Err(io::Error::other("archived reads are not supported here"))
}

/// A `Read` over a file at a fixed position. It never moves the cursor that the
/// writer of the same journal uses.
pub(super) struct At<'a> {
    pub file: &'a File,
    pub position: u64,
}

impl Read for At<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = read_at(self.file, buffer, self.position)?;
        self.position += read as u64;
        Ok(read)
    }
}

/// Reads archived records back from disk. It owns its own read-only handle, so
/// it never holds the writer lock of the session, and a rename of the path
/// does not break a read.
#[derive(Clone)]
pub struct ArchiveReader {
    file: Arc<File>,
    /// Byte offset of each record. The last entry is the first active record.
    offsets: Arc<[u64]>,
}

impl ArchiveReader {
    pub(super) fn new(file: Arc<File>, offsets: &[u64]) -> Self {
        Self {
            file,
            offsets: offsets.into(),
        }
    }

    /// Number of archived records. Records at and after this index are never
    /// stubs.
    pub fn archived(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    /// The original records `start..end`. The range must lie in the archive.
    pub fn read(&self, start: usize, end: usize) -> io::Result<Vec<Value>> {
        if start > end || end > self.archived() {
            return Err(io::Error::other("archived range is out of bounds"));
        }
        let from = self.offsets[start];
        let length = self.offsets[end] - from;
        let source = At {
            file: &self.file,
            position: from,
        };
        let mut read = BufReader::with_capacity(64 * 1024, source.take(length));
        let mut records = Vec::with_capacity(end - start);
        let mut line = Vec::with_capacity(64 * 1024);
        for index in start..end {
            line.clear();
            let bytes = read.read_until(b'\n', &mut line)?;
            if bytes == 0 || line.last() != Some(&b'\n') {
                return Err(io::Error::other("archived record is incomplete"));
            }
            let record: Record = serde_json::from_slice(&line).map_err(io::Error::other)?;
            if record.version != 1 || record.id != index + 1 {
                return Err(io::Error::other("archived record does not match its place"));
            }
            records.push(record.entry);
        }
        Ok(records)
    }
}
