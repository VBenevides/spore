//! One-shot acknowledgements for inputs that must never act twice.
//!
//! A job completion and a question are both inputs the session consumes once. A
//! restart in the middle of one of those actions could consume them again, so
//! the session records the acknowledgement in its own journal. The store that
//! holds the job and the in-memory question owner are not enough: the journal is
//! the record that survives every restart, and it is the one a resumed session
//! reads before it acts.
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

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

/// Terminal job results already delivered to a model turn, including journals
/// written before wait/output acknowledged the job store. Only actual jobs
/// calls and successful tool outcomes count, never transcript-shaped user text.
/// Include the sequence so reusing a job ID cannot consume a newer completion.
pub fn observed_job_events(records: &[Value], session: &str) -> BTreeSet<String> {
    let mut calls = BTreeMap::new();
    let mut events = BTreeSet::new();
    for record in records {
        if record["type"] == "message" && record["message"]["role"] == "assistant" {
            if let Some(tool_calls) = record["message"]["tool_calls"].as_array() {
                for call in tool_calls {
                    if let Some(id) = call["id"].as_str() {
                        calls.insert(id, call);
                    }
                }
            }
        }
        if record["type"] != "tool_outcome" {
            continue;
        }
        let Some(call) = record["id"].as_str().and_then(|id| calls.remove(id)) else {
            continue;
        };
        let action = call["arguments"]["action"].as_str().unwrap_or_default();
        let message = &record["message"];
        if call["name"] != "jobs"
            || !matches!(action, "wait" | "output")
            || message["role"] != "tool"
            || message["tool_call_id"] != record["id"]
            || message["is_error"] != false
        {
            continue;
        }
        let Some(result) = message["text"]
            .as_str()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
        else {
            continue;
        };
        let summary = if action == "output" {
            &result["job"]
        } else {
            &result
        };
        let Ok(summary) = serde_json::from_value::<spore_protocol::JobSummary>(summary.clone())
        else {
            continue;
        };
        if summary.session_id == session
            && call["arguments"]["id"] == summary.id
            && summary.status != spore_protocol::JobStatus::Running
        {
            events.insert(format!("{}:{}:{}", session, summary.id, summary.sequence));
        }
    }
    events
}

/// Questions the session already answered.
pub fn answered(records: &[Value]) -> BTreeSet<&str> {
    acknowledged(records, QUESTION, "question_id")
}
