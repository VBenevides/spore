mod archive;
mod summary;

pub use archive::{ArchiveReader, STUB_KEY, is_stub, message};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use spore_agent::SessionStore;
use spore_models::{ImagePart, Message};
use std::{
    borrow::Cow,
    collections::HashSet,
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, Weak},
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    id: usize,
    parent: Option<usize>,
    entry: Value,
}

fn ensure_durable_entry(entry: &Value) -> io::Result<()> {
    if is_stub(entry) {
        return Err(io::Error::other(
            "archived metadata is not a durable journal entry",
        ));
    }
    Ok(())
}

/// Parse one journal line at a time. The reader owns a bounded buffer, so a
/// large journal never needs a second copy of the whole file in memory. The
/// result is the records, the durable byte count, and whether the file ended
/// on a record boundary. A torn final append stays out of the records and out
/// of the durable count.
fn parse_records(read: &mut impl BufRead) -> io::Result<(Vec<Value>, u64, bool)> {
    const BUFFER: usize = 64 * 1024;
    let mut records = vec![];
    let mut durable = 0u64;
    let mut line = Vec::with_capacity(BUFFER);
    loop {
        line.clear();
        let read_bytes = read.read_until(b'\n', &mut line)?;
        if read_bytes == 0 {
            return Ok((records, durable, true));
        }
        if line.last() != Some(&b'\n') {
            return Ok((records, durable, false));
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
        ensure_durable_entry(&record.entry)?;
        records.push(record.entry);
        durable += read_bytes as u64;
    }
}

type Loaded = (Vec<Value>, u64, bool, Option<ArchiveReader>);

/// Load with archived records as stubs. `None` means the journal does not
/// qualify or this path could not prove the result, and the caller reads it in
/// full from the start.
fn load_lite(path: &Path, file: &mut File, wanted: bool) -> io::Result<Option<Loaded>> {
    if !wanted {
        return Ok(None);
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let Ok(reader) = options.open(path) else {
        return Ok(None);
    };
    // The reader must be the file this session locked, not a swapped path.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (locked, opened) = (file.metadata()?, reader.metadata()?);
        if locked.dev() != opened.dev() || locked.ino() != opened.ino() {
            return Ok(None);
        }
    }
    let plan = {
        let mut read = BufReader::with_capacity(64 * 1024, &reader);
        archive::scan(&mut read)
    };
    let Some(plan) = plan else {
        return Ok(None);
    };
    let parsed = {
        let mut read = BufReader::with_capacity(64 * 1024, &mut *file);
        archive::parse(&mut read, &plan)
    };
    // Any doubt falls back to the full load, which reports a real error itself.
    let Ok(mut lite) = parsed else {
        file.seek(SeekFrom::Start(0))?;
        return Ok(None);
    };
    lite.offsets.truncate(plan.boundary + 1);
    let archive = ArchiveReader::new(Arc::new(reader), &lite.offsets);
    let usable = lite.records.len() > plan.boundary
        && crate::pages::validate_metadata_with_archive(&lite.records, Some(&archive)).is_ok()
        && crate::pages::archived_end_with_archive(&lite.records, Some(&archive))
            .is_ok_and(|end| end == plan.boundary);
    if !usable {
        file.seek(SeekFrom::Start(0))?;
        return Ok(None);
    }
    Ok(Some((
        lite.records,
        lite.durable,
        lite.complete,
        Some(archive),
    )))
}

/// Open a journal for a read without the writer lock. The file must be a real,
/// owner-only file of bounded size.
fn open_live(state_dir: &Path, session: &str) -> io::Result<File> {
    let path = crate::state::session_path(state_dir, session);
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(&path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("session is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("session permissions must be owner-only"));
        }
    }
    if metadata.len() > 64 * 1024 * 1024 {
        return Err(io::Error::other("session exceeds 64 MiB"));
    }
    Ok(file)
}

/// Read the durable records of an append-only session journal without taking
/// the writer lock. Trailing bytes from an interrupted append are ignored.
pub fn read_live_records(state_dir: &Path, session: &str) -> io::Result<Vec<Value>> {
    let mut file = open_live(state_dir, session)?;
    let mut read = BufReader::with_capacity(64 * 1024, &mut file);
    let (records, _, _) = parse_records(&mut read)?;
    Ok(records)
}

/// Like [`read_live_records`], but a large journal with a context checkpoint
/// returns its archived records as stubs. The reader gives back the originals.
/// A page read during a turn uses this, so it does not parse the whole journal.
pub fn read_live_lite(
    state_dir: &Path,
    session: &str,
) -> io::Result<(Vec<Value>, Option<ArchiveReader>)> {
    let mut file = open_live(state_dir, session)?;
    if file.metadata()?.len() >= archive::MIN_JOURNAL_BYTES {
        let plan = {
            let mut read = BufReader::with_capacity(64 * 1024, &file);
            archive::scan(&mut read)
        };
        file.seek(SeekFrom::Start(0))?;
        if let Some(plan) = plan {
            let parsed = {
                let mut read = BufReader::with_capacity(64 * 1024, &mut file);
                archive::parse(&mut read, &plan)
            };
            if let Ok(mut lite) = parsed
                && lite.records.len() > plan.boundary
            {
                lite.offsets.truncate(plan.boundary + 1);
                let archive = ArchiveReader::new(Arc::new(file.try_clone()?), &lite.offsets);
                if crate::pages::archived_end_with_archive(&lite.records, Some(&archive))
                    .is_ok_and(|end| end == plan.boundary)
                {
                    return Ok((lite.records, Some(archive)));
                }
            }
            file.seek(SeekFrom::Start(0))?;
        }
    }
    let mut read = BufReader::with_capacity(64 * 1024, &mut file);
    let (records, _, _) = parse_records(&mut read)?;
    Ok((records, None))
}

/// Writer state shared by the session owner and any `JournalHandle`. One lock
/// covers id assignment and the write, so two writers never share a record id.
/// No code holds the lock across an `await`.
struct Writer {
    file: File,
    next_id: usize,
    poisoned: bool,
    /// Records a handle wrote that the owner has not merged yet, in file order.
    external: Vec<Value>,
}

impl Writer {
    fn write(&mut self, entry: &Value) -> io::Result<()> {
        ensure_durable_entry(entry)?;
        if self.poisoned {
            return Err(io::Error::other(
                "session write previously failed; reopen before continuing",
            ));
        }
        let record = Record {
            version: 1,
            id: self.next_id,
            parent: self.next_id.checked_sub(1).filter(|parent| *parent > 0),
            entry: entry.clone(),
        };
        let mut bytes = serde_json::to_vec(&record).map_err(io::Error::other)?;
        bytes.push(b'\n');
        if bytes.len() > 2 * 1024 * 1024 {
            return Err(io::Error::other("session record exceeds 2 MiB"));
        }
        if self
            .file
            .metadata()?
            .len()
            .saturating_add(bytes.len() as u64)
            > 64 * 1024 * 1024
        {
            return Err(io::Error::other(
                "session exceeds 64 MiB; start a new session",
            ));
        }
        if let Err(error) = self
            .file
            .write_all(&bytes)
            .and_then(|_| self.file.sync_data())
        {
            self.poisoned = true;
            return Err(error);
        }
        self.next_id += 1;
        Ok(())
    }
}

fn lock_writer(shared: &Mutex<Writer>) -> io::Result<MutexGuard<'_, Writer>> {
    shared
        .lock()
        .map_err(|_| io::Error::other("session writer lock failed"))
}

/// A non-owning writer for the journal. The server uses it while a turn owns
/// the session. It stops working when the owner closes the journal.
#[derive(Clone)]
pub struct JournalHandle {
    shared: Weak<Mutex<Writer>>,
}

impl JournalHandle {
    /// Append one record that holds no image payload. The owner merges it into
    /// its record list before the owner's next append.
    pub fn append(&self, entry: Value) -> io::Result<()> {
        let shared = self
            .shared
            .upgrade()
            .ok_or_else(|| io::Error::other("session journal is closed"))?;
        let mut writer = lock_writer(&shared)?;
        writer.write(&entry)?;
        writer.external.push(entry);
        Ok(())
    }
}

/// The canonical data inode is locked. Maintenance locks its replacement
/// before publication, and openers reject stale descriptors after locking.
pub struct Session {
    shared: Arc<Mutex<Writer>>,
    records: Vec<Value>,
    summary: summary::Summary,
    session: String,
    images: PathBuf,
    /// Present when archived records were loaded as stubs. It reads their
    /// original text back from the journal.
    archive: Option<ArchiveReader>,
}

/// `sessions/<id>.jsonl` uses `sessions/<id>/images`; a legacy root
/// `<id>.jsonl` uses `<id>/images` next to the journal.
fn image_location(path: &Path) -> io::Result<(String, PathBuf)> {
    let session = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .ok_or_else(|| io::Error::other("session journal has an invalid name"))?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("session journal has no parent"))?;
    Ok((session.to_owned(), parent.join(session).join("images")))
}

/// Replace session-owned image payloads with an empty string after confirming
/// that each referenced file exists in this journal's images directory.
fn strip_session_images(entry: &mut Value, images: &Path, session: &str) -> io::Result<()> {
    let Some(parts) = entry
        .get_mut("message")
        .and_then(|message| message.get_mut("images"))
        .and_then(Value::as_array_mut)
    else {
        return Ok(());
    };
    for image in parts {
        let Some(source) = image.get("source").and_then(Value::as_str) else {
            continue;
        };
        if !source.starts_with(crate::attachments::SESSION_IMAGE_PREFIX) {
            continue;
        }
        // A copied branch record can already hold an empty payload and a source
        // that belongs to the source session. Leave that reference untouched.
        if image
            .get("data")
            .and_then(Value::as_str)
            .is_some_and(str::is_empty)
        {
            continue;
        }
        crate::attachments::validate_session_image(images, session, source)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
        image["data"] = Value::String(String::new());
    }
    Ok(())
}

/// Fill empty session-owned image payloads from disk. Missing or unusable
/// files drop the image part; the prompt text keeps its display marker.
fn rehydrate_session_images(messages: &mut [Message], images: &Path, session: &str) {
    for message in messages {
        if message.images.is_empty() {
            continue;
        }
        message.images.retain_mut(|image| {
            if !image.data.is_empty() {
                return true;
            }
            let Some(source) = image
                .source
                .as_deref()
                .filter(|source| source.starts_with(crate::attachments::SESSION_IMAGE_PREFIX))
            else {
                return true;
            };
            let Ok((media_type, bytes)) =
                crate::attachments::session_image_bytes(images, session, source)
            else {
                return false;
            };
            let Ok(part) = ImagePart::new(media_type, &bytes, Some(source)) else {
                return false;
            };
            *image = part;
            true
        });
    }
}
impl Session {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_with(path, false, true, false)
    }
    /// Open the journal the application will keep for a whole run. A large
    /// journal with a context checkpoint loads its archived records as stubs,
    /// so the load peak stays near the live set. The original records stay on
    /// disk. Read them through [`Session::archive`] or [`Session::full_records`].
    pub fn open_active(path: &Path) -> io::Result<Self> {
        Self::open_with(path, false, true, true)
    }
    /// Reserve a fresh ID atomically. Existing files must never become new sessions.
    pub fn create_new(path: &Path) -> io::Result<Self> {
        Self::open_with(path, true, true, false)
    }
    /// Read a complete existing journal without repairing or creating source bytes.
    pub fn open_complete(path: &Path) -> io::Result<Self> {
        Self::open_with(path, false, false, false)
    }
    fn open_with(path: &Path, fresh: bool, repair: bool, lite: bool) -> io::Result<Self> {
        let (session, images) = image_location(path)?;
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create(repair)
            .create_new(fresh)
            .truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options.open(path)?;
        file.try_lock().map_err(io::Error::other)?;
        verify_canonical_journal(path, &file)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if file.metadata()?.permissions().mode() & 0o077 != 0 {
                return Err(io::Error::other("session permissions must be owner-only"));
            }
        }
        if file.metadata()?.len() > 64 * 1024 * 1024 {
            return Err(io::Error::other("session exceeds 64 MiB"));
        }
        let wanted =
            lite && !fresh && repair && file.metadata()?.len() >= archive::MIN_JOURNAL_BYTES;
        let (records, durable_end, complete, archive) = match load_lite(path, &mut file, wanted)? {
            Some(loaded) => loaded,
            None => {
                let mut read = BufReader::with_capacity(64 * 1024, &mut file);
                let (records, durable_end, complete) = parse_records(&mut read)?;
                (records, durable_end, complete, None)
            }
        };
        if !repair && !complete {
            return Err(io::Error::other(
                "source journal has an incomplete final record",
            ));
        }
        if !complete {
            file.set_len(durable_end)?;
            file.sync_data()?;
        }
        file.seek(SeekFrom::End(0))?;
        let mut opened = Self {
            shared: Arc::new(Mutex::new(Writer {
                file,
                next_id: records.len() + 1,
                poisoned: false,
                external: Vec::new(),
            })),
            summary: summary::Summary::from_records(&records),
            records,
            session,
            images,
            archive,
        };
        if repair {
            opened.recover_context_checkpoint()?;
        }
        Ok(opened)
    }

    /// Conversation usage totals without scanning archived records.
    pub fn usage_totals(&self) -> (u64, u64, u64, u64) {
        self.summary.usage_totals()
    }

    /// Latest context measurement or checkpoint estimate, maintained on append.
    pub fn last_context_size(&self) -> Option<(u64, bool)> {
        self.summary.last_context_size()
    }

    /// Reader for the archived records, when this session loaded them as stubs.
    pub fn archive(&self) -> Option<&ArchiveReader> {
        self.archive.as_ref()
    }

    /// Release newly archived message bodies at an idle boundary. The writer
    /// lock pins the file and excludes external appends during the streamed pass.
    /// The journal bytes and absolute record positions never change.
    pub fn archive_idle(&mut self) -> io::Result<bool> {
        let mut writer = lock_writer(&self.shared)?;
        for record in &writer.external {
            self.summary.observe(record);
        }
        self.records.append(&mut writer.external);
        // Without a new checkpoint, no disk pass is needed.
        let boundary = self
            .records
            .iter()
            .rev()
            .take_while(|record| record["type"] != "context_checkpoint_reset")
            .find(|record| record["type"] == "context_checkpoint")
            .and_then(|record| record["active_from"].as_u64())
            .and_then(|from| usize::try_from(from).ok())
            .and_then(|from| from.checked_sub(1));
        let previous = self.archive.as_ref().map_or(0, ArchiveReader::archived);
        if boundary.is_none_or(|boundary| boundary <= previous) {
            return Ok(false);
        }
        let reader = || {
            BufReader::with_capacity(
                64 * 1024,
                archive::At {
                    file: &writer.file,
                    position: 0,
                },
            )
        };
        let Some(plan) = archive::scan(&mut reader()) else {
            return Ok(false);
        };
        if self
            .archive
            .as_ref()
            .is_some_and(|archive| archive.archived() >= plan.boundary)
        {
            return Ok(false);
        }
        let mut lite = archive::parse(&mut reader(), &plan)?;
        if !lite.complete || lite.records.len() != self.records.len() {
            return Err(io::Error::other(
                "journal changed during idle archive update",
            ));
        }
        lite.offsets.truncate(plan.boundary + 1);
        let archive = ArchiveReader::new(Arc::new(writer.file.try_clone()?), &lite.offsets);
        crate::pages::validate_metadata_with_archive(&lite.records, Some(&archive))?;
        if crate::pages::archived_end_with_archive(&lite.records, Some(&archive))? != plan.boundary
        {
            return Err(io::Error::other("invalid idle archive boundary"));
        }
        self.summary = summary::Summary::from_records(&lite.records);
        self.records = lite.records;
        self.archive = Some(archive);
        Ok(true)
    }

    /// Every record in full. A session with stubs reads the archived part back
    /// from disk, so the caller owns a large copy until it drops it. Use this
    /// only where the original bytes matter, such as a branch.
    pub fn full_records(&self) -> io::Result<Cow<'_, [Value]>> {
        let Some(archive) = &self.archive else {
            return Ok(Cow::Borrowed(&self.records));
        };
        let archived = archive.archived();
        let mut records = archive.read(0, archived)?;
        records.extend_from_slice(&self.records[archived..]);
        Ok(Cow::Owned(records))
    }

    /// Ignore only invalid compaction state, retaining the journal and every
    /// original message. A new user interaction makes continuation explicit.
    pub fn recover_context_checkpoint(&mut self) -> io::Result<bool> {
        self.sync_external();
        if !crate::pages::needs_checkpoint_reset(&self.records, self.archive.as_ref())? {
            return Ok(false);
        }
        // A reset sends the whole journal back into the model context, so the
        // archived records must be real. Read them back before the reset.
        if let Some(archive) = self.archive.take() {
            let archived = archive.archived();
            let mut full = archive.read(0, archived)?;
            full.extend(self.records.drain(archived..));
            self.records = full;
        }
        self.append(serde_json::json!({
            "type":"context_checkpoint_reset", "through":self.records.len()
        }))?;
        // A continuation is durable context, never a page: the next real prompt
        // still owns its page and its terminal timing.
        self.append(spore_agent::continuation::record(
            "Continue the interrupted work using the original conversation. The context checkpoint was invalid and has been ignored. Do not repeat completed tool calls."
        ))?;
        Ok(true)
    }
    /// A handle that can append while another task owns this session.
    pub fn handle(&self) -> JournalHandle {
        JournalHandle {
            shared: Arc::downgrade(&self.shared),
        }
    }
    /// Merge records a handle wrote since the last merge, so `records` matches
    /// the file again.
    pub fn sync_external(&mut self) {
        if let Ok(mut writer) = lock_writer(&self.shared) {
            for record in &writer.external {
                self.summary.observe(record);
            }
            self.records.append(&mut writer.external);
        }
    }
    pub fn history(&self) -> io::Result<Vec<Message>> {
        let mut messages =
            crate::pages::restore_with_archive(&self.records, self.archive.as_ref())?;
        if !self.pending_calls()?.is_empty() {
            messages = close_interrupted_calls(messages);
        }
        rehydrate_session_images(&mut messages, &self.images, &self.session);
        Ok(messages)
    }

    /// Earlier detached questions and answers in this side journal, in the order
    /// they were asked. Page metadata validates these records before history is
    /// read; malformed entries are still skipped rather than blocking the turn.
    pub fn detached_messages(&self) -> Vec<Message> {
        let mut messages = Vec::new();
        for record in &self.records {
            if record["type"] != "btw_message" {
                continue;
            }
            let (Some(prompt), Some(reply)) = (record["prompt"].as_str(), record["reply"].as_str())
            else {
                continue;
            };
            messages.push(Message::user(prompt));
            messages.push(Message::assistant_text(reply));
        }
        messages
    }

    /// Refuse a journal that announces a tool call with no recorded outcome.
    /// Branching uses this so a copied conversation never hides an effect.
    pub fn require_complete_calls(&self) -> io::Result<()> {
        if self.pending_calls()?.is_empty() {
            return Ok(());
        }
        Err(io::Error::other(
            "session has incomplete tool calls; effects are uncertain and will not be replayed; inspect the workspace and explicitly reconcile each call or start a new session",
        ))
    }

    /// Tool call identities announced without a recorded outcome.
    fn pending_calls(&self) -> io::Result<HashSet<String>> {
        let mut pending = HashSet::new();
        for record in &self.records {
            if spore_agent::journal::is_archived(record) {
                if let Some(id) = record.get(5).and_then(Value::as_str) {
                    pending.remove(id);
                }
                let message = archive::message(record)?
                    .ok_or_else(|| io::Error::other("invalid archived message"))?;
                for call in message.tool_calls {
                    pending.insert(call.id);
                }
                if let Some(id) = message.tool_call_id {
                    pending.remove(&id);
                }
                continue;
            }
            if record["type"] == "tool_intent" {
                let id = record["id"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("invalid tool intent"))?;
                pending.insert(id.to_owned());
            }
            if record["type"] == "tool_outcome" {
                let id = record["id"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("invalid tool outcome"))?;
                pending.remove(id);
            }
            if record["type"] == "tool_reconciliation"
                && let Some(id) = record["tool_id"].as_str()
            {
                pending.remove(id);
            }
            if let Some(message) = record.get("message") {
                // Borrow the identities. A full `Message` would copy the text and
                // the provider payload of every record just to read two fields.
                let message = MessageCalls::deserialize(message).map_err(io::Error::other)?;
                for call in &message.tool_calls {
                    pending.insert(call.id.to_owned());
                }
                if let Some(id) = message.tool_call_id {
                    pending.remove(id);
                }
            }
        }
        Ok(pending)
    }
}

/// The fields of a journal message that decide whether a tool call is still
/// open. Required fields keep the checks of `Message`: a message without a role,
/// text, or call identity is still refused. Everything else is skipped without
/// a copy.
#[derive(Deserialize)]
struct MessageCalls<'a> {
    #[serde(borrow)]
    #[allow(dead_code)]
    role: &'a str,
    #[serde(borrow)]
    #[allow(dead_code)]
    text: &'a str,
    #[serde(default, borrow)]
    tool_calls: Vec<CallIdentity<'a>>,
    #[serde(default, borrow)]
    tool_call_id: Option<&'a str>,
    #[serde(default)]
    #[allow(dead_code)]
    is_error: bool,
    #[serde(default)]
    #[allow(dead_code)]
    images: Vec<ImageShape>,
}

/// Same shape rules as `ImagePart`, with no copy of the payload.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageShape {
    #[allow(dead_code)]
    media_type: serde::de::IgnoredAny,
    #[allow(dead_code)]
    data: serde::de::IgnoredAny,
    #[serde(default)]
    #[allow(dead_code)]
    source: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct CallIdentity<'a> {
    #[serde(borrow)]
    id: &'a str,
    #[serde(borrow)]
    #[allow(dead_code)]
    name: &'a str,
    #[allow(dead_code)]
    arguments: serde::de::IgnoredAny,
}

/// Result text for a tool call whose outcome never reached the journal.
const INTERRUPTED: &str = "tool call did not complete; its effect is unknown and was not replayed. Verify before retrying.";

/// Answer every unanswered tool call in place so restored history stays
/// requestable. Prompts reject a tool call without a result, so a single
/// interrupted call would otherwise make the whole session unusable.
fn close_interrupted_calls(messages: Vec<Message>) -> Vec<Message> {
    let mut repaired = Vec::with_capacity(messages.len());
    let mut rest = messages.into_iter().peekable();
    while let Some(message) = rest.next() {
        let calls = message.tool_calls.clone();
        repaired.push(message);
        if calls.is_empty() {
            continue;
        }
        let mut answered = HashSet::new();
        while rest.peek().is_some_and(|next| next.role == "tool") {
            let result = rest.next().expect("peeked tool result");
            if let Some(id) = &result.tool_call_id {
                answered.insert(id.clone());
            }
            repaired.push(result);
        }
        for call in calls {
            if !answered.contains(&call.id) {
                repaired.push(Message::tool(&call.id, INTERRUPTED, true));
            }
        }
    }
    repaired
}

impl SessionStore for Session {
    fn records(&self) -> &[Value] {
        &self.records
    }
    fn record_count(&self) -> usize {
        self.records.len()
    }
    fn append(&mut self, entry: Value) -> io::Result<()> {
        if is_stub(&entry) {
            return Err(io::Error::other("an archived stub is never written"));
        }
        let mut entry = entry;
        strip_session_images(&mut entry, &self.images, &self.session)?;
        let mut writer = lock_writer(&self.shared)?;
        // Records a handle wrote come first in the file, so merge them before
        // this record takes the next id.
        for record in &writer.external {
            self.summary.observe(record);
        }
        self.records.append(&mut writer.external);
        writer.write(&entry)?;
        self.summary.observe(&entry);
        self.records.push(entry);
        Ok(())
    }
}

/// A journal locked for maintenance. A live writer holds the same lock, so an
/// open session is never rewritten or deleted underneath its agent. Opening it
/// reads no record: deleting a session needs only the lock, and the callers
/// that read records stream them one line at a time.
pub struct IdleJournal {
    file: File,
    path: PathBuf,
}

/// Marker text of an archived tool output that was already shortened.
const PRUNE_NOTICE: &str = "\n\n[archived tool output pruned: ";

/// The stored text without a previous notice, and the size it was cut from.
fn pruned_body(text: &str) -> (&str, Option<usize>) {
    if let Some(at) = text.rfind(PRUNE_NOTICE)
        && let Some(rest) = text[at + PRUNE_NOTICE.len()..].strip_suffix(" bytes stored]")
        && let Some((_, stored)) = rest.split_once(" of ")
        && let Ok(stored) = stored.parse::<usize>()
    {
        return (&text[..at], Some(stored));
    }
    (text, None)
}

/// The shortened form of `text`, or `None` when it already fits. A text that an
/// earlier pass shortened keeps its original size in the notice and is cut again
/// only when the limit became smaller.
fn pruned_text(text: &str, limit: usize) -> Option<(String, u64)> {
    let (body, stored) = pruned_body(text);
    if body.len() <= limit {
        return None;
    }
    let mut cut = limit;
    while !body.is_char_boundary(cut) {
        cut -= 1;
    }
    let stored = stored.unwrap_or(body.len());
    let replacement = format!(
        "{}{PRUNE_NOTICE}{cut} of {stored} bytes stored]",
        &body[..cut]
    );
    let saved = text.len().saturating_sub(replacement.len()) as u64;
    Some((replacement, saved))
}

/// A descriptor opened before prune may acquire the old inode's lock after
/// replacement. It must not become a writer for the canonical session path.
fn verify_canonical_journal(path: &Path, file: &File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata()?;
        let canonical = std::fs::symlink_metadata(path)?;
        if !canonical.is_file()
            || opened.dev() != canonical.dev()
            || opened.ino() != canonical.ino()
        {
            return Err(io::Error::other("session journal was replaced; reopen it"));
        }
    }
    #[cfg(not(unix))]
    let _ = (path, file);
    Ok(())
}

impl IdleJournal {
    /// Take the writer lock without waiting. `None` means another process owns
    /// the journal; an error means the file is unsafe or unreadable.
    pub fn open(path: &Path) -> io::Result<Option<Self>> {
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let file = options.open(path)?;
        if file.try_lock().is_err() {
            return Ok(None);
        }
        verify_canonical_journal(path, &file)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::other("session is not a regular file"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(io::Error::other("session permissions must be owner-only"));
            }
        }
        if metadata.len() > 64 * 1024 * 1024 {
            return Err(io::Error::other("session exceeds 64 MiB"));
        }
        Ok(Some(Self {
            file,
            path: path.to_owned(),
        }))
    }

    fn reader(&self) -> BufReader<archive::At<'_>> {
        BufReader::with_capacity(
            64 * 1024,
            archive::At {
                file: &self.file,
                position: 0,
            },
        )
    }

    /// The first record of the journal, which names its workspace. Nothing
    /// after the first line is read.
    pub fn header(&self) -> io::Result<Option<Value>> {
        let mut line = Vec::new();
        if self.reader().read_until(b'\n', &mut line)? == 0 || line.last() != Some(&b'\n') {
            return Ok(None);
        }
        let record: Record = serde_json::from_slice(&line).map_err(io::Error::other)?;
        Ok(Some(record.entry))
    }

    /// Truncate tool output text in archived records to `limit` bytes. Returns
    /// the number of records shortened and the bytes no longer stored. Archived
    /// records are never part of a request, so only the page display changes.
    ///
    /// A journal with nothing to shorten costs one streamed pass and no parsed
    /// record. Only a journal that needs a rewrite is parsed again, with its
    /// archived records as stubs, to prove that its checkpoint is valid before
    /// anything changes. A checkpoint that the engine would ignore leaves every
    /// record in the model context, so it must never trigger a prune.
    pub fn prune_archived_tools(&mut self, limit: usize) -> io::Result<(usize, u64)> {
        if limit == 0 {
            return Ok((0, 0));
        }
        let Some(plan) = archive::scan(&mut self.reader()) else {
            return Ok((0, 0));
        };
        if !self.needs_prune(&plan, limit)? {
            return Ok((0, 0));
        }
        let mut lite = archive::parse(&mut self.reader(), &plan)?;
        lite.offsets.truncate(plan.boundary + 1);
        let archive = ArchiveReader::new(Arc::new(self.file.try_clone()?), &lite.offsets);
        let valid = lite.records.len() > plan.boundary
            && crate::pages::validate_metadata_with_archive(&lite.records, Some(&archive)).is_ok()
            && crate::pages::archived_end_with_archive(&lite.records, Some(&archive))
                .is_ok_and(|end| end == plan.boundary);
        drop(lite);
        if !valid {
            return Err(io::Error::other(
                "invalid context checkpoint; archived output was not shortened",
            ));
        }
        self.rewrite_pruned(&plan, limit)
    }

    /// True when an archived tool output is longer than `limit`.
    fn needs_prune(&self, plan: &archive::Plan, limit: usize) -> io::Result<bool> {
        let mut read = self.reader();
        let mut line = Vec::with_capacity(64 * 1024);
        for _ in 0..plan.boundary {
            line.clear();
            if read.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            if !archive::is_tool_outcome_line(&line) {
                continue;
            }
            let record: Record = serde_json::from_slice(&line).map_err(io::Error::other)?;
            if let Some(text) = record.entry["message"]["text"].as_str()
                && pruned_text(text, limit).is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Stream the journal into a new file, shortening archived tool output, and
    /// replace the old file atomically. The record chain stays as it was.
    fn rewrite_pruned(&mut self, plan: &archive::Plan, limit: usize) -> io::Result<(usize, u64)> {
        let temporary = self.path.with_extension("jsonl.prune");
        let _ = std::fs::remove_file(&temporary);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let replacement = options.open(&temporary)?;
        replacement.try_lock().map_err(io::Error::other)?;
        let mut out = io::BufWriter::with_capacity(64 * 1024, replacement);
        let result = (|| -> io::Result<(usize, u64)> {
            let mut read = self.reader();
            let mut line = Vec::with_capacity(64 * 1024);
            let (mut pruned, mut saved) = (0usize, 0u64);
            let mut index = 0usize;
            loop {
                line.clear();
                if read.read_until(b'\n', &mut line)? == 0 {
                    break;
                }
                if line.last() != Some(&b'\n') {
                    return Err(io::Error::other("journal ends with a partial record"));
                }
                if index < plan.boundary && archive::is_tool_outcome_line(&line) {
                    let mut record: Record =
                        serde_json::from_slice(&line).map_err(io::Error::other)?;
                    let shortened = record.entry["message"]["text"]
                        .as_str()
                        .and_then(|text| pruned_text(text, limit));
                    if let Some((text, gained)) = shortened {
                        record.entry["message"]["text"] = Value::String(text);
                        pruned += 1;
                        saved += gained;
                        out.write_all(&serde_json::to_vec(&record).map_err(io::Error::other)?)?;
                        out.write_all(b"\n")?;
                        index += 1;
                        continue;
                    }
                }
                out.write_all(&line)?;
                index += 1;
            }
            out.flush()?;
            out.get_ref().sync_all()?;
            Ok((pruned, saved))
        })();
        match result {
            Ok(counts) => {
                let replacement = out.into_inner().map_err(|error| error.into_error())?;
                if let Err(error) = std::fs::rename(&temporary, &self.path) {
                    let _ = std::fs::remove_file(&temporary);
                    return Err(error);
                }
                self.file = replacement;
                if let Some(parent) = self.path.parent() {
                    File::open(parent)?.sync_all()?;
                }
                Ok(counts)
            }
            Err(error) => {
                drop(out);
                let _ = std::fs::remove_file(&temporary);
                Err(error)
            }
        }
    }

    /// Refresh idle retention while still holding the journal lock.
    pub fn touch(&self) -> io::Result<()> {
        self.file
            .set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::now()))
    }

    /// Remove the journal while the lock is still held, so a writer cannot
    /// reopen the identity between the check and the removal.
    pub fn delete(self) -> io::Result<()> {
        let Self { file, path } = self;
        #[cfg(unix)]
        {
            let result = std::fs::remove_file(&path);
            drop(file);
            result
        }
        #[cfg(not(unix))]
        {
            drop(file);
            std::fs::remove_file(&path)
        }
    }
}

#[cfg(test)]
mod live_reader_tests {
    use super::*;
    use crate::state;
    use serde_json::json;
    use spore_agent::SessionStore;

    #[cfg(unix)]
    #[test]
    fn a_descriptor_opened_before_replacement_cannot_become_the_canonical_writer() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("session.jsonl");
        let session = Session::create_new(&path).unwrap();
        drop(session);
        let stale = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let maintenance = IdleJournal::open(&path).unwrap().unwrap();
        assert!(stale.try_lock().is_err());
        let next = tempfile::NamedTempFile::new_in(root.path()).unwrap();
        next.as_file().try_lock().unwrap();
        next.persist(&path).unwrap();
        drop(maintenance);
        stale.try_lock().unwrap();
        assert!(verify_canonical_journal(&path, &stale).is_err());
        let current = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        current.try_lock().unwrap();
        verify_canonical_journal(&path, &current).unwrap();
    }

    #[test]
    fn live_reader_reads_while_a_session_writer_is_open() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = root.path().join("state");
        state::ensure_layout(&state_dir).unwrap();
        let path = state::sessions_dir(&state_dir).join("live.jsonl");
        let mut session = Session::create_new(&path).unwrap();
        session
            .append(json!({"type":"message","message":{"role":"user","text":"prompt"}}))
            .unwrap();
        session
            .append(json!({"type":"tool_intent","id":"call","name":"read"}))
            .unwrap();
        session
            .append(json!({"type":"tool_outcome","id":"call","message":{"role":"tool","text":"result"}}))
            .unwrap();
        let session_id = session.session.clone();

        let records = read_live_records(&state_dir, &session_id).unwrap();
        assert_eq!(records.len(), 3);
        assert_eq!(records[0]["message"]["text"], "prompt");
        assert_eq!(records[2]["message"]["text"], "result");

        session
            .append(json!({"type":"message","message":{"role":"user","text":"later"}}))
            .unwrap();
        let records = read_live_records(&state_dir, &session_id).unwrap();
        assert_eq!(records.len(), 4);
        assert_eq!(records[3]["message"]["text"], "later");

        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"{\"version\":1,").unwrap();
        file.sync_data().unwrap();
        let records = read_live_records(&state_dir, &session_id).unwrap();
        assert_eq!(records.len(), 4);
    }

    #[test]
    fn detached_messages_keep_question_answer_order_and_skip_malformed() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = root.path().join("state");
        state::ensure_layout(&state_dir).unwrap();
        let path = state::sessions_dir(&state_dir).join("side.jsonl");
        let mut session = Session::create_new(&path).unwrap();
        session
            .append(json!({"type":"btw_message","prompt":"first","reply":"answer one"}))
            .unwrap();
        session
            .append(json!({"type":"btw_message","prompt":"malformed"}))
            .unwrap();
        session
            .append(json!({"type":"btw_message","prompt":"second","reply":"answer two"}))
            .unwrap();

        let messages = session.detached_messages();
        assert_eq!(
            messages
                .iter()
                .map(|message| (message.role.as_str(), message.text.as_str()))
                .collect::<Vec<_>>(),
            [
                ("user", "first"),
                ("assistant", "answer one"),
                ("user", "second"),
                ("assistant", "answer two"),
            ]
        );
    }

    #[test]
    fn handle_and_owner_appends_keep_one_record_chain() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = root.path().join("state");
        state::ensure_layout(&state_dir).unwrap();
        let path = state::sessions_dir(&state_dir).join("shared.jsonl");
        let mut session = Session::create_new(&path).unwrap();
        session.append(json!({"type":"note","n":0})).unwrap();
        let handle = session.handle();
        let writers: Vec<_> = (0..4)
            .map(|writer| {
                let handle = handle.clone();
                std::thread::spawn(move || {
                    for n in 0..25 {
                        handle
                            .append(json!({"type":"note","writer":writer,"n":n}))
                            .unwrap();
                    }
                })
            })
            .collect();
        for n in 1..=25 {
            session
                .append(json!({"type":"note","owner":true,"n":n}))
                .unwrap();
        }
        for writer in writers {
            writer.join().unwrap();
        }
        session.sync_external();
        // Ids stay unique and continuous, so the file parses as one chain.
        let on_disk = read_live_records(&state_dir, "shared").unwrap();
        assert_eq!(on_disk.len(), 1 + 100 + 25);
        // The owner's list matches the file in order after the merge.
        assert_eq!(session.records(), on_disk.as_slice());
    }

    #[test]
    fn handle_stops_when_the_session_closes() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = root.path().join("state");
        state::ensure_layout(&state_dir).unwrap();
        let path = state::sessions_dir(&state_dir).join("closed.jsonl");
        let session = Session::create_new(&path).unwrap();
        let handle = session.handle();
        drop(session);
        assert!(handle.append(json!({"type":"note"})).is_err());
    }
}
