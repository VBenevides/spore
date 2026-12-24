//! Bounded display-only journal reads. Never changes model context or effects.
use serde_json::{Value, json};
use spore_harness::sessions::ArchiveReader;
use std::collections::HashMap;

const PAGE_CHUNK_CHARS: usize = 24_000;
#[cfg(test)]
pub fn read(
    records: &[Value],
    cursor: Option<usize>,
    direction: i8,
    offset: usize,
    tail: bool,
) -> Result<Value, String> {
    read_archived(records, None, cursor, direction, offset, tail)
}

/// What a page request needs from the whole journal.
struct Index {
    pages: Vec<spore_protocol::Page>,
    bounds: Vec<(usize, usize, bool)>,
    timers: Vec<(Option<u64>, spore_protocol::timer::TimerTokens)>,
}

impl Index {
    fn build(records: &[Value], archive: Option<&ArchiveReader>) -> Result<Self, String> {
        spore_harness::pages::validate_metadata_with_archive(records, archive)
            .map_err(|error| format!("invalid display metadata: {error}"))?;
        Ok(Self {
            pages: spore_harness::pages::index_with_archive(records, archive),
            bounds: spore_harness::pages::page_bounds(records),
            timers: spore_harness::pages::page_timers(records)
                .map_err(|error| format!("invalid interaction metadata: {error}"))?,
        })
    }

    /// The page that a cursor and a direction name.
    fn page(&self, cursor: Option<usize>, direction: i8) -> Result<usize, String> {
        let latest = self
            .bounds
            .len()
            .checked_sub(1)
            .ok_or("no interactions yet")?;
        let index = match direction {
            -1 => cursor.unwrap_or(latest).saturating_sub(1),
            1 => cursor.unwrap_or(latest).saturating_add(1).min(latest),
            _ => cursor.unwrap_or(latest),
        };
        if index > latest {
            return Err("interaction does not exist".into());
        }
        Ok(index)
    }

    /// Render the records of one page.
    fn render(&self, index: usize, page_records: &[Value]) -> Vec<Piece> {
        let (elapsed_ms, tokens) = self.timers[index];
        let context = PieceContext {
            page_records,
            links: Links::new(page_records),
            prompt_id: self.pages[index].prompt_id,
            elapsed_ms,
            tokens,
        };
        page_records
            .iter()
            .enumerate()
            .flat_map(|(position, record)| record_pieces(&context, position, record))
            .collect()
    }

    fn reply(
        &self,
        index: usize,
        pieces: &[Piece],
        offset: usize,
        tail: bool,
    ) -> Result<Value, String> {
        let latest = self.bounds.len() - 1;
        let page = &self.pages[index];
        let window = chunk_pieces(pieces, offset, tail)?;
        let next_offset = window.more.then_some(window.start_offset + window.count);
        Ok(
            json!({"elapsed_ms":self.timers[index].0,"prompt_id":page.prompt_id,"total":self.pages.len(),"favorite":page.favorite,"archived":page.archived,"detached":self.bounds[index].2,"index":index,"previous":index.checked_sub(1),"next":(index<latest).then_some(index+1),"latest":latest,"offset":window.start_offset,"next_offset":next_offset,"text":window.text,"blocks":window.blocks}),
        )
    }
}

/// The records of one page, with archived originals read back from disk.
fn page_records<'a>(
    records: &'a [Value],
    archive: Option<&ArchiveReader>,
    start: usize,
    end: usize,
) -> Result<std::borrow::Cow<'a, [Value]>, String> {
    match archive {
        Some(archive) if start < archive.archived() => {
            let cut = end.min(archive.archived());
            let mut page = archive.read(start, cut).map_err(archived_error)?;
            page.extend_from_slice(&records[cut..end]);
            Ok(page.into())
        }
        _ => Ok(records[start..end].into()),
    }
}

fn archived_error(error: std::io::Error) -> String {
    format!("the archived page could not be read: {error}")
}

fn check_cursor(direction: i8, offset: usize) -> Result<(), String> {
    if ![-1, 0, 1].contains(&direction) || offset > 32 * 1024 * 1024 {
        return Err("invalid history cursor".into());
    }
    Ok(())
}

/// Read one page. Archived records may be stubs in `records`. The archive reader
/// then supplies the original records of the page, and the server frees them
/// when the reply is built.
pub fn read_archived(
    records: &[Value],
    archive: Option<&ArchiveReader>,
    cursor: Option<usize>,
    direction: i8,
    offset: usize,
    tail: bool,
) -> Result<Value, String> {
    check_cursor(direction, offset)?;
    let journal = Index::build(records, archive)?;
    let index = journal.page(cursor, direction)?;
    let (start, end, _) = journal.bounds[index];
    let page = page_records(records, archive, start, end)?;
    journal.reply(index, &journal.render(index, &page), offset, tail)
}

/// Identifies one state of one journal file.
#[derive(Clone, PartialEq)]
pub struct Key {
    session: String,
    file: (u64, u64, u64, i64, i64),
    /// Records the application lends. `None` for a read from disk.
    records: Option<usize>,
}

impl Key {
    /// `None` means that the journal cannot be identified, so nothing is kept.
    pub fn new(state_dir: &str, session: &str, records: Option<usize>) -> Option<Self> {
        let path = spore_harness::state::session_path(std::path::Path::new(state_dir), session);
        let data = std::fs::symlink_metadata(path).ok()?;
        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::MetadataExt;
            (
                data.dev(),
                data.ino(),
                data.len(),
                data.mtime(),
                data.mtime_nsec(),
            )
        };
        #[cfg(not(unix))]
        let file = {
            let modified = data
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?;
            (
                0,
                0,
                data.len(),
                modified.as_secs() as i64,
                i64::from(modified.subsec_nanos()),
            )
        };
        Some(Self {
            session: session.to_owned(),
            file,
            records,
        })
    }
}

/// Keeps the index of the last journal and the last rendered page, so that
/// further requests for an unchanged journal parse at most one page.
#[derive(Default)]
pub struct Reader {
    kept: Option<Kept>,
}

struct Kept {
    key: Key,
    journal: Index,
    /// Record positions of a journal that was read from disk.
    disk: Option<ArchiveReader>,
    page: Option<(usize, Vec<Piece>)>,
}

/// Records that the application lends, or that were just read from disk.
pub type Records<'a> = (std::borrow::Cow<'a, [Value]>, Option<ArchiveReader>);

/// The cursor, direction, offset and tail flag of one request.
pub type Cursor = (Option<usize>, i8, usize, bool);

impl Reader {
    /// `load` gives all records. It runs only when the journal changed.
    /// Returns the reply and whether a copy of the journal was parsed.
    pub fn read<'a>(
        &mut self,
        key: Option<Key>,
        lent: Option<Records<'a>>,
        load: impl FnOnce() -> Result<Records<'a>, String>,
        state_dir: &str,
        (cursor, direction, offset, tail): Cursor,
    ) -> (Result<Value, String>, bool) {
        if let Err(error) = check_cursor(direction, offset) {
            return (Err(error), false);
        }
        if let Some(kept) = &mut self.kept
            && Some(&kept.key) == key.as_ref()
            && let Some(reply) = kept.reply(lent.as_ref(), (cursor, direction, offset, tail))
        {
            return (reply, false);
        }
        self.kept = None;
        let owned = lent.is_none();
        let (records, archive) = match lent.map_or_else(load, Ok) {
            Ok(found) => found,
            Err(error) => return (Err(error), false),
        };
        let journal = match Index::build(&records, archive.as_ref()) {
            Ok(journal) => journal,
            Err(error) => return (Err(error), owned),
        };
        let disk = key.as_ref().filter(|_| owned).and_then(|key| {
            let state_dir = std::path::Path::new(state_dir);
            spore_harness::sessions::record_index(state_dir, &key.session, records.len()).ok()
        });
        let reply = journal.page(cursor, direction).and_then(|index| {
            let (start, end, _) = journal.bounds[index];
            let page = page_records(&records, archive.as_ref(), start, end)?;
            let pieces = journal.render(index, &page);
            let reply = journal.reply(index, &pieces, offset, tail);
            Ok((index, pieces, reply))
        });
        let (page, reply) = match reply {
            Ok((index, pieces, reply)) => (Some((index, pieces)), reply),
            Err(error) => (None, Err(error)),
        };
        if let Some(key) = key {
            self.kept = Some(Kept {
                key,
                journal,
                disk,
                page,
            });
        }
        (reply, owned)
    }
}

impl Kept {
    /// Answer from the kept state. `None` means that all records are needed.
    fn reply(
        &mut self,
        lent: Option<&Records<'_>>,
        (cursor, direction, offset, tail): Cursor,
    ) -> Option<Result<Value, String>> {
        let index = match self.journal.page(cursor, direction) {
            Ok(index) => index,
            Err(error) => return Some(Err(error)),
        };
        if self.page.as_ref().is_none_or(|(kept, _)| *kept != index) {
            let (start, end, _) = self.journal.bounds[index];
            let page = match lent {
                Some((records, archive)) => page_records(records, archive.as_ref(), start, end),
                None => self
                    .disk
                    .as_ref()?
                    .read(start, end)
                    .map(Into::into)
                    .map_err(archived_error),
            };
            match page {
                Ok(page) => self.page = Some((index, self.journal.render(index, &page))),
                Err(error) => return Some(Err(error)),
            }
        }
        let (_, pieces) = self.page.as_ref()?;
        Some(self.journal.reply(index, pieces, offset, tail))
    }
}

/// One window of display text and its blocks.
struct Window {
    text: String,
    blocks: Vec<Value>,
    count: usize,
    more: bool,
    start_offset: usize,
}

fn block_kind(header: &str) -> &'static str {
    if header == "USER" || header == "USER STEERING" {
        "user"
    } else if header == "ERROR" || header.starts_with("ERROR ") {
        "error"
    } else if header == "[request-timer]" {
        "timer"
    } else if header == "SKILL" || header.starts_with("SKILL ") {
        "skill"
    } else if header == "THINKING" {
        "thinking"
    } else if header.starts_with("TOOL") {
        "tool"
    } else {
        "assistant"
    }
}

/// Remove the role header from the first block of a window, and the trailing
/// separators from a skill block.
fn clean_body(mut body: String, header: &str, kind: &str, at_start: bool) -> String {
    if at_start
        && !header.starts_with("TOOL ")
        && !header.starts_with("ERROR ")
        && !header.starts_with("SKILL ")
    {
        body = body
            .strip_prefix(&format!("{header}\n"))
            .unwrap_or(&body)
            .to_owned();
    }
    if kind == "skill" {
        // The replay block is the same shape as a live skill entry: name,
        // newline, verified body. Block separators are not body.
        body = body.trim_end_matches(&['\n', '\r'][..]).to_owned();
    }
    body
}

/// Cut the pieces into one window of at most `PAGE_CHUNK_CHARS` characters.
fn chunk_pieces(pieces: &[Piece], offset: usize, tail: bool) -> Result<Window, String> {
    let total: usize = pieces.iter().map(|(piece, _)| piece.chars().count()).sum();
    let mut remaining = if tail {
        total.saturating_sub(PAGE_CHUNK_CHARS)
    } else {
        offset
    };
    let start_offset = remaining;
    let mut window = Window {
        text: String::new(),
        blocks: Vec::new(),
        count: 0,
        more: false,
        start_offset,
    };
    for (piece, images) in pieces {
        let at_start = remaining == 0;
        let header = piece.lines().next().unwrap_or("");
        let kind = block_kind(header);
        // A completed timer is one atomic display block at the page end.
        if kind == "timer"
            && remaining == 0
            && window.count > 0
            && piece.chars().count() > PAGE_CHUNK_CHARS - window.count
        {
            window.more = true;
            break;
        }
        let body = take_chars(piece, &mut remaining, &mut window);
        push_block(&mut window, body, images, header, kind, at_start);
        if window.more {
            break;
        }
    }
    if remaining > 0 {
        return Err("history offset is beyond the page".into());
    }
    Ok(window)
}

fn push_block(
    window: &mut Window,
    body: String,
    images: &[String],
    header: &str,
    kind: &str,
    at_start: bool,
) {
    if body.is_empty() {
        return;
    }
    let body = clean_body(body, header, kind, at_start);
    if body.is_empty() {
        return;
    }
    window.blocks.push(if images.is_empty() {
        json!({"kind":kind,"text":body})
    } else {
        json!({"kind":kind,"text":body,"images":images})
    });
}

/// Copy the characters of a piece into the window. The first `remaining`
/// characters are skipped. Sets `more` when the window is full.
fn take_chars(piece: &str, remaining: &mut usize, window: &mut Window) -> String {
    let mut body = String::new();
    for c in piece.chars() {
        if *remaining > 0 {
            *remaining -= 1;
            continue;
        }
        if window.count == PAGE_CHUNK_CHARS || window.blocks.len() == 128 {
            window.more = true;
            break;
        }
        window.text.push(c);
        body.push(c);
        window.count += 1;
    }
    body
}

/// What `record_pieces` needs to know about the page that holds a record.
struct PieceContext<'a> {
    page_records: &'a [Value],
    links: Links<'a>,
    prompt_id: u64,
    elapsed_ms: Option<u64>,
    tokens: spore_protocol::timer::TimerTokens,
}

type Piece = (String, Vec<String>);

/// The records of each tool call on a page, found once.
#[derive(Default)]
struct Links<'a> {
    /// Call arguments by identity, with the record that proposed them.
    calls: HashMap<&'a str, Vec<(usize, &'a Value)>>,
    intents: HashMap<&'a str, usize>,
    outcomes: HashMap<&'a str, Vec<usize>>,
}

impl<'a> Links<'a> {
    fn new(records: &'a [Value]) -> Self {
        let mut links = Self::default();
        for (position, record) in records.iter().enumerate() {
            if let Some(calls) = record["message"]["tool_calls"].as_array() {
                for call in calls {
                    let Some(id) = call["id"].as_str() else {
                        continue;
                    };
                    let found = links.calls.entry(id).or_default();
                    if found.last().is_none_or(|(at, _)| *at != position) {
                        found.push((position, &call["arguments"]));
                    }
                }
            }
            let Some(id) = record["id"].as_str() else {
                continue;
            };
            match record["type"].as_str() {
                Some("tool_intent") => {
                    links.intents.entry(id).or_insert(position);
                }
                Some("tool_outcome") => links.outcomes.entry(id).or_default().push(position),
                _ => {}
            }
        }
        links
    }

    /// The arguments of the nearest earlier proposal.
    fn arguments(&self, id: &str, before: usize) -> Option<&'a Value> {
        let found = self.calls.get(id)?;
        let end = found.partition_point(|(at, _)| *at < before);
        Some(found[..end].last()?.1)
    }

    fn outcome(&self, id: &str, after: usize) -> Option<usize> {
        let found = self.outcomes.get(id)?;
        found.get(found.partition_point(|at| *at <= after)).copied()
    }
}

/// Display pieces of one journal record. A record that is not shown gives none.
fn record_pieces(context: &PieceContext<'_>, position: usize, record: &Value) -> Vec<Piece> {
    let text_of = |key: &str| record[key].as_str().unwrap_or("");
    let plain = |text: String| vec![(text, Vec::new())];
    let kind = record["type"].as_str().unwrap_or("");
    if kind == "tool_outcome"
        && record["id"]
            .as_str()
            .and_then(|id| context.links.intents.get(id))
            .is_some_and(|intent| *intent < position)
    {
        return Vec::new();
    }
    if let Some(message) = record.get("message") {
        return message_pieces(message);
    }
    match kind {
        "btw_pending" => {
            // A completed exchange already contains its prompt. Pending or
            // interrupted exchanges still display the question immediately.
            let completed = context.page_records[position + 1..]
                .iter()
                .take_while(|record| record["type"] != "btw_pending")
                .any(|record| record["type"] == "btw_message");
            if completed {
                Vec::new()
            } else {
                plain(format!("USER\n{}\n\n", text_of("prompt")))
            }
        }
        "btw_message" => vec![
            (format!("USER\n{}\n\n", text_of("prompt")), Vec::new()),
            (format!("ASSISTANT\n{}\n\n", text_of("reply")), Vec::new()),
        ],
        "tool_intent" => tool_pieces(context, position, record),
        "reasoning" => plain(format!("THINKING\n{}\n\n", text_of("text"))),
        "tool_reconciliation" => plain(format!(
            "TOOL RECONCILIATION\nUser-reported {} for tool {}. No replay.\n{}\n\n",
            record["decision"].as_str().unwrap_or("unknown"),
            record["tool_id"].as_str().unwrap_or("unknown"),
            text_of("evidence")
        )),
        "steering" => plain(format!("USER STEERING\n{}\n\n", text_of("text"))),
        "continuation" => plain(format!("CONTINUATION\n{}\n\n", text_of("text"))),
        "interaction_timing" if record["prompt_id"] == context.prompt_id => context
            .elapsed_ms
            .map(|ms| {
                (
                    format!(
                        "[request-timer]\n{}\n\n",
                        spore_protocol::timer::body(ms, context.tokens)
                    ),
                    Vec::new(),
                )
            })
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

/// Pieces of a stored message. Skill envelopes split off a user message.
fn message_pieces(message: &Value) -> Vec<Piece> {
    let role = if message["is_error"] == true {
        "ERROR"
    } else {
        match message["role"].as_str().unwrap_or("") {
            "user" => "USER",
            "tool" => "TOOL RESULT",
            _ => "ASSISTANT",
        }
    };
    let images = message_images(message);
    let text = message["text"].as_str().unwrap_or("");
    if role != "USER" {
        return vec![(format!("{role}\n{text}\n\n"), images)];
    }
    let mut pieces: Vec<Piece> = user_pieces(text)
        .into_iter()
        .map(|piece| (piece, Vec::new()))
        .collect();
    // Attachments belong to the visible user text. Skill envelopes share the
    // message but never own the image.
    if let Some(index) = pieces
        .iter()
        .rposition(|(piece, _)| piece.starts_with("USER\n"))
        .or_else(|| pieces.len().checked_sub(1))
    {
        pieces[index].1 = images;
    }
    pieces
}

/// The display block of one tool call with its outcome, when the page has one.
fn tool_pieces(context: &PieceContext<'_>, position: usize, record: &Value) -> Vec<Piece> {
    let id = record["id"].as_str().unwrap_or("");
    let args = context.links.arguments(id, position);
    let name = record["name"].as_str().unwrap_or("tool");
    let outcome = context
        .links
        .outcome(id, position)
        .map(|at| &context.page_records[at]);
    let outcome_text = outcome
        .and_then(|r| r["message"]["text"].as_str())
        .unwrap_or("");
    let status = outcome.map_or("running", |r| {
        if r["message"]["is_error"] == true {
            "failed"
        } else {
            "completed"
        }
    });
    let preview = if matches!(name, "write" | "edit") {
        args.and_then(|args| spore_protocol::preview::tool_preview(name, args))
    } else {
        None
    };
    let text = match preview {
        Some(preview) => preview_text(name, status, outcome_text, preview),
        None => {
            let detail = args.map(tool_detail).unwrap_or_default();
            let lead = if status == "failed" {
                "ERROR\n"
            } else {
                "TOOL "
            };
            format!("{lead}{name}{detail} · {status}\n{outcome_text}\n\n")
        }
    };
    vec![(
        text,
        outcome.map_or_else(Vec::new, |r| message_images(&r["message"])),
    )]
}

/// The command or path that follows a tool name.
fn tool_detail(arguments: &Value) -> String {
    arguments["command"]
        .as_str()
        .map(|command| format!(" $ {command}"))
        .or_else(|| arguments["path"].as_str().map(|path| format!(" {path}")))
        .unwrap_or_default()
}

/// A write or edit preview with its final status and line numbers.
fn preview_text(name: &str, status: &str, outcome_text: &str, mut preview: String) -> String {
    preview = preview.replacen(" · running", &format!(" · {status}"), 1);
    if name == "edit"
        && status == "completed"
        && let Some(ranges) = spore_protocol::preview::match_ranges(outcome_text)
    {
        preview = spore_protocol::preview::number_preview(&preview, &ranges);
    }
    if status == "failed" {
        spore_protocol::preview::append_error_output(&mut preview, outcome_text);
    }
    format!(
        "{} {}\n\n",
        if status == "failed" { "ERROR" } else { "TOOL" },
        clip_preview(preview)
    )
}

/// Keep a reconstructed write/edit preview within one page chunk. The cut stays
/// on a character boundary and the truncation marker is not part of the limit.
fn clip_preview(mut preview: String) -> String {
    const MAX_PREVIEW_CHARS: usize = 12_000;
    let Some((cut, _)) = preview.char_indices().nth(MAX_PREVIEW_CHARS) else {
        return preview;
    };
    preview.truncate(cut);
    preview.push_str("\n… preview truncated");
    preview
}

/// Workspace-relative attachment labels stored with a message. Absolute host
/// paths, control characters and parent traversal are never shown or returned.
fn message_images(message: &Value) -> Vec<String> {
    message["images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|image| image["source"].as_str())
        .filter(|source| {
            !source.is_empty()
                && source.len() <= 1024
                && !source.chars().any(char::is_control)
                && !source.starts_with('/')
                && !source.split('/').any(|part| part == "..")
        })
        .take(spore_models::MAX_IMAGES_PER_MESSAGE)
        .map(str::to_owned)
        .collect()
}

/// Split a stored user message into host-injected skill envelopes and the
/// remaining user text. The envelope is display-only: tags, hashes, and
/// frontmatter never reach the rendered block.
/// Read the body of a skill envelope after its opening line. `Err` carries the
/// consumed lines of an unterminated envelope.
fn skill_body<'a>(lines: &mut std::str::Lines<'a>) -> Result<String, Vec<&'a str>> {
    let mut body = Vec::new();
    for line in lines.by_ref() {
        if line.trim() == "</skill>" {
            return Ok(body.join("\n").trim_matches('\n').to_owned());
        }
        body.push(line);
    }
    Err(body)
}

/// The skill name of an opening envelope line, when it is valid.
fn skill_name(trimmed: &str) -> Option<String> {
    if !trimmed.starts_with("<skill ") {
        return None;
    }
    // Location is provenance only; the rendered block matches a live skill
    // entry: name then verified body.
    attribute(trimmed, "location")?;
    attribute(trimmed, "name").filter(|name| valid_skill_name(name))
}

fn user_pieces(text: &str) -> Vec<String> {
    let mut skills = Vec::new();
    let mut remainder = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let Some(name) = skill_name(line.trim()) else {
            remainder.push(line);
            continue;
        };
        match skill_body(&mut lines) {
            Ok(body) => skills.push(format!("SKILL {name}\n{body}\n\n")),
            Err(body) => {
                // An unterminated envelope is ordinary user text.
                remainder.push(line);
                remainder.extend(body);
                break;
            }
        }
    }
    let remainder = remainder.join("\n");
    let remainder = remainder.trim();
    if !remainder.is_empty() {
        skills.push(format!("USER\n{remainder}\n\n"));
    }
    if skills.is_empty() {
        vec![format!("USER\n{text}\n\n")]
    } else {
        skills
    }
}

fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn attribute(line: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=\"");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(unescape_attr(&rest[..end]))
}

fn unescape_attr(value: &str) -> String {
    value
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[cfg(test)]
pub fn favorite(records: &[Value], prompt_id: Option<u64>, direction: i8) -> Result<Value, String> {
    favorite_archived(records, None, prompt_id, direction)
}

/// Move to a favorite page. Archived records may be stubs in `records`, and the
/// archive reader then supplies the originals of the page it shows.
pub fn favorite_archived(
    records: &[Value],
    archive: Option<&spore_harness::sessions::ArchiveReader>,
    prompt_id: Option<u64>,
    direction: i8,
) -> Result<Value, String> {
    if !matches!(direction, -1 | 1) {
        return Err("favorite direction must be -1 or 1".into());
    }
    spore_harness::pages::validate_metadata_with_archive(records, archive)
        .map_err(|error| format!("invalid display metadata: {error}"))?;
    let pages = spore_harness::pages::index_with_archive(records, archive);
    let from = match prompt_id {
        Some(id) => Some(
            pages
                .iter()
                .find(|p| p.prompt_id == id)
                .ok_or("unknown prompt identity")?
                .index,
        ),
        None => None,
    };
    let favorites = pages.iter().filter(|p| p.favorite).collect::<Vec<_>>();
    let target = if direction > 0 {
        favorites
            .iter()
            .find(|p| from.is_none_or(|i| p.index > i))
            .or_else(|| favorites.first())
    } else {
        favorites
            .iter()
            .rev()
            .find(|p| from.is_none_or(|i| p.index < i))
            .or_else(|| favorites.last())
    };
    let target = target.ok_or("No favorite pages in this session.")?;
    let mut result = read_archived(records, archive, Some(target.index), 0, 0, true)?;
    if Some(target.index) == from {
        result["notice"] = json!("No other favorite page in this direction.");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_page(calls: usize) -> Vec<Value> {
        let mut records = vec![json!({"type":"message","message":{"role":"user","text":"work"}})];
        for call in 0..calls {
            let id = format!("c{call}");
            records.push(json!({"type":"message","message":{"role":"assistant","text":"","tool_calls":[{"id":id,"name":"read","arguments":{"path":format!("file-{call}")}}]}}));
            records.push(json!({"type":"tool_intent","id":id,"name":"read"}));
            records.push(json!({"type":"tool_outcome","id":id,"message":{"role":"tool","text":format!("result-{call}"),"tool_call_id":id}}));
        }
        records
    }

    fn fastest_tail(records: &[Value]) -> std::time::Duration {
        (0..5)
            .map(|_| {
                let started = std::time::Instant::now();
                read(records, None, 0, 0, true).unwrap();
                started.elapsed()
            })
            .min()
            .unwrap()
    }

    #[test]
    fn a_page_with_many_tool_calls_grows_about_linearly() {
        let (small, large) = (tool_page(100), tool_page(1000));
        let mut reply = read(&large, None, 0, 0, false).unwrap();
        while let Some(next) = reply["next_offset"].as_u64() {
            reply = read(&large, None, 0, next as usize, false).unwrap();
        }
        assert!(
            reply["text"]
                .as_str()
                .unwrap()
                .contains("read file-999 · completed\nresult-999")
        );
        // Ten times the calls. A search per call would take about 100 times as long.
        assert!(fastest_tail(&large) < fastest_tail(&small) * 40);
    }

    #[test]
    fn kept_replies_match_fresh_reads_and_show_new_records() {
        let mut records = tool_page(1000);
        let mut reader = Reader::default();
        let key = |records: &[Value]| {
            Some(Key {
                session: "s".into(),
                file: (0, 0, records.len() as u64, 0, 0),
                records: Some(records.len()),
            })
        };
        let kept = |reader: &mut Reader, records: &[Value], cursor| {
            let lent: Records = (records.into(), None);
            reader
                .read(key(records), Some(lent), || unreachable!(), "", cursor)
                .0
        };
        let first = kept(&mut reader, &records, (None, 0, 0, false)).unwrap();
        let next = first["next_offset"].as_u64().unwrap() as usize;
        for cursor in [
            (None, 0, 0, false),
            (None, 0, next, false),
            (Some(0), 0, 0, true),
            (None, 0, 30_000_000, false),
        ] {
            let (index, direction, offset, tail) = cursor;
            assert_eq!(
                kept(&mut reader, &records, cursor),
                read(&records, index, direction, offset, tail)
            );
        }
        assert_eq!(
            kept(&mut reader, &records, (None, 0, 30_000_000, false)).unwrap_err(),
            "history offset is beyond the page"
        );
        records.push(json!({"type":"message","message":{"role":"user","text":"newest"}}));
        let grown = kept(&mut reader, &records, (None, 0, 0, false)).unwrap();
        assert_eq!(grown["total"], 2);
        assert!(grown["text"].as_str().unwrap().contains("newest"));
    }

    #[cfg(unix)]
    #[test]
    fn an_unchanged_journal_on_disk_is_parsed_once() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let state_dir = root.path().to_str().unwrap().to_owned();
        let path = spore_harness::state::session_path(root.path(), "s");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut records = Vec::new();
        for n in 0..3 {
            records.push(
                json!({"type":"message","message":{"role":"user","text":format!("prompt {n}")}}),
            );
        }
        let write = |records: &[Value]| {
            let text: String = records
                .iter()
                .enumerate()
                .map(|(i, entry)| {
                    let parent = (i > 0).then_some(i);
                    format!(
                        "{}\n",
                        json!({"version":1,"id":i+1,"parent":parent,"entry":entry})
                    )
                })
                .collect();
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        write(&records);
        let mut reader = Reader::default();
        let loads = std::cell::Cell::new(0);
        let mut page = |records: &[Value], index| {
            let load = || {
                loads.set(loads.get() + 1);
                Ok((records.to_vec().into(), None))
            };
            let key = Key::new(&state_dir, "s", None);
            assert!(key.is_some());
            reader
                .read(key, None, load, &state_dir, (Some(index), 0, 0, false))
                .0
                .unwrap()["text"]
                .clone()
        };
        assert_eq!(page(&records, 2), "USER\nprompt 2\n\n");
        assert_eq!(page(&records, 0), "USER\nprompt 0\n\n");
        assert_eq!(loads.get(), 1);
        records.push(json!({"type":"message","message":{"role":"user","text":"prompt 3"}}));
        write(&records);
        assert_eq!(page(&records, 3), "USER\nprompt 3\n\n");
        assert_eq!(loads.get(), 2);
    }
    #[test]
    fn journal_pages_are_bounded_and_keep_tool_outcomes() {
        let records = vec![
            json!({"type":"message","message":{"role":"user","text":"first"}}),
            json!({"type":"tool_intent","id":"read-call","name":"read"}),
            json!({"type":"tool_outcome","id":"read-call","message":{"role":"tool","text":"result","tool_call_id":"read-call"}}),
            json!({"type":"message","message":{"role":"user","text":"界".repeat(30_000)}}),
        ];
        let old = read(&records, None, -1, 0, false).unwrap();
        assert!(old["text"].as_str().unwrap().contains("result"));
        assert_eq!(old["index"], 0);
        let latest = read(&records, None, 0, 0, false).unwrap();
        assert!(latest["text"].as_str().unwrap().chars().count() <= PAGE_CHUNK_CHARS);
        assert!(latest["next_offset"].is_number());
        assert_eq!(latest["prompt_id"], 4);
        assert_eq!(latest["total"], 2);
        assert!(latest["archived"].is_null());
        let tail = read(&records, Some(1), 0, PAGE_CHUNK_CHARS, false).unwrap();
        assert!(tail["text"].as_str().unwrap().contains('界'));
        assert_eq!(tail["prompt_id"], latest["prompt_id"]);
        assert_eq!(tail["total"], latest["total"]);
        assert!(read(&records, Some(8), 0, 0, false).is_err());
    }
    #[test]
    fn tail_reads_start_at_the_final_chunk_without_a_next_offset() {
        let answer = "final assistant answer";
        let records = vec![
            json!({"type":"message","message":{"role":"user","text":"x".repeat(PAGE_CHUNK_CHARS)}}),
            json!({"type":"message","message":{"role":"assistant","text":answer}}),
        ];
        let first = read(&records, None, 0, 0, false).unwrap();
        let next = first["next_offset"].as_u64().unwrap() as usize;
        let last = read(&records, None, 0, next, false).unwrap();
        assert!(last["next_offset"].is_null());
        let total = first["text"].as_str().unwrap().chars().count()
            + last["text"].as_str().unwrap().chars().count();

        let tail = read(&records, None, 0, 0, true).unwrap();
        let text = tail["text"].as_str().unwrap();
        let offset = tail["offset"].as_u64().unwrap() as usize;
        assert!(text.contains(answer), "{text:?}");
        assert!(offset > 0);
        assert!(tail["next_offset"].is_null());
        assert_eq!(offset + text.chars().count(), total);
    }

    #[test]
    fn detached_btw_pages_are_navigable_but_never_join_adjacent_pages() {
        let records = vec![
            json!({"type":"message","message":{"role":"user","text":"first prompt"}}),
            json!({"type":"message","message":{"role":"assistant","text":"first answer"}}),
            json!({"type":"btw_message","prompt":"side q","reply":"side a"}),
            json!({"type":"message","message":{"role":"user","text":"second prompt"}}),
            json!({"type":"message","message":{"role":"assistant","text":"second answer"}}),
        ];
        let first = read(&records, Some(0), 0, 0, false).unwrap();
        assert_eq!(first["total"], 3);
        assert_eq!(first["index"], 0);
        assert_eq!(first["previous"], Value::Null);
        assert_eq!(first["next"], 1);
        let first_text = first["text"].as_str().unwrap();
        assert!(!first_text.contains("side q"));
        assert!(!first_text.contains("side a"));

        let detached = read(&records, Some(1), 0, 0, false).unwrap();
        assert_eq!(detached["detached"], true);
        assert_eq!(detached["index"], 1);
        assert_eq!(detached["prompt_id"], 3);
        assert_eq!(detached["total"], 3);
        assert_eq!(detached["latest"], 2);
        assert_eq!(detached["previous"], 0);
        assert_eq!(detached["next"], 2);
        assert_eq!(detached["elapsed_ms"], Value::Null);
        assert_eq!(
            detached["blocks"],
            json!([
                {"kind":"user","text":"side q\n\n"},
                {"kind":"assistant","text":"side a\n\n"},
            ])
        );
    }

    #[test]
    fn detached_thread_renders_every_exchange_in_one_page() {
        let records = vec![
            json!({"type":"message","message":{"role":"user","text":"first prompt"}}),
            json!({"type":"message","message":{"role":"assistant","text":"first answer"}}),
            json!({"type":"btw_message","prompt":"side q1","reply":"side a1"}),
            json!({"type":"btw_message","prompt":"side q2","reply":"side a2"}),
        ];
        let page = read(&records, Some(1), 0, 0, false).unwrap();
        assert_eq!(page["detached"], true);
        assert_eq!(page["index"], 1);
        assert_eq!(page["prompt_id"], 3);
        assert_eq!(page["total"], 2);
        let text = page["text"].as_str().unwrap();
        for content in ["side q1", "side a1", "side q2", "side a2"] {
            assert!(text.contains(content), "{text:?}");
        }
        assert_eq!(
            page["blocks"],
            json!([
                {"kind":"user","text":"side q1\n\n"},
                {"kind":"assistant","text":"side a1\n\n"},
                {"kind":"user","text":"side q2\n\n"},
                {"kind":"assistant","text":"side a2\n\n"},
            ])
        );

        // The second exchange extends the thread page without changing its
        // identity, index, or the session total.
        let single = read(&records[..3], Some(1), 0, 0, false).unwrap();
        assert_eq!(single["prompt_id"], page["prompt_id"]);
        assert_eq!(single["index"], page["index"]);
        assert_eq!(single["total"], page["total"]);
        assert_eq!(
            single["text"],
            json!("USER\nside q1\n\nASSISTANT\nside a1\n\n")
        );
    }

    #[test]
    fn timing_is_atomic_at_chunk_boundaries_and_survives_archival() {
        let mut records = vec![
            json!({"type":"message","message":{"role":"user","text":"x".repeat(PAGE_CHUNK_CHARS - 50)}}),
            json!({"type":"message","message":{"role":"assistant","text":""}}),
            json!({"type":"interaction_timing","prompt_id":1,"elapsed_ms":42,"status":"completed"}),
        ];
        let first = read(&records, Some(0), 0, 0, false).unwrap();
        assert!(
            !first["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["kind"] == "timer")
        );
        let tail = read(
            &records,
            Some(0),
            0,
            first["next_offset"].as_u64().unwrap() as usize,
            false,
        )
        .unwrap();
        assert!(tail["next_offset"].is_null());
        assert_eq!(
            tail["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|b| b["kind"] == "timer")
                .count(),
            1
        );
        records.push(json!({"type":"message","message":{"role":"user","text":"current"}}));
        records.push(json!({"type":"context_checkpoint","through":1,"active_from":4,"summary":"required constraints"}));
        let archived = read(&records, Some(0), 0, 0, false).unwrap();
        assert_eq!(archived["archived"], true);
        assert_eq!(archived["elapsed_ms"], 42);
    }
    #[test]
    fn timing_is_one_display_block_and_legacy_pages_remain_unknown() {
        let mut records = vec![
            json!({"type":"message","message":{"role":"user","text":"prompt"}}),
            json!({"type":"message","message":{"role":"assistant","text":"answer"}}),
        ];
        assert!(read(&records, None, 0, 0, false).unwrap()["elapsed_ms"].is_null());
        records.push(json!({"type":"interaction_timing","prompt_id":1,"elapsed_ms":3_661_999u64,"status":"completed"}));
        let page = read(&records, None, 0, 0, false).unwrap();
        assert_eq!(page["total"], 1);
        assert_eq!(page["elapsed_ms"], 3_661_999u64);
        assert_eq!(
            page["text"]
                .as_str()
                .unwrap()
                .matches("[request-timer]")
                .count(),
            1
        );
        let blocks = page["blocks"].as_array().unwrap();
        assert_eq!(blocks.last().unwrap()["kind"], "timer");
        assert!(
            blocks.last().unwrap()["text"]
                .as_str()
                .unwrap()
                .contains("Elapsed - 01h 01m 01s")
        );
    }
    #[test]
    fn archived_timer_reports_the_same_tokens_as_the_live_client() {
        let records = vec![
            json!({"type":"message","message":{"role":"user","text":"prompt"}}),
            json!({"type":"usage","usage":{"input_tokens":10_000,"output_tokens":900}}),
            json!({"type":"usage","usage":{"input_tokens":12_300,"output_tokens":300}}),
            json!({"type":"interaction_timing","prompt_id":1,"elapsed_ms":105_000u64,"status":"completed"}),
        ];
        let page = read(&records, None, 0, 0, false).unwrap();
        let timer = page["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|block| block["kind"] == "timer")
            .unwrap();
        assert!(
            timer["text"]
                .as_str()
                .unwrap()
                .contains("Elapsed - 00h 01m 45s · 1.2k output tokens (+12.3k context tokens)")
        );
    }
    #[test]
    fn saved_tool_blocks_keep_commands_outcomes_and_failure_labels_together() {
        for failed in [false, true] {
            let records = vec![
                json!({"type":"message","message":{"role":"user","text":"run"}}),
                json!({"type":"message","message":{"role":"assistant","text":"","tool_calls":[{"id":"a","name":"bash","arguments":{"command":"echo result"}}]}}),
                json!({"type":"tool_intent","id":"a","name":"bash"}),
                json!({"type":"tool_outcome","id":"a","message":{"role":"tool","text":"unique result","is_error":failed}}),
            ];
            let result = read(&records, None, 0, 0, false).unwrap();
            let block = result["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|b| b["kind"] == if failed { "error" } else { "tool" })
                .unwrap();
            assert!(block["text"].as_str().unwrap().contains("echo result"));
            assert!(block["text"].as_str().unwrap().contains("unique result"));
            assert_eq!(
                result["text"]
                    .as_str()
                    .unwrap()
                    .matches("unique result")
                    .count(),
                1
            );
        }
    }
    #[test]
    fn history_reconstructs_write_content_and_numbered_edit_diffs() {
        let records = vec![
            json!({"type":"message","message":{"role":"user","text":"update files"}}),
            json!({"type":"message","message":{"role":"assistant","text":"","tool_calls":[
                {"id":"write-call","name":"write","arguments":{"path":"notes.txt","content":"fresh file content\nsecond line"}},
                {"id":"edit-call","name":"edit","arguments":{"path":"src/main.rs","old_text":"line 56 old value","new_text":"line 56 new value"}}
            ]}}),
            json!({"type":"tool_intent","id":"write-call","name":"write"}),
            json!({"type":"tool_outcome","id":"write-call","message":{"role":"tool","text":"file written","tool_call_id":"write-call"}}),
            json!({"type":"tool_intent","id":"edit-call","name":"edit"}),
            json!({"type":"tool_outcome","id":"edit-call","message":{"role":"tool","text":"file edited with verified version and read range\nMatch-Range: 56-56","tool_call_id":"edit-call"}}),
        ];
        let page = read(&records, None, 0, 0, false).unwrap();
        let blocks = page["blocks"].as_array().unwrap();
        let write = blocks
            .iter()
            .find(|b| b["text"].as_str().unwrap().starts_with("TOOL write "))
            .unwrap();
        assert_eq!(write["kind"], "tool");
        let write_text = write["text"].as_str().unwrap();
        assert!(write_text.contains("fresh file content\nsecond line"));
        assert!(!write_text.contains("file written"));
        let edit = blocks
            .iter()
            .find(|b| b["text"].as_str().unwrap().starts_with("TOOL edit "))
            .unwrap();
        assert_eq!(edit["kind"], "tool");
        let edit_text = edit["text"].as_str().unwrap();
        assert!(edit_text.contains("--- src/main.rs"));
        assert!(edit_text.contains("+++ src/main.rs"));
        assert!(edit_text.contains("-56: line 56 old value"));
        assert!(edit_text.contains("+56: line 56 new value"));
        assert!(!edit_text.contains("file edited"));
        assert_eq!(page["next_offset"], Value::Null);
    }

    #[test]
    fn failed_edit_previews_keep_the_diff_and_error_output() {
        let records = vec![
            json!({"type":"message","message":{"role":"user","text":"edit"}}),
            json!({"type":"message","message":{"role":"assistant","text":"","tool_calls":[{"id":"edit-call","name":"edit","arguments":{"path":"src/main.rs","old_text":"old","new_text":"new"}}]}}),
            json!({"type":"tool_intent","id":"edit-call","name":"edit"}),
            json!({"type":"tool_outcome","id":"edit-call","message":{"role":"tool","text":"permission denied","is_error":true,"tool_call_id":"edit-call"}}),
        ];
        let page = read(&records, None, 0, 0, false).unwrap();
        let block = page["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["kind"] == "error")
            .unwrap();
        let text = block["text"].as_str().unwrap();
        assert!(text.starts_with("ERROR edit src/main.rs · failed\n"));
        assert!(text.contains("--- src/main.rs"));
        assert!(text.contains("+++ src/main.rs"));
        assert!(text.contains("-old"));
        assert!(text.contains("+new"));
        assert!(text.contains("\npermission denied"));
    }

    #[test]
    fn large_write_previews_are_clipped_with_a_marker() {
        let content = "x".repeat(20_000);
        let records = vec![
            json!({"type":"message","message":{"role":"user","text":"write"}}),
            json!({"type":"message","message":{"role":"assistant","text":"","tool_calls":[{"id":"write-call","name":"write","arguments":{"path":"big.txt","content":content}}]}}),
            json!({"type":"tool_intent","id":"write-call","name":"write"}),
            json!({"type":"tool_outcome","id":"write-call","message":{"role":"tool","text":"file written","tool_call_id":"write-call"}}),
        ];
        let page = read(&records, None, 0, 0, false).unwrap();
        let text = page["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["text"].as_str().unwrap().starts_with("TOOL write "))
            .unwrap()["text"]
            .as_str()
            .unwrap();
        let preview = text
            .strip_prefix("TOOL ")
            .unwrap()
            .strip_suffix("\n\n")
            .unwrap();
        let clipped = preview
            .strip_suffix("\n… preview truncated")
            .expect("clip marker");
        assert_eq!(clipped.chars().count(), 12_000);
        assert!(clipped.contains('x'));
        assert!(page["text"].as_str().unwrap().chars().count() <= PAGE_CHUNK_CHARS);
        assert_eq!(page["next_offset"], Value::Null);
    }

    #[test]
    fn favorites_wrap_in_both_directions_and_include_archived_pages() {
        let mut records = vec![json!({"type":"session","page_context_version":1})];
        for text in ["one", "two", "three"] {
            records.push(json!({"type":"message","message":{"role":"user","text":text}}));
        }
        assert!(favorite(&records, None, 1).is_err());
        records.push(json!({"type":"page_favorite","prompt_id":2,"favorite":true}));
        assert_eq!(favorite(&records, Some(2), 1).unwrap()["prompt_id"], 2);
        assert!(
            favorite(&records, Some(2), 1).unwrap()["notice"]
                .as_str()
                .unwrap()
                .contains("No other favorite")
        );
        records.push(json!({"type":"page_favorite","prompt_id":4,"favorite":true}));
        records.push(json!({"type":"context_checkpoint","through":3,"active_from":4,"summary":"required constraints"}));
        for (from, direction, expected) in [
            (2, 1, 4),
            (4, 1, 2),
            (2, -1, 4),
            (4, -1, 2),
            (3, 1, 4),
            (3, -1, 2),
        ] {
            assert_eq!(
                favorite(&records, Some(from), direction).unwrap()["prompt_id"],
                expected
            );
        }
        assert_eq!(favorite(&records, None, 1).unwrap()["archived"], true);
        assert!(favorite(&records, Some(999), 1).is_err());
        assert!(favorite(&records, None, 0).is_err());
    }
    #[test]
    fn archived_page_keeps_every_saved_role_and_ignores_context_summaries() {
        let records = vec![
            json!({"type":"session","page_context_version":1}),
            json!({"type":"message","message":{"role":"user","text":"old prompt"}}),
            json!({"type":"message","message":{"role":"assistant","text":"old answer"}}),
            json!({"type":"tool_outcome","message":{"role":"tool","text":"old result"}}),
            json!({"type":"message","message":{"role":"user","text":"current"}}),
            json!({"type":"context_checkpoint","through":2,"active_from":5,"summary":"context only"}),
        ];
        let old = read(&records, Some(0), 0, 0, false).unwrap();
        assert_eq!(old["archived"], true);
        for text in ["old prompt", "old answer", "old result"] {
            assert!(old["text"].as_str().unwrap().contains(text));
        }
        let current = read(&records, None, 0, 0, false).unwrap();
        assert_eq!(current["archived"], false);
        assert!(!current["text"].as_str().unwrap().contains("context only"));
    }
}
#[test]
fn skill_envelopes_become_ordered_skill_and_user_blocks() {
    let text = "<skill name=\"alpha\" location=\"skills/alpha/SKILL.md\">\nALPHA BODY\n</skill>\n\n<skill name=\"beta\" location=\"skills/beta/SKILL.md\">\nBETA BODY\n</skill>\n\nFix the bug";
    let records = vec![json!({"type":"message","message":{"role":"user","text":text}})];
    let page = read(&records, None, 0, 0, false).unwrap();
    let blocks = page["blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 3, "{blocks:?}");
    assert_eq!(blocks[0]["kind"], "skill");
    assert_eq!(blocks[0]["text"], "SKILL alpha\nALPHA BODY");
    assert_eq!(blocks[1]["kind"], "skill");
    assert_eq!(blocks[1]["text"], "SKILL beta\nBETA BODY");
    assert_eq!(blocks[2]["kind"], "user");
    assert_eq!(blocks[2]["text"], "Fix the bug\n\n");
    assert!(!page["text"].as_str().unwrap().contains("<skill"));
    assert!(!page["text"].as_str().unwrap().contains("</skill>"));
}
#[test]
fn image_attachments_stay_with_the_user_block_and_hide_host_paths() {
    let text = "<skill name=\"alpha\" location=\"skills/alpha/SKILL.md\">\nALPHA BODY\n</skill>\n\nFix the bug";
    let records = vec![json!({"type":"message","message":{
        "role":"user",
        "text":text,
        "images":[
            {"media_type":"image/png","data":"AAAA","source":"shots/bug.png"},
            {"media_type":"image/png","data":"AAAA","source":"/home/user/secret.png"},
            {"media_type":"image/png","data":"AAAA","source":"../escape.png"}
        ]
    }})];
    let page = read(&records, None, 0, 0, false).unwrap();
    let blocks = page["blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    assert_eq!(blocks[0]["kind"], "skill");
    assert!(blocks[0].get("images").is_none());
    assert_eq!(blocks[1]["kind"], "user");
    assert_eq!(blocks[1]["images"], json!(["shots/bug.png"]));
    assert!(!page["text"].as_str().unwrap().contains("secret.png"));
}

#[test]
fn reasoning_records_render_as_thinking_blocks_in_history() {
    let records = vec![
        json!({"type":"message","message":{"role":"user","text":"explain"}}),
        json!({"type":"reasoning","purpose":"main","text":"consider the repository"}),
        json!({"type":"message","message":{"role":"assistant","text":"answer"}}),
    ];
    let page = read(&records, None, 0, 0, false).unwrap();
    assert_eq!(
        page["blocks"],
        json!([
            {"kind":"user","text":"explain\n\n"},
            {"kind":"thinking","text":"consider the repository\n\n"},
            {"kind":"assistant","text":"answer\n\n"},
        ])
    );
}

#[test]
fn a_continuation_renders_inside_its_page_and_never_starts_one() {
    let records = vec![
        json!({"type":"message","message":{"role":"user","text":"fix the bug"}}),
        json!({"type":"continuation","text":"Continue the interrupted work"}),
        json!({"type":"message","message":{"role":"assistant","text":"fixed"}}),
        json!({"type":"interaction_timing","prompt_id":1,"elapsed_ms":7_000u64,"status":"completed"}),
    ];
    let page = read(&records, None, 0, 0, false).unwrap();
    assert_eq!(page["total"], 1);
    assert_eq!(page["prompt_id"], 1);
    assert_eq!(page["elapsed_ms"], 7_000u64);
    assert!(
        page["text"]
            .as_str()
            .unwrap()
            .contains("CONTINUATION\nContinue the interrupted work\n\n")
    );
}
