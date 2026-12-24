//! A large journal with a context checkpoint loads its archived records as
//! stubs. These cases prove that the stubs change no answer a reader depends
//! on, and that the original records stay reachable from disk.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use spore_agent::SessionStore;
use spore_agent::native::{Composition, Source};
use spore_harness::{application::Application, config::Config};
use spore_harness::{
    pages,
    sessions::{ArchiveReader, IdleJournal, Session, is_stub, read_live_lite, read_live_records},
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

#[test]
fn projection_append_keeps_the_archived_history_cache_valid() {
    let root = tempfile::tempdir().unwrap();
    let path = large(root.path(), "Proj0001");
    let mut lite = Session::open_active(&path).unwrap();
    assert!(lite.archive().is_some());
    let before = lite.history().unwrap();
    lite.append(json!({
        "type": "pi_session",
        "identity": {"model": "fixture"},
        "history_count": 0,
        "history_sha256": "00",
        "data": {"entries": []}
    }))
    .unwrap();
    let after = lite.history().unwrap();
    assert_eq!(before, after);
    drop(lite);
    let full = Session::open(&path).unwrap();
    assert_eq!(full.history().unwrap(), after);
}

fn slim_identity() -> Value {
    let composition = Composition {
        preset: Source::Pi,
        ..Default::default()
    }
    .resolved();
    json!({
        "implementation": "rust-pi-v1",
        "composition": composition,
        "system": "fixture",
        "tools": [],
        "model": "fixture"
    })
}

fn slim_backend() -> Value {
    let mut backend = Composition {
        preset: Source::Pi,
        ..Default::default()
    }
    .resolved();
    backend["implementation"] = json!("rust-pi-v1");
    backend
}

fn history_digest(history: &[Message]) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(history).expect("serializable history"))
    )
}

struct SlimFixture {
    path: PathBuf,
    id: String,
    state: PathBuf,
    first_projection: usize,
    second_projection: usize,
    expected_history: Vec<Message>,
}

fn slim_fixture(root: &Path, id: &str, filler: usize) -> SlimFixture {
    let workspace = root.join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    let state = root.join("state");
    let sessions = spore_harness::state::sessions_dir(&state);
    std::fs::create_dir_all(&sessions).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = sessions.join(format!("{id}.jsonl"));
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({
            "type":"session",
            "workspace":workspace,
            "page_context_version":1,
            "agent_backend":slim_backend()
        }))
        .unwrap();
    let identity = slim_identity();
    let mut first_projection = None;
    let mut second_projection = None;
    for index in 0..30 {
        let prompt_id = session.record_count() + 1;
        session
            .append(json!({
                "type":"message",
                "message":Message::user(format!("question {index}"))
            }))
            .unwrap();
        if index == 4 {
            let call_id = format!("call{index}");
            let mut call = Message::assistant_text("checking the workspace");
            call.tool_calls.push(ToolCall {
                id: call_id.clone(),
                name: "bash".into(),
                arguments: json!({"command":"echo fixture"}),
            });
            session
                .append(json!({"type":"message","message":call}))
                .unwrap();
            session
                .append(json!({"type":"tool_intent","id":call_id,"name":"bash"}))
                .unwrap();
            session
                .append(json!({
                    "type":"tool_outcome",
                    "id":call_id,
                    "message":Message::tool(
                        &call_id,
                        format!("result {index} {}", "o".repeat(filler)),
                        false
                    )
                }))
                .unwrap();
            session
                .append(json!({
                    "type":"message",
                    "message":Message::assistant_text(format!("answer {index}"))
                }))
                .unwrap();
        } else {
            session
                .append(json!({
                    "type":"message",
                    "message":Message::assistant_text(format!(
                        "answer {index} {}",
                        "a".repeat(filler)
                    ))
                }))
                .unwrap();
        }
        session
            .append(json!({
                "type":"interaction_timing",
                "prompt_id":prompt_id,
                "elapsed_ms":7,
                "status":"completed"
            }))
            .unwrap();
        if index == 11 {
            let history = session.history().unwrap();
            let record = json!({
                "type":"pi_session",
                "identity":identity,
                "history_count":history.len(),
                "history_sha256":history_digest(&history),
                "context_tokens":100,
                "data":{
                    "header":{"type":"session","implementation":"rust-pi-v1"},
                    "entries":[{"type":"compaction",
                        "messages":[Message::assistant_text("first summary")]}]
                }
            });
            first_projection = Some(session.record_count());
            session.append(record).unwrap();
        }
        if index == 23 {
            let history = session.history().unwrap();
            let record = json!({
                "type":"pi_session",
                "identity":identity,
                "history_count":history.len(),
                "history_sha256":history_digest(&history),
                "context_tokens":200,
                "data":{"entries":[{"type":"compaction",
                    "messages":[Message::assistant_text("second summary")]}]}
            });
            second_projection = Some(session.record_count());
            session.append(record).unwrap();
        }
    }
    let prompt_id = session.record_count() + 1;
    session
        .append(json!({"type":"message","message":Message::user("live question")}))
        .unwrap();
    session
        .append(json!({
            "type":"message",
            "message":Message::assistant_text("live answer")
        }))
        .unwrap();
    session
        .append(json!({
            "type":"interaction_timing",
            "prompt_id":prompt_id,
            "elapsed_ms":7,
            "status":"completed"
        }))
        .unwrap();
    let expected_history = session.history().unwrap();
    drop(session);
    SlimFixture {
        path,
        id: id.to_owned(),
        state,
        first_projection: first_projection.expect("first projection"),
        second_projection: second_projection.expect("second projection"),
        expected_history,
    }
}

#[test]
fn a_large_slim_journal_loads_its_prefix_as_stubs() {
    let root = tempfile::tempdir().unwrap();
    let fixture = slim_fixture(root.path(), "Slim0001", 40 * 1024);
    assert!(std::fs::metadata(&fixture.path).unwrap().len() > 1024 * 1024);
    let full = read_live_records(&fixture.state, &fixture.id).unwrap();
    let lite = Session::open_active(&fixture.path).unwrap();
    let archive = lite.archive().expect("a slim archive").clone();
    assert_eq!(archive.archived(), fixture.second_projection);
    assert_eq!(
        archive.read(0, archive.archived()).unwrap(),
        full[..fixture.second_projection]
    );
    for (index, record) in full[..fixture.second_projection].iter().enumerate() {
        if matches!(
            spore_agent::journal::kind(record),
            Some("message" | "tool_outcome")
        ) || record["type"] == "pi_session"
        {
            assert!(
                is_stub(&lite.records()[index]),
                "record {index} was not stubbed"
            );
        }
    }
    // The first projection is archived but keeps the header later deltas use.
    let first = &lite.records()[fixture.first_projection];
    assert!(is_stub(first));
    assert_eq!(first["data"]["header"]["type"], "session");
    // The latest projection and the messages after it stay live.
    assert!(
        !lite.records()[fixture.second_projection..]
            .iter()
            .any(is_stub)
    );
    assert_eq!(
        lite.records()[fixture.second_projection..],
        full[fixture.second_projection..]
    );
    assert_eq!(lite.history().unwrap(), fixture.expected_history);
    assert_eq!(lite.full_records().unwrap().as_ref(), full.as_slice());

    let bounds = pages::page_bounds(lite.records());
    let (start, end, _) = bounds[0];
    let page = archive.read(start, end.min(archive.archived())).unwrap();
    assert_eq!(page, full[start..end]);
    assert_eq!(
        pages::index_with_archive(lite.records(), Some(&archive)),
        pages::index(&full)
    );
    drop(lite);

    let (live_records, live_archive) = read_live_lite(&fixture.state, &fixture.id).unwrap();
    let live_archive = live_archive.expect("live slim archive");
    assert_eq!(live_archive.archived(), fixture.second_projection);
    assert_eq!(live_records.len(), full.len());
    assert!(
        !live_records[fixture.second_projection..]
            .iter()
            .any(is_stub)
    );
    assert_eq!(
        live_archive.read(0, live_archive.archived()).unwrap(),
        full[..fixture.second_projection]
    );
}


#[test]
fn slim_archive_pruning_shortens_tools_and_updates_projection_hashes() {
    let root = tempfile::tempdir().unwrap();
    let fixture = slim_fixture(root.path(), "Slim0005", 40 * 1024);
    let before = read_live_records(&fixture.state, &fixture.id).unwrap();
    let tool_index = before
        .iter()
        .position(|record| record["type"] == "tool_outcome")
        .expect("fixture tool outcome");
    let old_len = before[tool_index]["message"]["text"]
        .as_str()
        .unwrap()
        .len();
    assert!(old_len > 32 * 1024);
    let before_size = std::fs::metadata(&fixture.path).unwrap().len();

    let mut maintenance = IdleJournal::open(&fixture.path).unwrap().unwrap();
    let (pruned, saved) = maintenance.prune_archived_tools(1024).unwrap();
    assert_eq!(pruned, 1);
    assert!(saved > 0);
    drop(maintenance);
    assert!(std::fs::metadata(&fixture.path).unwrap().len() < before_size);

    let after = read_live_records(&fixture.state, &fixture.id).unwrap();
    assert_eq!(after.len(), before.len());
    let text = after[tool_index]["message"]["text"].as_str().unwrap();
    assert!(text.len() < old_len, "{}", text.len());
    assert!(text.contains("archived tool output pruned"));
    // The latest projection hash was refreshed to name the shortened prefix
    // history, while its compacted payload and later live records stay intact.
    let latest = &after[fixture.second_projection];
    let live = Session::open_active(&fixture.path).unwrap();
    let history = live.history().unwrap();
    let count = latest["history_count"].as_u64().unwrap() as usize;
    assert!(count <= history.len());
    assert_eq!(
        latest["history_sha256"].as_str().unwrap(),
        history_digest(&history[..count])
    );
    assert!(latest["data"]["entries"].is_array());
    assert_eq!(history[history.len() - 2].text, "live question");
    assert_eq!(history.last().unwrap().text, "live answer");
    drop(live);

    // Lite loading still accepts the projection and pages still render the
    // shortened archived output.
    let lite = Session::open_active(&fixture.path).unwrap();
    assert!(lite.archive().is_some());
    assert_eq!(
        lite.records()[fixture.second_projection..],
        after[fixture.second_projection..]
    );
    let archive = lite.archive().unwrap();
    let archived = archive.read(0, archive.archived()).unwrap();
    assert_eq!(
        archived[tool_index]["message"]["text"].as_str().unwrap(),
        text
    );
    let (records, live_archive) =
        spore_harness::sessions::read_live_lite(&fixture.state, &fixture.id).unwrap();
    assert!(live_archive.is_some());
    assert_eq!(records.len(), after.len());

    // A second pass changes no byte.
    drop(lite);
    let once = std::fs::read(&fixture.path).unwrap();
    let mut maintenance = IdleJournal::open(&fixture.path).unwrap().unwrap();
    assert_eq!(maintenance.prune_archived_tools(1024).unwrap(), (0, 0));
    drop(maintenance);
    assert_eq!(std::fs::read(&fixture.path).unwrap(), once);
}

#[test]
fn only_the_latest_projection_keeps_a_full_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let fixture = slim_fixture(root.path(), "Slim0006", 40 * 1024);
    let records = read_live_records(&fixture.state, &fixture.id).unwrap();
    assert!(records[fixture.second_projection]["data"]["entries"].is_array());
    let older = &records[fixture.first_projection];
    assert_eq!(older["type"], "pi_session");
    assert!(older["data"].get("entries").is_none(), "{older}");
    assert_eq!(older["data"]["header"]["type"], "session");
    assert!(records[fixture.first_projection..fixture.second_projection]
        .iter()
        .all(|record| record["type"] != "pi_session"
            || record["data"].get("entries").is_none()));
    let session = Session::open_active(&fixture.path).unwrap();
    assert_eq!(session.history().unwrap(), fixture.expected_history);
}


#[test]
fn cleanup_compacts_legacy_full_projection_snapshots() {
    let root = tempfile::tempdir().unwrap();
    let fixture = slim_fixture(root.path(), "Slim0007", 40 * 1024);
    let mut records = read_live_records(&fixture.state, &fixture.id).unwrap();
    assert!(records[fixture.first_projection]["data"].get("entries").is_none());
    // Recreate an older journal that still stored every projection payload.
    let history = pages::restore(&records[..fixture.first_projection]).unwrap();
    let mut first = records[fixture.first_projection].clone();
    first["history_count"] = json!(history.len());
    first["history_sha256"] = json!(history_digest(&history));
    first["data"]["entries"] =
        json!([{"type":"compaction","messages":[Message::assistant_text("first summary")]}]);
    records[fixture.first_projection] = first;
    let encoded: Vec<String> = records
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            serde_json::to_string(&json!({
                "version":1,
                "id":index+1,
                "parent":(index>0).then_some(index),
                "entry":entry,
            }))
            .unwrap()
        })
        .collect();
    std::fs::write(&fixture.path, encoded.join("\n") + "\n").unwrap();
    let before_size = std::fs::metadata(&fixture.path).unwrap().len();
    let expected_history = Session::open_active(&fixture.path)
        .unwrap()
        .history()
        .unwrap();

    let mut maintenance = IdleJournal::open(&fixture.path).unwrap().unwrap();
    let (pruned, saved) = maintenance.prune_archived_tools(0).unwrap();
    assert_eq!(pruned, 0);
    assert!(saved > 0);
    drop(maintenance);
    assert!(std::fs::metadata(&fixture.path).unwrap().len() < before_size);
    let after = read_live_records(&fixture.state, &fixture.id).unwrap();
    assert_eq!(after.len(), records.len());
    assert!(after[fixture.first_projection]["data"].get("entries").is_none());
    assert!(after[fixture.second_projection]["data"]["entries"].is_array());
    let session = Session::open_active(&fixture.path).unwrap();
    assert_eq!(session.history().unwrap(), expected_history);
    assert!(session.archive().is_some());
    drop(session);
    let once = std::fs::read(&fixture.path).unwrap();
    let mut maintenance = IdleJournal::open(&fixture.path).unwrap().unwrap();
    assert_eq!(maintenance.prune_archived_tools(0).unwrap(), (0, 0));
    drop(maintenance);
    assert_eq!(std::fs::read(&fixture.path).unwrap(), once);
}

#[test]
fn a_mismatched_slim_projection_falls_back_to_the_full_load() {
    let root = tempfile::tempdir().unwrap();
    let fixture = slim_fixture(root.path(), "Slim0002", 40 * 1024);
    let base = std::fs::read_to_string(&fixture.path).unwrap();
    let broken = root.path().join("broken.jsonl");
    for (name, mutate) in [
        (
            "identity",
            Box::new(|entry: &mut Value| {
                entry["identity"]["composition"]["preset"] = json!("spore-regular");
            }) as Box<dyn Fn(&mut Value)>,
        ),
        (
            "count",
            Box::new(|entry: &mut Value| {
                let count = entry["history_count"].as_u64().unwrap();
                entry["history_count"] = json!(count + 1);
            }),
        ),
        (
            "hash",
            Box::new(|entry: &mut Value| {
                entry["history_sha256"] = json!("0".repeat(64));
            }),
        ),
    ] {
        let mut lines: Vec<String> = base.lines().map(str::to_owned).collect();
        let mut record: Value = serde_json::from_str(&lines[fixture.second_projection]).unwrap();
        mutate(&mut record["entry"]);
        lines[fixture.second_projection] = record.to_string();
        std::fs::write(&broken, lines.join("\n") + "\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let session = Session::open_active(&broken).unwrap();
        assert!(session.archive().is_none(), "{name}");
        assert!(!session.records().iter().any(is_stub), "{name}");
        assert_eq!(
            session.history().unwrap(),
            fixture.expected_history,
            "{name}"
        );
        drop(session);
    }
}

#[test]
fn a_small_slim_journal_and_unreadable_journal_use_the_normal_path() {
    let root = tempfile::tempdir().unwrap();
    let fixture = slim_fixture(root.path(), "Slim0003", 64);
    assert!(std::fs::metadata(&fixture.path).unwrap().len() < 1024 * 1024);
    let session = Session::open_active(&fixture.path).unwrap();
    assert!(session.archive().is_none());
    assert!(!session.records().iter().any(is_stub));
    assert_eq!(session.history().unwrap(), fixture.expected_history);
    drop(session);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fixture.path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let lite = Session::open_active(&fixture.path)
            .err()
            .expect("unsafe journal permissions are rejected");
        let full = Session::open(&fixture.path)
            .err()
            .expect("unsafe journal permissions are rejected");
        assert_eq!(lite.to_string(), full.to_string());
        assert!(lite.to_string().contains("owner-only"));
    }
}

#[tokio::test]
async fn a_branch_from_a_stubbed_slim_load_matches_the_full_source() {
    let root = tempfile::tempdir().unwrap();
    let fixture = slim_fixture(root.path(), "Slim0004", 40 * 1024);
    let script = root.path().join("script.json");
    std::fs::write(&script, "[]").unwrap();
    let config = Config {
        workspace: root.path().join("work"),
        state_dir: fixture.state.clone(),
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        agent_backend: Composition {
            preset: Source::Pi,
            ..Default::default()
        },
        ..Default::default()
    };
    let source_before = read_live_records(&fixture.state, &fixture.id).unwrap();
    let mut app = Application::open(config, std::env::current_exe().unwrap(), Some(&fixture.id))
        .await
        .unwrap();
    assert!(
        app.display_archive().is_some(),
        "the active application must keep the slim archive"
    );
    let snapshot = app.branch_session(1, Some("after archive")).await.unwrap();
    let branch = &snapshot["branch"];
    assert_eq!(branch["label"], "after archive");
    assert_eq!(branch["page"], 1);
    assert_eq!(branch["tools_replayed"], false);
    let branch_id = branch["session"].as_str().unwrap();
    let count = branch["records"].as_u64().unwrap() as usize;
    let end = pages::page_bounds(&source_before)[0].1;
    assert_eq!(count, end);
    let branch_records = read_live_records(&fixture.state, branch_id).unwrap();
    assert_eq!(branch_records.len(), end + 1);
    assert_eq!(branch_records[1..end], source_before[1..end]);
    assert_eq!(branch_records[end]["type"], "branch_ready");
    // The source journal stays byte-for-byte unchanged.
    assert_eq!(
        read_live_records(&fixture.state, &fixture.id).unwrap(),
        source_before
    );
    app.shutdown().await.unwrap();
}
