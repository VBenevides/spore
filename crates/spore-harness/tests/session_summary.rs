//! MEM-04 E7: externally appended records update derived totals once.
use serde_json::json;
use spore_agent::SessionStore;
use spore_harness::sessions::Session;

#[test]
fn external_usage_counts_once_across_sync_append_and_reopen() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Summary1.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    assert_eq!(session.record_count(), 0);
    let handle = session.handle();
    handle
        .append(json!({"type":"usage", "usage":{"input_tokens":7, "output_tokens":3}}))
        .unwrap();
    session.sync_external();
    session.sync_external();
    assert_eq!(session.usage_totals(), (7, 3, 0, 0));
    assert_eq!(session.last_context_size(), Some((7, false)));
    handle
        .append(json!({"type":"usage", "usage":{"input_tokens":11, "cache_read_tokens":2}}))
        .unwrap();
    session
        .append(json!({"type":"usage", "usage":{"input_tokens":5, "cache_write_tokens":4}}))
        .unwrap();
    session.sync_external();
    assert_eq!(session.records().len(), 3);
    assert_eq!(session.record_count(), 3);
    assert_eq!(session.usage_totals(), (23, 3, 2, 4));
    assert_eq!(session.last_context_size(), Some((9, false)));
    drop(session);
    let reopened = Session::open(&path).unwrap();
    assert_eq!(reopened.record_count(), 3);
    assert_eq!(reopened.usage_totals(), (23, 3, 2, 4));
    assert_eq!(reopened.last_context_size(), Some((9, false)));
}
