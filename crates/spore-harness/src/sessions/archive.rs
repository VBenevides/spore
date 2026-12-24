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
use sha2::{Digest, Sha256};
use spore_models::{Message, ToolCall};
use std::{
    borrow::Cow,
    fs::File,
    io::{self, BufRead, BufReader, Read},
    path::Path,
    sync::Arc,
};

/// Marker on a record whose bulk was dropped. Nothing may write or copy it.
pub const STUB_KEY: &str = "archived_stub";

/// Journals smaller than this load completely. The saving is too small to
/// justify a second code path.
pub(super) const MIN_JOURNAL_BYTES: u64 = 1024 * 1024;

const PLACEHOLDER: &str = "[archived]";

/// Which kind of record selected the archive boundary.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Checkpoint,
    Projection,
}

/// Where the archive ends, found by a cheap first pass.
pub(super) struct Plan {
    /// Records before this index are archived.
    pub boundary: usize,
    pub kind: Kind,
    /// Position of the newest slim projection, even when a checkpoint sets the
    /// archive boundary. Used to keep only its payload.
    pub latest_projection: Option<usize>,
}

impl Plan {
    pub(super) fn is_checkpoint(&self) -> bool {
        self.kind == Kind::Checkpoint
    }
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

/// Find the archive boundary. Only lines that name a checkpoint or a slim
/// projection are parsed. `None` means there is nothing to archive, or this
/// pass cannot read the journal. The caller then loads it in full, and the
/// normal parser reports a real error. The caller also checks the plan against
/// the loaded records, so a missed line can never strip a record the model
/// needs.
pub(super) fn scan(read: &mut impl BufRead) -> Option<Plan> {
    const CHECKPOINT: &[u8] = b"\"type\":\"context_checkpoint";
    const PROJECTION: &[u8] = b"\"type\":\"pi_session\"";
    let mut line = Vec::with_capacity(64 * 1024);
    let mut latest_checkpoint: Option<(usize, usize)> = None;
    let mut latest_projection: Option<(usize, usize)> = None;
    let mut position = 0usize;
    loop {
        line.clear();
        let bytes = read.read_until(b'\n', &mut line).ok()?;
        if bytes == 0 || line.last() != Some(&b'\n') {
            break;
        }
        let checkpoint_line = contains(&line, CHECKPOINT);
        let projection_line = contains(&line, PROJECTION);
        if !checkpoint_line && !projection_line {
            position += 1;
            continue;
        }
        let light: Light = serde_json::from_slice(&line).ok()?;
        match light.entry.kind.as_deref() {
            Some("context_checkpoint_reset") => latest_checkpoint = None,
            Some("context_checkpoint") => {
                let boundary = usize::try_from(light.entry.active_from?.checked_sub(1)?).ok()?;
                if boundary > 0 {
                    latest_checkpoint = Some((position, boundary));
                }
            }
            Some("pi_session") if position > 0 => {
                // The projection record itself stays live. Every earlier record
                // belongs to the raw history prefix that the projection covers.
                latest_projection = Some((position, position));
            }
            _ => {}
        }
        position += 1;
    }
    let latest_projection = latest_projection.map(|(position, _)| position);
    let (boundary, kind) = match (latest_checkpoint, latest_projection) {
        (Some(checkpoint), Some(projection)) if projection >= checkpoint.0 => {
            (projection, Kind::Projection)
        }
        (Some(checkpoint), _) => (checkpoint.1, Kind::Checkpoint),
        (None, Some(projection)) => (projection, Kind::Projection),
        (None, None) => return None,
    };
    (boundary > 0).then_some(Plan {
        boundary,
        kind,
        latest_projection,
    })
}

/// True for a line that may hold a tool outcome. A cheap test that avoids a
/// parse of every other line.
pub(super) fn is_tool_outcome_line(line: &[u8]) -> bool {
    contains(line, b"\"type\":\"tool_outcome\"")
}

/// True for a line that may hold a slim projection payload.
pub(super) fn is_projection_line(line: &[u8]) -> bool {
    contains(line, b"\"type\":\"pi_session\"")
}

/// Keep only the metadata old projections need: identity, optional header, and
/// context measurement. Older full snapshots are no longer read once a newer
/// projection exists. Returns `None` when there is no payload to remove.
pub(super) fn compact_projection(entry: &Value) -> Option<Value> {
    if entry["type"] != "pi_session" {
        return None;
    }
    let stubbed = entry.get(STUB_KEY) == Some(&Value::Bool(true));
    if !stubbed && !entry["data"]["entries"].is_array() {
        return None;
    }
    let mut kept = small(entry, &["type", "identity", "context_tokens"]);
    if let Some(header) = entry["data"]
        .get("header")
        .filter(|header| !header.is_null())
    {
        let mut data = Map::new();
        data.insert("header".into(), header.clone());
        kept.insert("data".into(), Value::Object(data));
    }
    Some(Value::Object(kept))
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

/// Replace an archived message body with compact kind, role, and call metadata.
/// The original text stays on disk. Usage and small control records remain
/// available to their metadata readers.
pub(super) fn stub(entry: Value) -> Value {
    let kind = entry["type"].as_str().unwrap_or("").to_owned();
    let mut kept = match kind.as_str() {
        "message" | "tool_outcome" => return packed_message(entry),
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
        // An older projection only supplies its identity and, when present,
        // the session header that later delta records reuse. Its compaction
        // payload is no longer read.
        "pi_session" => {
            let mut kept = small(&entry, &["type", "identity", "context_tokens"]);
            if let Some(header) = entry["data"]
                .get("header")
                .filter(|header| !header.is_null())
            {
                let mut data = Map::new();
                data.insert("header".into(), header.clone());
                kept.insert("data".into(), Value::Object(data));
            }
            kept.insert(STUB_KEY.into(), Value::Bool(true));
            return Value::Object(kept);
        }
        _ => return entry,
    };
    kept.insert(STUB_KEY.into(), Value::Bool(true));
    Value::Object(kept)
}

/// Compact in-memory enum: tag, entry kind, role, optional outcome identity,
/// optional request identities. No text or provider payload stays here.
fn packed_message(entry: Value) -> Value {
    if entry["type"] == "tool_outcome" && !entry["id"].is_string() {
        // Preserve the original invalid shape so normal validation rejects it.
        return entry;
    }
    let message = &entry["message"];
    let role = match message["role"].as_str() {
        Some("user") => 0,
        Some("assistant") => 1,
        Some("tool") => 2,
        Some("system") => 3,
        // Unknown roles keep their original data rather than inventing a role.
        _ => return entry,
    };
    let mut fields = vec![
        Value::from(spore_agent::journal::ARCHIVED_TAG),
        Value::from(u8::from(entry["type"] == "tool_outcome")),
        Value::from(role),
    ];
    let calls = message["tool_calls"]
        .as_array()
        .filter(|calls| !calls.is_empty());
    if message["tool_call_id"].is_string() || calls.is_some() {
        fields.push(message["tool_call_id"].clone());
    }
    if let Some(calls) = calls {
        fields.push(Value::Array(
            calls
                .iter()
                .filter_map(|call| call["id"].as_str().map(|id| Value::String(id.into())))
                .collect(),
        ));
    }
    // A legacy outcome can name a different record identity than its message.
    // Retain both: pending-call inspection used both before compact storage.
    if entry["type"] == "tool_outcome" && entry["id"] != message["tool_call_id"] {
        while fields.len() < 5 {
            fields.push(Value::Null);
        }
        fields.push(entry["id"].clone());
    }
    Value::Array(fields)
}

/// The message of a record. A stub keeps only the role and the tool call
/// identities, so a caller that needs pairing reads it here. `None` means the
/// record carries no message.
pub fn message(record: &Value) -> io::Result<Option<Message>> {
    if !matches!(
        spore_agent::journal::kind(record),
        Some("message" | "tool_outcome")
    ) {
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
    let packed = spore_agent::journal::is_archived(record);
    let calls = if packed { &record[4] } else { &record["calls"] };
    let calls = calls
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
        role: spore_agent::journal::role(record)
            .unwrap_or_default()
            .into(),
        text: String::new(),
        tool_calls: calls,
        tool_call_id: if packed { &record[3] } else { &record["call"] }
            .as_str()
            .map(str::to_owned),
        is_error: false,
        images: Vec::new(),
        provider_data: None,
    }))
}

/// True for a record that [`stub`] replaced.
pub fn is_stub(entry: &Value) -> bool {
    spore_agent::journal::is_archived(entry) || entry.get(STUB_KEY) == Some(&Value::Bool(true))
}

pub(super) struct Lite {
    pub records: Vec<Value>,
    pub offsets: Vec<u64>,
    pub durable: u64,
    pub complete: bool,
}

/// Raw history covered by one slim projection, built as its prefix is read.
/// The final count and digest must match the projection record exactly.
#[derive(Default)]
pub(super) struct ProjectionHistory {
    header: Option<Value>,
    messages: Vec<(Option<usize>, Message)>,
}

fn projection_invalid() -> io::Error {
    io::Error::other("invalid slim projection boundary")
}

fn same_source_value(expected: &Value, actual: &Value) -> bool {
    match (expected.as_str(), actual.as_str()) {
        (Some(expected), Some(actual)) => {
            match (
                spore_agent::native::Source::parse(expected),
                spore_agent::native::Source::parse(actual),
            ) {
                (Ok(expected), Ok(actual)) => expected == actual,
                _ => expected == actual,
            }
        }
        _ => expected == actual,
    }
}

fn valid_projection_identity(identity: &Value, header: Option<&Value>) -> bool {
    let Some(object) = identity.as_object().filter(|object| !object.is_empty()) else {
        return false;
    };
    if object
        .get("implementation")
        .is_some_and(|value| value != "rust-pi-v1")
    {
        return false;
    }
    if object
        .get("composition")
        .is_some_and(|value| !value.as_object().is_some_and(|object| !object.is_empty()))
    {
        return false;
    }
    let Some(backend) = header
        .and_then(|header| header.get("agent_backend"))
        .and_then(Value::as_object)
    else {
        return true;
    };
    if let Some(expected) = backend.get("implementation")
        && object.get("implementation") != Some(expected)
    {
        return false;
    }
    let composition = object.get("composition").and_then(Value::as_object);
    for key in std::iter::once("preset").chain(spore_agent::native::PARTS) {
        if let Some(expected) = backend.get(key) {
            let Some(actual) = composition.and_then(|composition| composition.get(key)) else {
                return false;
            };
            if !same_source_value(expected, actual) {
                return false;
            }
        }
    }
    for key in ["spore_version", "pi_version"] {
        if let Some(expected) = backend.get(key) {
            let actual = composition.and_then(|composition| composition.get(key));
            if !(actual == Some(expected) || (expected.is_null() && actual.is_none())) {
                return false;
            }
        }
    }
    true
}

fn rehydrate_images(messages: &mut [Message], images: &Path, session: &str) {
    for message in messages {
        message.images.retain_mut(|image| {
            if !image.data.is_empty() {
                return true;
            }
            let Some(source) = image
                .source
                .clone()
                .filter(|source| source.starts_with(crate::attachments::SESSION_IMAGE_PREFIX))
            else {
                return true;
            };
            let Ok((media_type, bytes)) =
                crate::attachments::session_image_bytes(images, session, &source)
            else {
                return false;
            };
            let Ok(part) = spore_models::ImagePart::new(media_type, &bytes, Some(&source)) else {
                return false;
            };
            *image = part;
            true
        });
    }
}

impl ProjectionHistory {
    pub(super) fn observe(&mut self, index: usize, entry: &Value) -> io::Result<()> {
        if index == 0 && self.header.is_none() {
            self.header = Some(entry.clone());
        }
        let kind = spore_agent::journal::kind(entry);
        if matches!(
            kind,
            Some("context_checkpoint" | "context_checkpoint_reset")
        ) {
            return Err(projection_invalid());
        }
        if entry["type"] == "prompt_withdrawn" {
            let prompt_id = entry["prompt_id"]
                .as_u64()
                .and_then(|id| usize::try_from(id.checked_sub(1)?).ok())
                .ok_or_else(projection_invalid)?;
            let Some(position) = self
                .messages
                .iter()
                .rposition(|(source, _)| *source == Some(prompt_id))
            else {
                return Err(projection_invalid());
            };
            self.messages.remove(position);
            return Ok(());
        }
        if entry["type"] == "tool_reconciliation" {
            let message = crate::recovery::message(entry)?;
            self.messages.push((None, message));
            return Ok(());
        }
        if kind == Some("steering") {
            let text = entry["text"].as_str().ok_or_else(projection_invalid)?;
            let message = self
                .messages
                .iter_mut()
                .rev()
                .map(|(_, message)| message)
                .find(|message| message.role == "user")
                .ok_or_else(projection_invalid)?;
            spore_agent::steering::append(message, text);
            return Ok(());
        }
        if spore_agent::continuation::is_continuation(entry) {
            let message = spore_agent::continuation::message(entry)?;
            self.messages.push((None, message));
            return Ok(());
        }
        if matches!(kind, Some("message" | "tool_outcome")) {
            let message = Message::deserialize(&entry["message"]).map_err(io::Error::other)?;
            self.messages.push((Some(index), message));
        }
        Ok(())
    }

    pub(super) fn history_digest(
        &self,
        images: Option<(&Path, &str)>,
    ) -> io::Result<(u64, String)> {
        let mut messages: Vec<Message> = self
            .messages
            .iter()
            .map(|(_, message)| message.clone())
            .collect();
        if let Some((images, session)) = images {
            rehydrate_images(&mut messages, images, session);
        }
        let digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&messages).map_err(io::Error::other)?)
        );
        Ok((messages.len() as u64, digest))
    }

    fn validate(self, candidate: &Value, images: Option<(&Path, &str)>) -> io::Result<()> {
        if candidate["type"] != "pi_session"
            || !candidate["data"]["entries"].is_array()
            || candidate["data"]
                .get("header")
                .is_some_and(|header| header["type"] != "session")
            || !valid_projection_identity(&candidate["identity"], self.header.as_ref())
        {
            return Err(projection_invalid());
        }
        let count = candidate["history_count"]
            .as_u64()
            .ok_or_else(projection_invalid)?;
        let hash = candidate["history_sha256"]
            .as_str()
            .filter(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or_else(projection_invalid)?;
        let (actual_count, digest) = self.history_digest(images)?;
        if actual_count != count || digest != hash {
            return Err(projection_invalid());
        }
        Ok(())
    }
}

/// Parse a journal one line at a time. Records before the boundary become
/// stubs as they arrive. The chain checks match the full parser. A slim
/// projection boundary is kept only when its identity, history count, and
/// history hash match the original records before it.
pub(super) fn parse(read: &mut impl BufRead, plan: &Plan) -> io::Result<Lite> {
    parse_with(read, plan, None)
}

pub(super) fn parse_with(
    read: &mut impl BufRead,
    plan: &Plan,
    images: Option<(&Path, &str)>,
) -> io::Result<Lite> {
    let mut records = Vec::new();
    let mut offsets = Vec::new();
    let mut durable = 0u64;
    let mut line = Vec::with_capacity(64 * 1024);
    let mut projection = (plan.kind == Kind::Projection).then(ProjectionHistory::default);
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
        let position = records.len();
        if record.version != 1
            || record.id != position + 1
            || record.parent != position.checked_sub(1).map(|i| i + 1)
        {
            return Err(io::Error::other(
                "unsupported version or corrupt session chain",
            ));
        }
        super::ensure_durable_entry(&record.entry)?;
        if let Some(history) = projection.as_mut() {
            if position < plan.boundary {
                history.observe(position, &record.entry)?;
            } else if position == plan.boundary {
                projection
                    .take()
                    .expect("projection history")
                    .validate(&record.entry, images)?;
            }
        }
        offsets.push(durable);
        records.push(if position < plan.boundary {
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
            super::ensure_durable_entry(&record.entry)?;
            records.push(record.entry);
        }
        Ok(records)
    }
}
