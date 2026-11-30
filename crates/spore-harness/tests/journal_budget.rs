use serde_json::json;
use spore_agent::SessionStore;
use spore_harness::sessions::Session;

#[test]
fn a_full_journal_refuses_more_records_before_writing() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    let mut session = Session::open(&path).unwrap();
    // A sparse file supplies the size boundary without a large allocation.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(64 * 1024 * 1024)
        .unwrap();
    assert!(session.append(json!({"type":"note"})).is_err());
}
