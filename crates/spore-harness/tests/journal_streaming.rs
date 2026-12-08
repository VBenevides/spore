//! The journal reader parses one line at a time. These cases pin the behavior
//! that streaming must keep: an empty file, a record larger than the read
//! buffer, and a torn final append.
use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::{sessions, sessions::Session, state};

fn seeded(state_dir: &std::path::Path, id: &str, records: &[Value]) -> std::path::PathBuf {
    let path = state::session_path(state_dir, id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut session = Session::open(&path).unwrap();
    for record in records {
        session
            .append(record.clone())
            .expect("the fixture record is valid");
    }
    drop(session);
    path
}

fn user(text: &str) -> Value {
    json!({"type":"message","message":{"role":"user","text":text}})
}

#[test]
fn an_empty_journal_reads_as_no_records() {
    let directory = tempfile::tempdir().unwrap();
    let state_dir = directory.path();
    let path = state::session_path(state_dir, "Empty111");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    Session::open(&path).unwrap();

    assert!(
        sessions::read_live_records(state_dir, "Empty111")
            .unwrap()
            .is_empty()
    );
    assert!(Session::open(&path).unwrap().records().is_empty());
}

#[test]
fn a_record_larger_than_the_read_buffer_still_parses() {
    let directory = tempfile::tempdir().unwrap();
    let text = "y".repeat(256 * 1024);
    let path = seeded(directory.path(), "Large111", &[user(&text), user("after")]);

    let records = sessions::read_live_records(directory.path(), "Large111").unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(
        records[0]["message"]["text"].as_str().unwrap().len(),
        text.len()
    );
    assert_eq!(records[1]["message"]["text"], "after");

    let session = Session::open(&path).unwrap();
    assert_eq!(session.records().len(), 2);
    assert_eq!(session.history().unwrap().len(), 2);
}

#[test]
fn read_live_records_ignores_a_torn_tail_and_keeps_the_chain() {
    use std::io::Write;
    let directory = tempfile::tempdir().unwrap();
    let state_dir = directory.path();
    let path = seeded(state_dir, "Torn1111", &[user("first"), user("second")]);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"version\":1,\"id\":3")
        .unwrap();

    let records = sessions::read_live_records(state_dir, "Torn1111").unwrap();
    assert_eq!(records.len(), 2, "the torn append stays out of the list");
    assert_eq!(records[1]["message"]["text"], "second");
}

#[test]
fn a_corrupt_chain_is_still_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let state_dir = directory.path();
    let path = state::session_path(state_dir, "Chain111");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let record = json!({"version": 2, "id": 1, "parent": null, "entry": {"type": "note"}});
    std::fs::write(&path, format!("{record}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    assert!(sessions::read_live_records(state_dir, "Chain111").is_err());
    assert!(Session::open(&path).is_err());
}
