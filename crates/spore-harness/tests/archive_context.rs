use serde_json::json;
use spore_harness::pages::{index, restore};
#[test]
fn committed_transition_excludes_whole_original_pages_and_reopens_without_replay() {
    let records = vec![
        json!({"type":"session","page_context_version":1}),
        json!({"type":"message","message":{"role":"user","text":"OLD_USER"}}),
        json!({"type":"message","message":{"role":"assistant","text":"OLD_ASSISTANT","tool_calls":[{"id":"c1","name":"read","arguments":{}}]}}),
        json!({"type":"message","message":{"role":"tool","text":"OLD_TOOL","tool_call_id":"c1"}}),
        json!({"type":"message","message":{"role":"user","text":"new"}}),
        json!({"type":"context_checkpoint","through":2,"active_from":5,"summary":"Required constraints: use safe paths."}),
        json!({"type":"message","message":{"role":"assistant","text":"new answer"}}),
    ];
    let active = restore(&records).unwrap();
    let text = serde_json::to_string(&active).unwrap();
    for old in ["OLD_USER", "OLD_ASSISTANT", "OLD_TOOL"] {
        assert!(!text.contains(old));
    }
    assert!(text.contains("Required constraints"));
    assert!(text.contains("new answer"));
    assert_eq!(index(&records)[0].archived, Some(true));
    assert_eq!(index(&records)[1].archived, Some(false));
    assert_eq!(records[1]["message"]["text"], "OLD_USER");
    assert_eq!(restore(&records).unwrap(), active);
    use spore_agent::SessionStore;
    use spore_harness::sessions::Session;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    for record in &records {
        session.append(record.clone()).unwrap();
    }
    assert_eq!(session.history().unwrap(), active);
    drop(session);
    let reopened = Session::open(&path).unwrap();
    assert_eq!(reopened.history().unwrap(), active);
    assert_eq!(reopened.records(), records);
}
#[test]
fn missing_or_invalid_transition_does_not_invent_archive_success() {
    let mut records = vec![
        json!({"type":"session"}),
        json!({"type":"message","message":{"role":"user","text":"preserved"}}),
    ];
    assert_eq!(restore(&records).unwrap().len(), 1);
    assert_eq!(index(&records)[0].archived, None);
    records.push(json!({"type":"context_checkpoint","through":2,"active_from":2,"summary":"bad"}));
    assert!(restore(&records).is_err());
}
