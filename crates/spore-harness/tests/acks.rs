//! A one-shot input is acknowledged once, and the journal is the record that
//! survives every restart.
use serde_json::json;
use spore_harness::acks;

#[test]
fn a_job_completion_is_acknowledged_once() {
    let records = vec![
        json!({"type":"message","message":{"role":"user","text":"go"}}),
        ack_job("session-one", "build", "event-a"),
        json!({"type":"page_favorite","prompt_id":1,"favorite":true}),
    ];
    let events = acks::job_events(&records);
    assert!(events.contains("event-a"));
    assert_eq!(events.len(), 1);
    // A record of another kind never counts.
    assert!(!events.contains("build"));
}

#[test]
fn a_malformed_or_empty_ack_is_ignored() {
    let records = vec![
        json!({"type":"job_ack"}),
        json!({"type":"job_ack","event":""}),
        json!({"type":"job_ack","event":7}),
        json!({"type":acks::JOB,"event":"event-b"}),
    ];
    let events = acks::job_events(&records);
    assert_eq!(events.len(), 1);
    assert!(events.contains("event-b"));
}

#[test]
fn two_acks_of_the_same_event_stay_one_answer() {
    let records = vec![
        ack_job("s", "build", "event-a"),
        ack_job("s", "build", "event-a"),
    ];
    let events = acks::job_events(&records);
    assert_eq!(events.len(), 1);
    assert!(events.contains("event-a"));
}

#[test]
fn an_answered_question_is_recorded_and_read_back() {
    let records = vec![
        json!({"type":"message","message":{"role":"user","text":"go"}}),
        acks::question_record("session-one", "q-1"),
    ];
    let answered = acks::answered(&records);
    assert!(answered.contains("q-1"));
    assert!(!answered.contains("q-2"));
    // Without a record, nothing is answered.
    assert!(acks::answered(&records[..1]).is_empty());
}

#[test]
fn an_empty_journal_acknowledges_nothing() {
    assert!(acks::job_events(&[]).is_empty());
    assert!(acks::answered(&[]).is_empty());
}

fn ack_job(session: &str, id: &str, event: &str) -> serde_json::Value {
    acks::job_record(session, id, event)
}
