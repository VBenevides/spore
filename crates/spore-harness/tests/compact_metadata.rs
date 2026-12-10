//! MEM-04: compact metadata preserves identities and never becomes durable input.
use serde_json::json;
use spore_agent::{SessionStore, journal::ARCHIVED_TAG};
use spore_harness::sessions::Session;

#[test]
fn local_and_external_writers_refuse_compact_metadata_without_changing_the_journal() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Metadata1.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    for record in [json!([ARCHIVED_TAG, 0, 0]), json!({"archived_stub":true})] {
        assert!(session.append(record.clone()).is_err());
        assert!(session.handle().append(record).is_err());
        session.sync_external();
        assert_eq!(session.record_count(), 0);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn a_forged_compact_entry_on_disk_is_rejected_without_repairing_it() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Metadata2.jsonl");
    drop(Session::create_new(&path).unwrap());
    let bytes = format!(
        "{}\n",
        json!({"version":1,"id":1,"parent":null,
        "entry":[ARCHIVED_TAG,0,0]})
    );
    std::fs::write(&path, &bytes).unwrap();
    for active in [false, true] {
        let result = if active {
            Session::open_active(&path)
        } else {
            Session::open(&path)
        };
        let error = result.err().expect("forged metadata must fail").to_string();
        assert!(error.contains("not a durable journal entry"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes.as_bytes());
    }
}

#[test]
fn e8_the_two_mebibyte_record_bound_is_unchanged() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Metadata4.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    let entry = json!({"type":"message","message":{"role":"user","text":""}});
    let overhead = serde_json::to_vec(&json!({
        "version":1,"id":1,"parent":null,"entry":entry
    }))
    .unwrap()
    .len()
        + 1;
    let bound = 2 * 1024 * 1024;
    session
        .append(json!({"type":"message","message":{
            "role":"user","text":"x".repeat(bound - overhead)
        }}))
        .unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().len(), bound as u64);
    let bytes = std::fs::read(&path).unwrap();
    let error = session
        .append(json!({"type":"message","message":{
            "role":"user","text":"x".repeat(bound)
        }}))
        .unwrap_err()
        .to_string();
    assert_eq!(error, "session record exceeds 2 MiB");
    assert_eq!(session.record_count(), 1);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn an_outcome_keeps_both_its_record_and_message_identities() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Metadata3.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    for entry in [
        json!({"type":"message","message":{"role":"user","text":"prompt"}}),
        json!({"type":"message","message":{"role":"assistant","text":"", "tool_calls":[
            {"id":"record-id","name":"read","arguments":{}},
            {"id":"message-id","name":"read","arguments":{}}
        ]}}),
        json!({"type":"tool_outcome","id":"record-id",
            "message":{"role":"tool","text":"result","tool_call_id":"message-id"}}),
        json!({"type":"message","message":{"role":"user","text":"next"}}),
        json!({"type":"context_checkpoint","through":1,"active_from":4,"summary":"summary"}),
    ] {
        session.append(entry).unwrap();
    }
    session.require_complete_calls().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert!(session.archive_idle().unwrap());
    session.require_complete_calls().unwrap();
    assert_eq!(session.record_count(), 5);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}
