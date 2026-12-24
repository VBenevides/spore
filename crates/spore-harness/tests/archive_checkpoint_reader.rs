//! MEM-04: exact checkpoint validation can read archived user text on demand.
use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::{pages, sessions::Session};

fn fixture() -> (tempfile::TempDir, Session, Vec<Value>) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Reader01.jsonl");
    let original = json!({"role":"user", "text":"u".repeat(600_000)});
    let mut session = Session::create_new(&path).unwrap();
    for entry in [
        json!({"type":"message", "message":original}),
        json!({"type":"message", "message":{"role":"assistant", "text":"a".repeat(600_000)}}),
        json!({"type":"message", "message":{"role":"user", "text":"active"}}),
        json!({"type":"context_checkpoint", "through":1, "active_from":3,
            "summary":"previous work", "preserved_users":[original]}),
    ] {
        session.append(entry).unwrap();
    }
    drop(session);
    let session = Session::open_active(&path).unwrap();
    assert!(session.archive().is_some());
    let mut records = session.records().to_vec();
    // The compact index retains the role but not the archived user body.
    records[0] = json!([spore_agent::journal::ARCHIVED_TAG, 0, 0]);
    (root, session, records)
}

#[test]
fn archived_user_validation_matches_the_full_scan() {
    let (_root, session, records) = fixture();
    let full = session.full_records().unwrap();
    pages::validate_metadata(&full).unwrap();
    pages::validate_metadata_with_archive(&records, session.archive()).unwrap();
    assert_eq!(
        pages::restore(&full).unwrap(),
        pages::restore_with_archive(&records, session.archive()).unwrap()
    );
    assert_eq!(
        pages::archived_end(&full).unwrap(),
        pages::archived_end_with_archive(&records, session.archive()).unwrap()
    );
    assert_eq!(
        pages::index(&full),
        pages::index_with_archive(&records, session.archive())
    );
}

#[test]
fn archived_user_validation_requires_the_reader() {
    let (_root, _session, records) = fixture();
    let error = pages::validate_metadata(&records).unwrap_err().to_string();
    assert!(error.contains("requires the journal reader"), "{error}");
}

#[test]
fn a_changed_preserved_user_is_rejected_with_the_original_error() {
    let (_root, session, mut records) = fixture();
    records[3]["preserved_users"][0]["text"] = json!("changed");
    let error = pages::validate_metadata_with_archive(&records, session.archive())
        .unwrap_err()
        .to_string();
    assert_eq!(
        error,
        "invalid context checkpoint; original journal retained"
    );
    assert!(pages::restore_with_archive(&records, session.archive()).is_err());
    assert!(pages::archived_end_with_archive(&records, session.archive()).is_err());
}
