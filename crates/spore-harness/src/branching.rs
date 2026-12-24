//! Explicit forks of a complete journal prefix. Sources are never rewritten.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use spore_agent::SessionStore;
use std::{
    fs::OpenOptions,
    io::{self, BufRead, Read},
    path::Path,
    time::UNIX_EPOCH,
};

const MAX_BRANCHES: usize = 64;
const MAX_PAGES: usize = 128;
const MAX_SCAN_BYTES: u64 = 256 * 1024;
const MAX_PREVIEW: usize = 80;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Reserve a new branch journal in the canonical `sessions/` directory.
fn create_branch_session(state: &Path) -> io::Result<(String, crate::sessions::Session)> {
    let directory = crate::state::sessions_dir(state);
    crate::state::ensure_private_dir(&directory)?;
    crate::application::names::create(&directory).map_err(io::Error::other)
}

/// Write a new branch. The copied records take one sync and `ready` takes a
/// second one, so a marker on disk always follows complete data. A failed
/// branch is removed.
fn write_branch(
    state: &Path,
    session: &str,
    mut branch: crate::sessions::Session,
    records: Vec<Value>,
    ready: Value,
) -> io::Result<()> {
    let written = branch
        .append_batch(records)
        .and_then(|()| branch.append(ready))
        .and_then(|()| branch.require_complete_calls());
    if written.is_err() {
        drop(branch);
        let name = format!("{session}.jsonl");
        let _ = std::fs::remove_file(crate::state::sessions_dir(state).join(name));
    }
    written
}

fn header_entry(record: &Value) -> Option<&Value> {
    record.get("entry").filter(|_| record["version"] == 1)
}

/// A completed fork. The source journal is unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fork {
    pub session: String,
    pub source: String,
    pub page: u64,
    pub prompt_id: u64,
    pub records: usize,
    pub label: Option<String>,
}

fn label_text(label: Option<&str>) -> io::Result<Option<String>> {
    let Some(label) = label else {
        return Ok(None);
    };
    let label = label.trim();
    if label.is_empty()
        || label.chars().count() > 80
        || label
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '\\'))
    {
        return Err(invalid("invalid branch label"));
    }
    Ok(Some(label.to_owned()))
}

fn sanitize_text(text: &str, limit: usize) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(limit)
        .collect::<String>()
        .trim()
        .to_owned()
}

pub(crate) fn label(records: &[Value]) -> Option<String> {
    records
        .first()
        .and_then(|header| header["branch_label"].as_str())
        .map(|label| sanitize_text(label, 80))
        .filter(|label| !label.is_empty())
}

pub(crate) fn validate(records: &[Value]) -> io::Result<()> {
    let Some(header) = records.first() else {
        return Ok(());
    };
    let Some(boundary) = header.get("branch_record_count") else {
        return Ok(());
    };
    let count = boundary
        .as_u64()
        .and_then(|count| usize::try_from(count).ok())
        .filter(|count| *count > 0)
        .ok_or_else(|| invalid("invalid branch boundary"))?;
    let ready = records
        .get(count)
        .ok_or_else(|| invalid("branch copy is incomplete; no effects will be replayed"))?;
    if ready["type"] != "branch_ready"
        || ready["branch_id"] != header["branch_id"]
        || ready["source_sha256"] != header["branch_source_sha256"]
        || !header["branch_source_sha256"].as_str().is_some_and(|hash| {
            hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        || !header["branch_lineage"]
            .as_array()
            .is_some_and(|lineage| !lineage.is_empty() && lineage.len() <= 16)
    {
        return Err(invalid("invalid or incomplete branch provenance"));
    }
    Ok(())
}

/// Resolve a 1-based display page to its immutable prompt identity and the
/// exclusive end of that interaction. The page must have a terminal timing.
fn boundary(records: &[Value], page: u64) -> io::Result<(u64, usize)> {
    let pages = crate::pages::index(records);
    let bounds = crate::pages::page_bounds(records);
    let index = usize::try_from(page)
        .ok()
        .and_then(|page| page.checked_sub(1))
        .filter(|index| *index < pages.len())
        .ok_or_else(|| invalid("stale page; the selected page does not exist"))?;
    let prompt_id = pages[index].prompt_id;
    let (start, end, detached) = bounds[index];
    if detached {
        return Err(invalid(
            "detached pages cannot be branched; select a prompt page",
        ));
    }
    if records[start]["type"] != "message" || records[start]["message"]["role"] != "user" {
        return Err(invalid("page boundary is not a user prompt"));
    }
    let terminal = records[start + 1..end].iter().any(|record| {
        record["type"] == "interaction_timing"
            && record["prompt_id"] == json!(prompt_id)
            && matches!(
                record["status"].as_str(),
                Some("completed" | "failed" | "cancelled")
            )
    });
    if !terminal {
        return Err(invalid(
            "branch requires a recorded terminal interaction boundary",
        ));
    }
    if !crate::recovery::inspect(&records[..end])?.is_empty() {
        return Err(invalid(
            "branch prefix has unresolved tool effects; reconcile before branching",
        ));
    }
    Ok((prompt_id, end))
}

fn without_branch_boundary(records: &[Value]) -> Vec<Value> {
    let mut records = records.to_vec();
    if let Some(header) = records.first_mut().and_then(Value::as_object_mut) {
        header.remove("branch_record_count");
        header.remove("branch_ready");
    }
    records
}

fn fork_prefix(
    state: &Path,
    source_id: &str,
    records: &[Value],
    page: u64,
    label: Option<&str>,
) -> io::Result<Fork> {
    if records.is_empty() || records[0]["type"] != "session" {
        return Err(invalid("source is not a complete session"));
    }
    // Validate the source as a whole before trusting its page metadata.
    crate::pages::restore(records)?;
    let (prompt_id, end) = boundary(records, page)?;
    let prefix = &records[..end];
    // The copied header is rewritten, so validate only the copied payload.
    crate::pages::restore(&without_branch_boundary(prefix))?;
    let encoded = serde_json::to_vec(prefix).map_err(io::Error::other)?;
    let digest = format!("{:x}", Sha256::digest(&encoded));
    let mut lineage = records[0]["branch_lineage"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if lineage.len() >= 16 {
        return Err(invalid("branch ancestry exceeds sixteen generations"));
    }
    lineage.push(json!({"session":source_id,"records":end,"sha256":digest,"page":page,"prompt_id":prompt_id}));
    let label = label_text(label)?;
    let (session, branch) = create_branch_session(state)?;
    let mut header = records[0].as_object().cloned().unwrap_or_default();
    header.remove("branch_label");
    if let Some(label) = &label {
        header.insert("branch_label".into(), json!(label));
    }
    header.insert("branch_id".into(), json!(session));
    header.insert("branch_source_sha256".into(), json!(digest));
    header.insert("branch_lineage".into(), json!(lineage));
    // A source branch's own completion marker is transport metadata, not
    // conversation history. Never copy it into a nested fork.
    let copied = records[1..end]
        .iter()
        .filter(|record| record["type"] != "branch_ready")
        .collect::<Vec<_>>();
    header.insert("branch_record_count".into(), json!(copied.len() + 1));
    let mut batch = vec![Value::Object(header)];
    batch.extend(copied.into_iter().cloned());
    let ready = json!({"type":"branch_ready","branch_id":session,"source_sha256":digest});
    write_branch(state, &session, branch, batch, ready)?;
    Ok(Fork {
        session,
        source: source_id.to_owned(),
        page,
        prompt_id,
        records: end,
        label,
    })
}

/// Fork the complete current journal. This is the stopped-server CLI path.
pub fn create(state: &Path, source_id: &str, expected_records: u64) -> io::Result<String> {
    let source =
        crate::sessions::Session::open_complete(&crate::recovery::path(state, source_id)?)?;
    source.require_complete_calls()?;
    let records = source.records();
    if records.len() as u64 != expected_records
        || records.is_empty()
        || records[0]["type"] != "session"
    {
        return Err(invalid(
            "source boundary changed or is not a complete session",
        ));
    }
    let page = crate::pages::index(records)
        .into_iter()
        .rev()
        .find(|page| !page.detached)
        .map(|page| page.index as u64 + 1);
    let fork = match page {
        Some(page) => fork_prefix(state, source_id, records, page, None)?,
        None => {
            // An empty session has no page but still has a valid header.
            let digest = format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(records).map_err(io::Error::other)?)
            );
            let (session, branch) = create_branch_session(state)?;
            let mut header = records[0].clone();
            header["branch_id"] = json!(session);
            header["branch_record_count"] = json!(records.len());
            header["branch_source_sha256"] = json!(digest);
            header["branch_lineage"] =
                json!([{"session":source_id,"records":records.len(),"sha256":digest}]);
            let mut batch = vec![header];
            batch.extend_from_slice(&records[1..]);
            let ready = json!({"type":"branch_ready","branch_id":session,"source_sha256":digest});
            write_branch(state, &session, branch, batch, ready)?;
            Fork {
                session,
                source: source_id.into(),
                page: 0,
                prompt_id: 0,
                records: records.len(),
                label: None,
            }
        }
    };
    Ok(fork.session)
}

/// Fork at one page after confirming the complete source record boundary.
pub fn create_page(
    state: &Path,
    source_id: &str,
    page: u64,
    expected_records: u64,
    label: Option<&str>,
) -> io::Result<Fork> {
    let source =
        crate::sessions::Session::open_complete(&crate::recovery::path(state, source_id)?)?;
    source.require_complete_calls()?;
    if source.record_count() as u64 != expected_records {
        return Err(invalid("source boundary changed; no branch was created"));
    }
    fork_prefix(state, source_id, source.records(), page, label)
}

/// Fork from the live application's already-validated journal records.
pub(crate) fn fork_records(
    state: &Path,
    source_id: &str,
    records: &[Value],
    page: u64,
    label: Option<&str>,
) -> io::Result<Fork> {
    fork_prefix(state, source_id, records, page, label)
}

fn account_file(path: &Path) -> io::Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid("session metadata must be a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(invalid("session permissions must be owner-only"));
        }
    }
    Ok(file)
}

fn read_header(path: &Path) -> io::Result<(Value, u64)> {
    let file = account_file(path)?;
    let metadata = file.metadata()?;
    let created = metadata
        .modified()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut bytes = Vec::new();
    io::BufReader::new(file.take(MAX_SCAN_BYTES)).read_until(b'\n', &mut bytes)?;
    let line = bytes
        .split_inclusive(|byte| *byte == b'\n')
        .next()
        .filter(|line| line.ends_with(b"\n"))
        .ok_or_else(|| invalid("session header is incomplete"))?;
    let record: Value = serde_json::from_slice(line).map_err(io::Error::other)?;
    let header = header_entry(&record)
        .filter(|header| header["type"] == "session")
        .cloned()
        .ok_or_else(|| invalid("invalid session header"))?;
    Ok((header, created))
}

struct Summary {
    pages: usize,
    model: String,
    preview: String,
    label: Option<String>,
    truncated: bool,
}

fn read_summary(path: &Path) -> io::Result<Summary> {
    let file = account_file(path)?;
    let truncated = file.metadata()?.len() > MAX_SCAN_BYTES;
    let mut bytes = Vec::new();
    file.take(MAX_SCAN_BYTES).read_to_end(&mut bytes)?;
    let mut pages = 0usize;
    let mut model = String::new();
    let mut preview = String::new();
    let mut label = None;
    let mut first = true;
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        if !line.ends_with(b"\n") {
            break;
        }
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let Some(entry) = header_entry(&record) else {
            continue;
        };
        if first {
            first = false;
            label = entry["branch_label"]
                .as_str()
                .map(|label| sanitize_text(label, 80))
                .filter(|label| !label.is_empty());
            continue;
        }
        if entry["type"] == "message" && entry["message"]["role"] == "user" {
            pages += 1;
            if preview.is_empty() {
                preview =
                    sanitize_text(entry["message"]["text"].as_str().unwrap_or(""), MAX_PREVIEW);
            }
        }
        if entry["type"] == "model" {
            model = sanitize_text(
                &format!(
                    "{}/{}",
                    entry["provider"].as_str().unwrap_or(""),
                    entry["model"].as_str().unwrap_or("")
                ),
                80,
            );
        }
    }
    Ok(Summary {
        pages,
        model,
        preview,
        label,
        truncated,
    })
}

fn root_of(header: &Value, current: &str) -> String {
    header["branch_lineage"]
        .as_array()
        .and_then(|lineage| lineage.first())
        .and_then(|entry| entry["session"].as_str())
        .filter(|id| !id.is_empty())
        .unwrap_or(current)
        .to_owned()
}

fn lineage_ids(header: &Value) -> Vec<String> {
    header["branch_lineage"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["session"].as_str())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect()
}

type SessionHeader = (String, std::path::PathBuf, Value, u64);

/// Saved sessions of one workspace, newest first, plus a truncation flag for
/// the bounded directory scan.
fn collect_headers(state: &Path, workspace: &Value) -> io::Result<(Vec<SessionHeader>, bool)> {
    let mut headers = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut scanned = 0usize;
    let mut truncated = false;
    'walk: for directory in crate::state::session_directories(state) {
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            if scanned >= 10_000 {
                truncated = true;
                break 'walk;
            }
            scanned += 1;
            if let Some(found) = session_header(&entry?, workspace, &mut seen)? {
                headers.push(found);
            }
        }
    }
    headers.sort_by(|left, right| right.3.cmp(&left.3).then_with(|| left.0.cmp(&right.0)));
    Ok((headers, truncated))
}

/// The header of one directory entry, when it is a new session file of this
/// workspace.
fn session_header(
    entry: &std::fs::DirEntry,
    workspace: &Value,
    seen: &mut std::collections::HashSet<String>,
) -> io::Result<Option<SessionHeader>> {
    if !entry.file_type()?.is_file() {
        return Ok(None);
    }
    let path = entry.path();
    if path.extension().and_then(|extension| extension.to_str()) != Some("jsonl") {
        return Ok(None);
    }
    let Some(id) = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|id| !id.is_empty() && id.len() <= 80)
    else {
        return Ok(None);
    };
    if seen.contains(id) {
        return Ok(None);
    }
    let Ok((header, created)) = read_header(&path) else {
        return Ok(None);
    };
    if header["workspace"] != *workspace {
        return Ok(None);
    }
    let id = id.to_owned();
    seen.insert(id.clone());
    Ok(Some((id, path, header, created)))
}

fn current_summary(records: &[Value]) -> Summary {
    Summary {
        pages: crate::pages::index(records).len(),
        model: records
            .iter()
            .rev()
            .find(|record| record["type"] == "model")
            .map(|record| {
                sanitize_text(
                    &format!(
                        "{}/{}",
                        record["provider"].as_str().unwrap_or(""),
                        record["model"].as_str().unwrap_or("")
                    ),
                    80,
                )
            })
            .unwrap_or_default(),
        preview: records
            .iter()
            .find(|record| record["type"] == "message" && record["message"]["role"] == "user")
            .map(|record| {
                sanitize_text(
                    record["message"]["text"].as_str().unwrap_or(""),
                    MAX_PREVIEW,
                )
            })
            .unwrap_or_default(),
        label: label(records),
        truncated: false,
    }
}

/// The last `MAX_PAGES` pages of the current session and whether older pages
/// were left out.
fn current_pages(records: &[Value]) -> (Vec<Value>, bool) {
    let all = crate::pages::index(records);
    let start = all.len().saturating_sub(MAX_PAGES);
    let pages = all[start..]
        .iter()
        .map(|page| {
            let preview = records
                .get(page.prompt_id as usize - 1)
                .map(|record| {
                    sanitize_text(
                        record["message"]["text"].as_str().unwrap_or(""),
                        MAX_PREVIEW,
                    )
                })
                .unwrap_or_default();
            json!({
                "page": page.index + 1,
                "prompt_id": page.prompt_id,
                "archived": page.archived,
                "favorite": page.favorite,
                "detached": page.detached,
                "current": page.index + 1 == all.len(),
                "preview": preview,
            })
        })
        .collect();
    (pages, start > 0)
}

fn branch_status(current: bool, active: bool) -> &'static str {
    if !current {
        return "saved";
    }
    if active { "active" } else { "idle" }
}

fn related_branch(
    id: &str,
    current: &str,
    root: &str,
    current_lineage: &[String],
    lineage: &[String],
) -> bool {
    id == current
        || id == root
        || current_lineage.iter().any(|parent| parent == id)
        || lineage.iter().any(|parent| parent == root)
}

/// Bounded page/branch metadata. It never returns owner paths or transcript text
/// beyond one short preview per branch/page.
pub fn tree(state: &Path, current_id: &str, records: &[Value], active: bool) -> io::Result<Value> {
    if records.is_empty() || records[0]["type"] != "session" {
        return Err(invalid("session is not initialized"));
    }
    let header = &records[0];
    let workspace = header["workspace"].clone();
    let root = root_of(header, current_id);
    let current_lineage = lineage_ids(header);
    let (headers, mut truncated) = collect_headers(state, &workspace)?;
    let mut branches = Vec::new();
    let mut pages = Vec::new();
    for (id, path, header, created) in headers {
        let lineage = lineage_ids(&header);
        if !related_branch(&id, current_id, &root, &current_lineage, &lineage) {
            continue;
        }
        if branches.len() >= MAX_BRANCHES {
            truncated = true;
            break;
        }
        let summary = if id == current_id {
            current_summary(records)
        } else {
            read_summary(&path)?
        };
        truncated |= summary.truncated;
        if id == current_id {
            let (current_pages, cut) = current_pages(records);
            pages = current_pages;
            truncated |= cut;
        }
        let parent = lineage.last().cloned().filter(|parent| parent != &id);
        let status = branch_status(id == current_id, active);
        branches.push(json!({
            "session": id,
            "label": summary.label.clone().unwrap_or_else(|| id.clone()),
            "parent": parent,
            "created": created,
            "model": summary.model,
            "status": status,
            "pages": summary.pages,
            "preview": summary.preview,
            "current": id == current_id,
        }));
    }
    Ok(json!({
        "current": current_id,
        "root": root,
        "label": label(records).unwrap_or_else(|| current_id.to_owned()),
        "branches": branches,
        "pages": pages,
        "truncated": truncated,
        "max_branches": MAX_BRANCHES,
        "max_pages": MAX_PAGES,
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_fork_syncs_twice_and_a_failed_fork_leaves_no_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut records = vec![serde_json::json!({"type":"session"})];
        for turn in 0..20 {
            records.push(serde_json::json!({"type":"message","message":{"role":"user","text":format!("question {turn}")}}));
            records.push(serde_json::json!({"type":"interaction_timing","prompt_id":records.len(),"status":"completed","elapsed_ms":1}));
        }
        let sessions = || {
            std::fs::read_dir(crate::state::sessions_dir(dir.path()))
                .unwrap()
                .filter(|entry| {
                    let name = entry.as_ref().unwrap().file_name();
                    name.to_string_lossy().ends_with(".jsonl")
                })
                .count()
        };
        let before = crate::sessions::SYNCS.get();
        super::fork_records(dir.path(), "source", &records, 20, None).unwrap();
        assert_eq!(crate::sessions::SYNCS.get() - before, 2);
        assert_eq!(sessions(), 1);
        // A record over the size limit makes the write fail halfway.
        records[21]["message"]["text"] = "x".repeat(3 * 1024 * 1024).into();
        let error = super::fork_records(dir.path(), "source", &records, 20, None).unwrap_err();
        assert!(error.to_string().contains("exceeds 2 MiB"), "{error}");
        assert_eq!(sessions(), 1);
    }

    use super::*;
    use std::io::Write;

    const HEADER: &[u8] = b"{\"version\":1,\"entry\":{\"type\":\"session\"}}";

    #[test]
    fn header_scan_accepts_a_complete_header_before_an_invalid_body() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(HEADER).unwrap();
        file.write_all(b"\n").unwrap();
        file.write_all(&vec![0xff; MAX_SCAN_BYTES as usize * 2])
            .unwrap();
        let (header, _) = read_header(file.path()).unwrap();
        assert_eq!(header["type"], "session");
    }

    #[test]
    fn header_scan_keeps_the_existing_byte_limit() {
        for (newline_at_limit, expected_ok) in [(true, true), (false, false)] {
            let mut bytes = HEADER.to_vec();
            bytes.resize(
                MAX_SCAN_BYTES as usize - usize::from(newline_at_limit),
                b' ',
            );
            bytes.push(b'\n');
            let mut file = tempfile::NamedTempFile::new().unwrap();
            file.write_all(&bytes).unwrap();
            let result = read_header(file.path());
            assert_eq!(result.is_ok(), expected_ok);
            if let Err(error) = result {
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            }
        }
    }

    #[test]
    fn header_scan_rejects_missing_newlines_and_invalid_headers() {
        for (bytes, expected) in [
            (HEADER, io::ErrorKind::InvalidData),
            (b"", io::ErrorKind::InvalidData),
            (b"{\"type\":\"session\"}\n", io::ErrorKind::InvalidData),
            (b"not json\n", io::ErrorKind::Other),
        ] {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            file.write_all(bytes).unwrap();
            assert_eq!(read_header(file.path()).unwrap_err().kind(), expected);
        }
    }

    #[cfg(unix)]
    #[test]
    fn header_scan_preserves_private_file_and_symlink_checks() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let mut file = tempfile::NamedTempFile::new_in(root.path()).unwrap();
        file.write_all(HEADER).unwrap();
        file.write_all(b"\n").unwrap();
        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            read_header(file.path()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = root.path().join("linked.jsonl");
        symlink(file.path(), &link).unwrap();
        assert!(read_header(&link).is_err());
        assert!(read_header(file.path()).is_ok());
    }
}
