//! A large journal with a context checkpoint loads its archived records as
//! stubs. These cases prove that the stubs change no answer a reader depends
//! on, and that the original records stay reachable from disk.
use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::{
    pages,
    sessions::{ArchiveReader, Session, is_stub, read_live_lite, read_live_records},
};
use spore_models::{Message, ToolCall};
use std::path::{Path, PathBuf};

/// Interactions before the checkpoint. Each one carries tool calls, a large
/// result, reasoning, and a provider payload, so a stub has something to drop.
const ARCHIVED_INTERACTIONS: usize = 40;

fn call(id: &str) -> Message {
    let mut message = Message::assistant_text(format!("thinking about {id}"));
    message.tool_calls.push(ToolCall {
        id: id.into(),
        name: "bash".into(),
        arguments: json!({"command": format!("echo {id}")}),
    });
    message.provider_data = Some(json!([{"type":"reasoning","encrypted_content":"e".repeat(400)}]));
    message
}

/// Build a journal as the engine writes one: a header, interactions, a
/// compaction checkpoint that archives the first ones, and a short live tail.
fn journal(directory: &Path, id: &str, filler: usize) -> PathBuf {
    let sessions = spore_harness::state::sessions_dir(directory);
    std::fs::create_dir_all(&sessions).unwrap();
    let path = sessions.join(format!("{id}.jsonl"));
    let mut session = Session::create_new(&path).unwrap();
    let mut entries =
        vec![json!({"type":"session","workspace":directory,"page_context_version":1})];
    let mut users = Vec::new();
    for index in 0..ARCHIVED_INTERACTIONS {
        let user = Message::user(format!("question {index}"));
        users.push(user.clone());
        // A prompt is identified by its record id, which is its position plus one.
        let prompt_id = entries.len() + 1;
        entries.push(json!({"type":"message","message":user}));
        let call_id = format!("call{index}");
        entries.push(json!({"type":"message","message":call(&call_id)}));
        entries.push(json!({"type":"tool_intent","id":call_id,"name":"bash"}));
        entries.push(json!({"type":"tool_outcome","id":call_id,
            "message":Message::tool(&call_id, format!("{index} {}", "o".repeat(filler)), false)}));
        entries.push(json!({"type":"reasoning","purpose":"summary","text":"r".repeat(filler / 4)}));
        entries.push(json!({"type":"message","message":Message::assistant_text(format!("answer {index} {}", "a".repeat(filler / 8)))}));
        entries.push(json!({"type":"usage","usage":{"input_tokens":10,"output_tokens":5,"cache_read_tokens":2,"cache_write_tokens":1}}));
        entries.push(json!({"type":"interaction_timing","prompt_id":prompt_id,"elapsed_ms":7,"status":"completed"}));
    }
    // The retained suffix starts at the live tail.
    let active_from = entries.len() + 2;
    let tail_user = Message::user("live question");
    let retained_users: Vec<Message> = users.clone();
    for entry in &entries {
        session.append(entry.clone()).unwrap();
    }
    session
        .append(json!({"type":"message","message":Message::assistant_text("pre-boundary note")}))
        .unwrap();
    let history = session.history().unwrap();
    let mut next = vec![Message::assistant_text("Summary of the early work")];
    next.extend(retained_users);
    next.push(history.last().unwrap().clone());
    let _ = (active_from, tail_user);
    let checkpoint = spore_agent::checkpoint_transition(session.records(), &history, &next)
        .unwrap()
        .unwrap();
    session
        .append(
            json!({"type":"context_checkpoint","through":checkpoint.through,
            "active_from":checkpoint.active_from,"summary":checkpoint.summary,
            "preserved_users":checkpoint.preserved_users}),
        )
        .unwrap();
    for entry in [
        json!({"type":"message","message":Message::user("live question")}),
        json!({"type":"message","message":call("live")}),
        json!({"type":"tool_intent","id":"live","name":"bash"}),
        json!({"type":"tool_outcome","id":"live","message":Message::tool("live", "live result", false)}),
        json!({"type":"message","message":Message::assistant_text("live answer")}),
        json!({"type":"usage","usage":{"input_tokens":20,"output_tokens":6,"cache_read_tokens":0,"cache_write_tokens":0}}),
    ] {
        session.append(entry).unwrap();
    }
    drop(session);
    path
}

/// A journal above the loader's size floor, so the lite path engages.
fn large(directory: &Path, id: &str) -> PathBuf {
    journal(directory, id, 40 * 1024)
}

#[test]
fn a_large_journal_loads_its_archive_as_stubs() {
    let root = tempfile::tempdir().unwrap();
    let path = large(root.path(), "Large001");
    assert!(std::fs::metadata(&path).unwrap().len() > 1024 * 1024);
    let lite = Session::open_active(&path).unwrap();
    let archive = lite.archive().expect("a stub archive").clone();
    assert!(archive.archived() > 0);
    let records = lite.records();
    assert!(records[..archive.archived()].iter().any(is_stub));
    // Nothing at or after the boundary is ever a stub.
    assert!(!records[archive.archived()..].iter().any(is_stub));
    // The reader returns the originals, and they are never stubs.
    let originals = archive.read(0, archive.archived()).unwrap();
    assert_eq!(originals.len(), archive.archived());
    assert!(!originals.iter().any(is_stub));
    drop(lite);
    let full = read_live_records(root.path(), "Large001").unwrap();
    assert_eq!(originals, full[..archive.archived()]);
}

#[test]
fn every_derived_answer_matches_the_full_load() {
    let root = tempfile::tempdir().unwrap();
    let path = large(root.path(), "Answer01");
    let lite = Session::open_active(&path).unwrap();
    assert!(lite.archive().is_some());
    let lite_records = lite.records().to_vec();
    let lite_history = lite.history().unwrap();
    let archive = lite.archive().cloned();
    let lite_end = pages::archived_end_with_archive(&lite_records, archive.as_ref()).unwrap();
    let lite_pages = pages::index_with_archive(&lite_records, archive.as_ref());
    drop(lite);
    let full = Session::open(&path).unwrap();
    assert!(full.archive().is_none());
    // The model context is identical.
    assert_eq!(lite_history, full.history().unwrap());
    // Page metadata is identical.
    assert_eq!(lite_pages, pages::index(full.records()));
    assert_eq!(lite_end, pages::archived_end(full.records()).unwrap());
    assert_eq!(
        pages::page_bounds(&lite_records),
        pages::page_bounds(full.records())
    );
    // Record count, ids, and every record after the boundary are identical.
    assert_eq!(lite_records.len(), full.records().len());
    assert_eq!(lite_records[lite_end..], full.records()[lite_end..]);
    // Validation reads the stubs and still accepts them.
    pages::validate_metadata_with_archive(&lite_records, archive.as_ref()).unwrap();
    // Timing and token numbers for an archived page match.
    for page in &lite_pages {
        assert_eq!(
            pages::elapsed_ms(&lite_records, page.prompt_id).unwrap(),
            pages::elapsed_ms(full.records(), page.prompt_id).unwrap()
        );
        let (lite_tokens, full_tokens) = (
            pages::turn_tokens(&lite_records, page.prompt_id).unwrap(),
            pages::turn_tokens(full.records(), page.prompt_id).unwrap(),
        );
        assert_eq!(lite_tokens, full_tokens);
    }
}

#[test]
fn an_open_tool_call_is_found_in_a_stubbed_journal() {
    let root = tempfile::tempdir().unwrap();
    let path = large(root.path(), "Calls001");
    let lite = Session::open_active(&path).unwrap();
    assert!(lite.archive().is_some());
    // Every archived call has its result, so nothing is pending.
    lite.require_complete_calls().unwrap();
}

#[test]
fn a_small_journal_loads_in_full() {
    let root = tempfile::tempdir().unwrap();
    let path = journal(root.path(), "Small001", 64);
    assert!(std::fs::metadata(&path).unwrap().len() < 1024 * 1024);
    let session = Session::open_active(&path).unwrap();
    assert!(session.archive().is_none());
    assert!(!session.records().iter().any(is_stub));
}

#[test]
fn a_journal_with_no_checkpoint_loads_in_full() {
    let root = tempfile::tempdir().unwrap();
    let sessions = spore_harness::state::sessions_dir(root.path());
    std::fs::create_dir_all(&sessions).unwrap();
    let path = sessions.join("Plain001.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":root.path(),"page_context_version":1}))
        .unwrap();
    for index in 0..30 {
        session
            .append(json!({"type":"message","message":Message::user(format!("{index} {}", "x".repeat(60 * 1024)))}))
            .unwrap();
    }
    drop(session);
    assert!(std::fs::metadata(&path).unwrap().len() > 1024 * 1024);
    let session = Session::open_active(&path).unwrap();
    assert!(session.archive().is_none());
    assert!(!session.records().iter().any(is_stub));
}

#[test]
fn a_stub_is_never_written() {
    let root = tempfile::tempdir().unwrap();
    let path = large(root.path(), "Stub0001");
    let mut session = Session::open_active(&path).unwrap();
    let stub = session
        .records()
        .iter()
        .find(|record| is_stub(record))
        .unwrap()
        .clone();
    let before = std::fs::read(&path).unwrap();
    let error = session.append(stub).unwrap_err();
    assert!(error.to_string().contains("stub"), "{error}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn full_records_give_the_original_journal_for_a_branch() {
    let root = tempfile::tempdir().unwrap();
    let path = large(root.path(), "Branch01");
    let lite = Session::open_active(&path).unwrap();
    assert!(lite.archive().is_some());
    let full = read_live_records(root.path(), "Branch01").unwrap();
    assert_eq!(lite.full_records().unwrap().as_ref(), full.as_slice());
    // A session that loaded in full hands back its own records without a copy.
    drop(lite);
    let plain = Session::open(&path).unwrap();
    assert!(matches!(
        plain.full_records().unwrap(),
        std::borrow::Cow::Borrowed(_)
    ));
}

#[test]
fn an_appended_record_after_a_stubbed_load_keeps_one_chain() {
    let root = tempfile::tempdir().unwrap();
    let path = large(root.path(), "Chain001");
    let mut session = Session::open_active(&path).unwrap();
    let before = session.records().len();
    session
        .append(json!({"type":"message","message":Message::user("after the load")}))
        .unwrap();
    assert_eq!(session.records().len(), before + 1);
    drop(session);
    // The next full load accepts the chain, so ids and parents are intact.
    let full = read_live_records(root.path(), "Chain001").unwrap();
    assert_eq!(full.len(), before + 1);
    assert_eq!(full.last().unwrap()["message"]["text"], "after the load");
}

#[test]
fn the_archive_reader_stays_valid_after_the_path_is_renamed() {
    let root = tempfile::tempdir().unwrap();
    let path = large(root.path(), "Rename01");
    let session = Session::open_active(&path).unwrap();
    let archive: ArchiveReader = session.archive().unwrap().clone();
    let expected = archive.read(0, 3).unwrap();
    let moved = path.with_extension("moved");
    std::fs::rename(&path, &moved).unwrap();
    assert_eq!(archive.read(0, 3).unwrap(), expected);
}

#[test]
fn an_out_of_range_archive_read_is_an_error() {
    let root = tempfile::tempdir().unwrap();
    let path = large(root.path(), "Range001");
    let session = Session::open_active(&path).unwrap();
    let archive = session.archive().unwrap();
    assert!(archive.read(0, archive.archived()).is_ok());
    assert!(archive.read(0, archive.archived() + 1).is_err());
    assert!(archive.read(5, 2).is_err());
    assert!(archive.read(3, 3).unwrap().is_empty());
}

#[test]
fn a_live_read_during_a_turn_returns_stubs_and_a_working_reader() {
    let root = tempfile::tempdir().unwrap();
    large(root.path(), "Live0001");
    let (records, archive) = read_live_lite(root.path(), "Live0001").unwrap();
    let archive = archive.expect("an archive reader");
    assert!(records[..archive.archived()].iter().any(is_stub));
    let full = read_live_records(root.path(), "Live0001").unwrap();
    assert_eq!(records.len(), full.len());
    assert_eq!(
        archive.read(0, archive.archived()).unwrap(),
        full[..archive.archived()]
    );
    assert_eq!(records[archive.archived()..], full[archive.archived()..]);
}

#[test]
fn a_corrupt_chain_is_still_rejected_by_the_stubbed_load() {
    let root = tempfile::tempdir().unwrap();
    let path = large(root.path(), "Bad00001");
    let mut bytes = std::fs::read(&path).unwrap();
    // Break the parent link of a record deep inside the archived part.
    let text = String::from_utf8(bytes.clone()).unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    let mut broken: Value = serde_json::from_str(lines[200]).unwrap();
    broken["parent"] = json!(7);
    let broken = broken.to_string();
    lines[200] = &broken;
    bytes = (lines.join("\n") + "\n").into_bytes();
    std::fs::write(&path, bytes).unwrap();
    assert!(Session::open_active(&path).is_err());
}

#[test]
fn a_torn_final_append_is_repaired_as_before() {
    let root = tempfile::tempdir().unwrap();
    let path = large(root.path(), "Torn0001");
    let complete = std::fs::metadata(&path).unwrap().len();
    {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"version\":1,\"id\":")
            .unwrap();
    }
    let session = Session::open_active(&path).unwrap();
    assert!(session.archive().is_some());
    drop(session);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), complete);
}

#[test]
fn a_reset_checkpoint_restores_the_original_archive() {
    let root = tempfile::tempdir().unwrap();
    let path = large(root.path(), "Reset001");
    // Damage only the checkpoint, so the original conversation is intact.
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let index = lines
        .iter()
        .rposition(|line| line.contains("\"type\":\"context_checkpoint\""))
        .unwrap();
    let mut record: Value = serde_json::from_str(&lines[index]).unwrap();
    record["entry"]["through"] = json!(99_999);
    record["entry"]["active_from"] = json!(100_000);
    lines[index] = record.to_string();
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    let expected = {
        let full = Session::open(&path).unwrap();
        full.history().unwrap()
    };
    let lite = Session::open_active(&path).unwrap();
    // The checkpoint is invalid, so the context comes from the original records.
    assert!(lite.archive().is_none());
    assert_eq!(lite.history().unwrap(), expected);
    assert!(!lite.records().iter().any(is_stub));
}
