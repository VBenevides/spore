use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::sessions::{Session, read_live_records};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

const LIMIT: u64 = 64 * 1024 * 1024;

/// Append valid filler records until the journal is close to `target` bytes.
/// One record stays below the 2 MiB per-record limit. The last short record is
/// omitted when fewer bytes remain than its JSON envelope needs.
fn fill_to(path: &Path, mut id: usize, target: u64) {
    let mut file = OpenOptions::new().append(true).open(path).unwrap();
    let mut length = file.metadata().unwrap().len();
    while length < target {
        id += 1;
        let parent = if id == 1 { Value::Null } else { json!(id - 1) };
        let probe = serde_json::to_string(&json!({
            "version": 1,
            "id": id,
            "parent": parent,
            "entry": {"type": "note", "text": ""},
        }))
        .unwrap();
        let overhead = probe.len() as u64 + 1;
        let left = target - length;
        if left < overhead {
            break;
        }
        let text = "x".repeat((left - overhead).min(1_800_000) as usize);
        let line = serde_json::to_string(&json!({
            "version": 1,
            "id": id,
            "parent": parent,
            "entry": {"type": "note", "text": text},
        }))
        .unwrap();
        assert_eq!(line.len() as u64 + 1, overhead + text.len() as u64);
        file.write_all(line.as_bytes()).unwrap();
        file.write_all(b"\n").unwrap();
        length += line.len() as u64 + 1;
    }
}

fn filled_journal(root: &Path, remaining: u64) -> (std::path::PathBuf, usize) {
    let path = root.join("session.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":"/work","page_context_version":1}))
        .unwrap();
    let count = session.record_count();
    drop(session);
    fill_to(&path, count, LIMIT - remaining);
    (path, count)
}

#[test]
fn a_full_journal_rolls_over_before_appending_and_keeps_the_record() {
    let root = tempfile::tempdir().unwrap();
    let (path, count) = filled_journal(root.path(), 1024);
    let mut session = Session::open(&path).unwrap();
    let old_count = session.record_count();
    let before = fs::metadata(&path).unwrap().len();
    assert!(before < LIMIT && before > LIMIT - 64 * 1024);

    session
        .append(json!({"type":"message","message":{"role":"user","text":"keep this prompt"}}))
        .unwrap();
    let prompt_id = session.record_count() as u64;
    session
        .append(json!({
            "type":"message",
            "message":{"role":"assistant","text":"z".repeat(8192)}
        }))
        .unwrap();
    session
        .append(json!({
            "type":"interaction_timing",
            "prompt_id": prompt_id,
            "elapsed_ms": 12,
            "status": "completed"
        }))
        .unwrap();

    let after = fs::metadata(&path).unwrap().len();
    assert!(after < 64 * 1024, "rollover kept {after} bytes");
    assert!(after < before);
    let records = read_live_records(root.path(), "session").unwrap();
    assert_eq!(records.len(), old_count + 3);
    assert_eq!(records[0]["workspace"], "/work");
    assert!(
        records[1..old_count]
            .iter()
            .all(|record| record["type"] == "rollover"),
        "old filler records must become position-preserving tombstones"
    );
    assert_eq!(records[old_count]["message"]["text"], "keep this prompt");
    assert_eq!(records[old_count + 1]["message"]["text"], "z".repeat(8192));
    assert_eq!(records[old_count + 2]["prompt_id"], prompt_id);
    assert_eq!(count, 1);
    // The rewritten journal is valid and keeps the current page and timing.
    drop(session);
    let reopened = Session::open(&path).unwrap();
    let history = reopened.history().unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].text, "keep this prompt");
    assert_eq!(history[1].text, "z".repeat(8192));
    assert_eq!(
        spore_harness::pages::elapsed_ms(reopened.records(), prompt_id).unwrap(),
        Some(12)
    );
}

#[test]
fn checking_a_prompt_rolls_over_without_writing_it() {
    let root = tempfile::tempdir().unwrap();
    let (path, _) = filled_journal(root.path(), 1024);
    let mut session = Session::open(&path).unwrap();
    let old_count = session.record_count();
    let prompt = json!({
        "type":"message",
        "message":{"role":"user","text":"p".repeat(4096)}
    });
    session.check_append(prompt.clone()).unwrap();
    let after = fs::metadata(&path).unwrap().len();
    assert!(after < 64 * 1024, "preflight rollover left {after} bytes");
    assert_eq!(session.record_count(), old_count);
    session.append(prompt).unwrap();
    let records = read_live_records(root.path(), "session").unwrap();
    assert_eq!(records.len(), old_count + 1);
    assert_eq!(records[old_count]["message"]["text"], "p".repeat(4096));
    assert_eq!(records[old_count - 1]["type"], "rollover");
}


#[test]
fn a_shared_handle_rolls_over_and_the_owner_keeps_the_same_chain() {
    let root = tempfile::tempdir().unwrap();
    let (path, _) = filled_journal(root.path(), 1024);
    let mut session = Session::open(&path).unwrap();
    let old_count = session.record_count();
    let handle = session.handle();
    // A small handle page is already on disk when the next one rolls over.
    let small = "small before rollover";
    handle
        .append(json!({"type":"message","message":{"role":"user","text":small}}))
        .unwrap();
    let from_handle = format!("from handle {}", "h".repeat(4096));
    handle
        .append(json!({"type":"message","message":{"role":"user","text":from_handle}}))
        .unwrap();
    let after_handle = fs::metadata(&path).unwrap().len();
    assert!(after_handle < 64 * 1024, "handle rollover left {after_handle}");
    let records = read_live_records(root.path(), "session").unwrap();
    assert_eq!(records.len(), old_count + 2);
    assert_eq!(records[old_count]["message"]["text"], small);
    assert_eq!(records[old_count + 1]["message"]["text"], from_handle);
    assert_eq!(records[1]["type"], "rollover");
    // The owner sees the rolled history immediately and can append on top.
    assert_eq!(session.history().unwrap().last().unwrap().text, from_handle);
    let new_text = "n".repeat(4096);
    session
        .append(json!({"type":"message","message":{"role":"assistant","text":new_text}}))
        .unwrap();
    let records = read_live_records(root.path(), "session").unwrap();
    assert_eq!(records.len(), old_count + 3);
    assert_eq!(records[old_count + 2]["message"]["text"], new_text);
    drop(session);
    let reopened = Session::open(&path).unwrap();
    assert_eq!(reopened.history().unwrap().len(), 3);
}

#[test]
fn rollover_keeps_recent_pages_and_drops_old_ones() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":"/work","page_context_version":1}))
        .unwrap();
    session
        .append(json!({"type":"message","message":{"role":"user","text":"ancient question"}}))
        .unwrap();
    session
        .append(json!({"type":"message","message":{"role":"assistant","text":"ancient answer"}}))
        .unwrap();
    let count = session.record_count();
    drop(session);
    fill_to(&path, count, LIMIT - 128 * 1024);
    let mut session = Session::open(&path).unwrap();
    session
        .append(json!({"type":"message","message":{"role":"user","text":"recent question"}}))
        .unwrap();
    session
        .append(json!({"type":"message","message":{"role":"assistant","text":"recent answer"}}))
        .unwrap();
    // The next prompt crosses the limit, so the old page and filler vanish
    // while the recent page and the new prompt stay.
    let new_question = format!("new question {}", "n".repeat(160 * 1024));
    session
        .append(json!({"type":"message","message":{"role":"user","text":new_question}}))
        .unwrap();
    let records = read_live_records(root.path(), "session").unwrap();
    let texts: Vec<&str> = records
        .iter()
        .filter_map(|record| record["message"]["text"].as_str())
        .collect();
    assert!(!texts.contains(&"ancient question"), "{texts:?}");
    assert!(!texts.contains(&"ancient answer"), "{texts:?}");
    assert_eq!(texts.len(), 3);
    assert_eq!(texts[0], "recent question");
    assert_eq!(texts[1], "recent answer");
    assert!(texts[2].starts_with("new question "));
    assert!(fs::metadata(&path).unwrap().len() < 512 * 1024);
    drop(session);
    let reopened = Session::open(&path).unwrap();
    assert_eq!(reopened.history().unwrap().len(), 3);
}

#[test]
fn rollover_preserves_model_and_thinking_state() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":"/work","page_context_version":1}))
        .unwrap();
    session
        .append(json!({"type":"model","provider":"openai-api","model":"test","thinking":"high","pinned":true}))
        .unwrap();
    session
        .append(json!({"type":"thinking","effort":"low"}))
        .unwrap();
    let count = session.record_count();
    drop(session);
    fill_to(&path, count, LIMIT - 1024);
    let mut session = Session::open(&path).unwrap();
    let new_text = "n".repeat(4096);
    session
        .append(json!({"type":"message","message":{"role":"user","text":new_text}}))
        .unwrap();
    let records = read_live_records(root.path(), "session").unwrap();
    assert_eq!(records[1]["type"], "model");
    assert_eq!(records[2]["type"], "thinking");
    assert_eq!(records.last().unwrap()["message"]["text"], new_text);
    assert_eq!(records[count]["type"], "rollover");
}
