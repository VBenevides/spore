//! One-shot acknowledgements for inputs that must never act twice.
//!
//! A job completion and a question are both inputs the session consumes once. A
//! restart in the middle of one of those actions could consume them again, so
//! the session records the acknowledgement in its own journal. The store that
//! holds the job and the in-memory question owner are not enough: the journal is
//! the record that survives every restart, and it is the one a resumed session
//! reads before it acts.
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// A completion was handed to a turn or rendered as a block.
pub const JOB: &str = "job_ack";
/// A question was answered.
pub const QUESTION: &str = "question_ack";

/// The acknowledgement of one job completion.
pub fn job_record(session: &str, id: &str, event: &str) -> Value {
    json!({"type":JOB,"session":session,"job":id,"event":event})
}

/// The acknowledgement of one question.
pub fn question_record(session: &str, question_id: &str) -> Value {
    json!({"type":QUESTION,"session":session,"question_id":question_id})
}

fn acknowledged<'a>(records: &'a [Value], kind: &str, field: &str) -> BTreeSet<&'a str> {
    records
        .iter()
        .filter(|record| record["type"] == kind)
        .filter_map(|record| record[field].as_str())
        .filter(|id| !id.is_empty())
        .collect()
}

/// Completion events the session already consumed. A resumed session must not
/// hand any of these to another turn.
pub fn job_events(records: &[Value]) -> BTreeSet<&str> {
    acknowledged(records, JOB, "event")
}

/// Questions the session already answered.
pub fn answered(records: &[Value]) -> BTreeSet<&str> {
    acknowledged(records, QUESTION, "question_id")
}
