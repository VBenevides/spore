//! Explicit host-side reconciliation never invokes a tool or rewrites history.
use crate::sessions::Session;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use spore_agent::SessionStore;
use spore_models::Message;
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Completed,
    NotRun,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reconciliation {
    #[serde(rename = "type")]
    kind: String,
    prompt_id: u64,
    tool_id: String,
    decision: Decision,
    evidence: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct Uncertain {
    pub prompt_id: u64,
    pub tool_id: String,
    pub tool_name: String,
    pub proposal_saved: bool,
    pub intent_saved: bool,
    pub outcome_saved: bool,
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub fn inspect(records: &[Value]) -> io::Result<Vec<Uncertain>> {
    let mut prompt_id = None;
    let mut pending = BTreeMap::<String, Uncertain>::new();
    for (index, record) in records.iter().enumerate() {
        match record["type"].as_str() {
            Some("message" | "tool_outcome") => {
                let message: Message = serde_json::from_value(record["message"].clone())
                    .map_err(|_| invalid("invalid message during reconciliation inspection"))?;
                if message.role == "user" {
                    // Keep older unresolved calls inspectable and reconcilable even
                    // when a legacy writer saved another prompt after cancellation.
                    // Each pending call retains its original prompt identity; session
                    // admission still requires all calls to be explicitly resolved.
                    prompt_id = Some(index as u64 + 1);
                }
                if message.role == "assistant" {
                    for call in message.tool_calls {
                        if pending.contains_key(&call.id) {
                            return Err(invalid("duplicate unresolved tool call identity"));
                        }
                        pending.insert(
                            call.id.clone(),
                            Uncertain {
                                prompt_id: prompt_id
                                    .ok_or_else(|| invalid("tool call has no user prompt"))?,
                                tool_id: call.id,
                                tool_name: call.name,
                                proposal_saved: true,
                                intent_saved: false,
                                outcome_saved: false,
                            },
                        );
                    }
                }
                if message.role == "tool" {
                    pending.remove(message.tool_call_id.as_deref().unwrap_or(""));
                }
            }
            Some("tool_intent") => {
                let id = record["id"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid tool intent identity"))?;
                if let Some(call) = pending.get_mut(id) {
                    call.intent_saved = true;
                } else {
                    pending.insert(
                        id.into(),
                        Uncertain {
                            prompt_id: prompt_id.unwrap_or(0),
                            tool_id: id.into(),
                            tool_name: record["name"].as_str().unwrap_or("unknown").into(),
                            proposal_saved: false,
                            intent_saved: true,
                            outcome_saved: false,
                        },
                    );
                }
            }
            Some("tool_reconciliation") => {
                let record: Reconciliation = serde_json::from_value(record.clone())
                    .map_err(|_| invalid("invalid reconciliation schema"))?;
                if record.kind != "tool_reconciliation"
                    || record.evidence.trim().is_empty()
                    || record.evidence.len() > 2000
                    || record.tool_id.len() > 256
                {
                    return Err(invalid("invalid bounded reconciliation"));
                }
                let call = pending
                    .get(&record.tool_id)
                    .ok_or_else(|| invalid("reconciliation has no unresolved tool call"))?;
                if !call.proposal_saved
                    || record.prompt_id == 0
                    || call.prompt_id != record.prompt_id
                {
                    return Err(invalid("reconciliation prompt identity mismatch"));
                }
                pending.remove(&record.tool_id);
            }
            _ => {}
        }
    }
    Ok(pending.into_values().collect())
}

pub(crate) fn message(record: &Value) -> io::Result<Message> {
    let record: Reconciliation = serde_json::from_value(record.clone())
        .map_err(|_| invalid("invalid reconciliation record"))?;
    let not_run = record.decision == Decision::NotRun;
    let decision = match record.decision {
        Decision::Completed => "reported completed",
        Decision::NotRun => "reported not run",
    };
    Ok(Message::tool(
        &record.tool_id,
        format!(
            "User reconciliation: {decision}. This is user-supplied inspection evidence, not a tool execution result. No tool was replayed. Evidence: {}",
            record.evidence
        ),
        not_run,
    ))
}

pub fn read_evidence(path: &Path) -> io::Result<String> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() || file.metadata()?.len() > 2000 {
        return Err(invalid(
            "reconciliation evidence must be a regular text file of at most 2000 bytes",
        ));
    }
    let mut text = String::new();
    file.take(2001).read_to_string(&mut text)?;
    if text.trim().is_empty() || text.len() > 2000 {
        return Err(invalid(
            "reconciliation evidence must be nonempty and at most 2000 bytes",
        ));
    }
    Ok(text)
}
pub fn path(state: &Path, session: &str) -> io::Result<PathBuf> {
    if session.is_empty()
        || session.len() > 80
        || !session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    {
        return Err(invalid("invalid reconciliation session identity"));
    }
    Ok(crate::state::session_path(state, session))
}
pub fn open(state: &Path, session: &str) -> io::Result<Session> {
    let path = path(state, session)?;
    if !std::fs::symlink_metadata(&path)?.is_file() {
        return Err(invalid(
            "recovery requires an existing regular session journal",
        ));
    }
    Session::open(&path)
}
pub fn reconcile(
    session: &mut Session,
    prompt_id: u64,
    tool_id: &str,
    decision: Decision,
    evidence: &str,
) -> io::Result<()> {
    let record = serde_json::to_value(Reconciliation {
        kind: "tool_reconciliation".into(),
        prompt_id,
        tool_id: tool_id.into(),
        decision,
        evidence: evidence.into(),
    })
    .map_err(io::Error::other)?;
    if let Some(previous) = session.records().iter().rev().find(|record| {
        record["type"] == "tool_reconciliation"
            && record["prompt_id"] == prompt_id
            && record["tool_id"] == tool_id
    }) {
        if previous == &record {
            return Ok(());
        }
        return Err(invalid(
            "reconciliation already exists with different evidence or decision",
        ));
    }
    let mut candidate = session.records().to_vec();
    candidate.push(record.clone());
    inspect(&candidate)?;
    session.append(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn later_prompt_does_not_hide_or_prevent_reconciliation() {
        let mut proposal = Message::assistant_text("");
        proposal.tool_calls.push(spore_models::ToolCall {
            id: "pending".into(),
            name: "bash".into(),
            arguments: json!({}),
        });
        let mut records = vec![
            json!({"type":"message","message":Message::user("first")}),
            json!({"type":"message","message":proposal}),
            json!({"type":"tool_intent","id":"pending","name":"bash"}),
            json!({"type":"message","message":Message::user("second")}),
        ];
        let calls = inspect(&records).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].prompt_id, 1);
        assert!(calls[0].intent_saved);
        records.push(json!({
            "type":"tool_reconciliation","prompt_id":1,"tool_id":"pending",
            "decision":"completed","evidence":"User verified the effect"
        }));
        assert!(inspect(&records).unwrap().is_empty());
    }
}
