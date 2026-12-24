//! MEM-04 E4: new checkpoints release archived bodies at the next idle point.
use serde_json::json;
use spore_agent::SessionStore;
use spore_harness::{
    pages,
    sessions::{Session, is_stub},
};

fn append(session: &mut Session, role: &str, text: &str) {
    session
        .append(json!({"type":"message", "message":{"role":role,"text":text}}))
        .unwrap();
}

#[test]
fn new_checkpoints_move_the_idle_boundary_without_changing_journal_or_context() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Idle0001.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    append(&mut session, "user", &"u".repeat(100_000));
    append(&mut session, "assistant", &"a".repeat(100_000));
    append(&mut session, "user", "active");
    assert!(
        !session.archive_idle().unwrap(),
        "no checkpoint, no archive"
    );
    session
        .append(json!({"type":"context_checkpoint", "through":1,
        "active_from":3, "summary":"first summary"}))
        .unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let context = session.history().unwrap();
    assert!(session.archive_idle().unwrap());
    assert_eq!(session.archive().unwrap().archived(), 2);
    assert!(is_stub(&session.records()[0]));
    assert!(is_stub(&session.records()[1]));
    assert!(!is_stub(&session.records()[2]));
    assert_eq!(session.record_count(), 4);
    assert_eq!(session.history().unwrap(), context);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(
        !session.archive_idle().unwrap(),
        "same checkpoint changes nothing"
    );

    append(&mut session, "assistant", "answer");
    append(&mut session, "user", "next prompt");
    session
        .append(json!({"type":"context_checkpoint", "through":3,
        "active_from":6, "summary":"second summary"}))
        .unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let context = session.history().unwrap();
    assert!(session.archive_idle().unwrap());
    assert_eq!(session.archive().unwrap().archived(), 5);
    assert!(
        is_stub(&session.records()[2]),
        "newly archived prompt left memory"
    );
    assert_eq!(session.record_count(), 7);
    assert_eq!(session.history().unwrap(), context);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    let full = session.full_records().unwrap();
    assert_eq!(pages::restore(&full).unwrap(), context);
}

#[test]
fn external_records_get_one_offset_after_repeated_sync_and_idle_updates() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Idle0003.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    let handle = session.handle();
    for entry in [
        json!({"type":"message","message":{"role":"user","text":"external prompt"}}),
        json!({"type":"message","message":{"role":"assistant","text":"external reply"}}),
        json!({"type":"message","message":{"role":"user","text":"active prompt"}}),
        json!({"type":"context_checkpoint","through":1,"active_from":3,"summary":"external checkpoint"}),
    ] {
        handle.append(entry).unwrap();
    }
    session.sync_external();
    session.sync_external();
    let originals = session.records().to_vec();
    let bytes = std::fs::read(&path).unwrap();
    assert!(session.archive_idle().unwrap());
    assert!(!session.archive_idle().unwrap());
    assert_eq!(session.record_count(), 4);
    let archive = session.archive().unwrap();
    assert_eq!(archive.archived(), 2);
    assert_eq!(archive.read(0, 1).unwrap(), originals[..1]);
    assert_eq!(archive.read(1, 2).unwrap(), originals[1..2]);
    assert_eq!(session.full_records().unwrap().as_ref(), originals);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn an_invalid_checkpoint_keeps_the_original_in_memory_and_on_disk() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Idle0002.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    append(&mut session, "user", "first");
    append(&mut session, "assistant", "reply");
    append(&mut session, "user", "second");
    session
        .append(json!({"type":"context_checkpoint", "through":2,
        "active_from":3, "summary":"invalid prompt boundary"}))
        .unwrap();
    let records = session.records().to_vec();
    let bytes = std::fs::read(&path).unwrap();
    assert!(session.archive_idle().is_err());
    assert_eq!(session.records(), records);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(session.archive().is_none());
}
