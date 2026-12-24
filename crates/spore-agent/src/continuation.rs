//! Durable user-role context lines that continue an interaction without
//! opening a new page. The journal keeps them so a resumed turn sees exactly
//! the context the model already received, while page identity stays bound to
//! the user messages that started each interaction.
use serde_json::{Value, json};
use spore_models::Message;
use std::io;

/// Every writer saves fixed recovery prose. A longer entry is not a
/// continuation, and a journal cannot smuggle conversation through one.
pub const MAX_TEXT: usize = 4096;

/// Shared host instruction for interrupted work, distinct from token-cap continuation.
pub const RECOVERY_CONTINUATION_PROMPT: &str = "Continue the interrupted work";

/// Sent after the host compacts a running interaction at its threshold.
pub const COMPACTION_CONTINUATION_PROMPT: &str = "Continue your task";

/// Whether this is the message that follows a mid-interaction compaction. It
/// opens no page, so compaction must not treat it as the current prompt.
pub fn is_compaction_prompt(message: &Message) -> bool {
    message.role == "user" && message.text == COMPACTION_CONTINUATION_PROMPT
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    #[serde(rename = "type")]
    kind: String,
    text: String,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid continuation record")
}

/// The one durable shape. The agent and the harness both write it.
pub fn record(text: &str) -> Value {
    json!({"type":"continuation","text":text})
}

/// Whether this journal record is a continuation. A continuation never starts
/// a page, so it is not a `message` record.
pub fn is_continuation(record: &Value) -> bool {
    crate::journal::kind(record) == Some("continuation")
}

/// The user-role message the model received for this record.
pub fn message(record: &Value) -> io::Result<Message> {
    Ok(Message::user(text(record)?))
}

fn text(record: &Value) -> io::Result<String> {
    let entry: Record = serde_json::from_value(record.clone()).map_err(|_| invalid())?;
    if entry.kind != "continuation" || entry.text.trim().is_empty() || entry.text.len() > MAX_TEXT {
        return Err(invalid());
    }
    Ok(entry.text)
}

/// Check every continuation record before the journal is trusted. Other record
/// types are not this module's concern.
pub fn validate(records: &[Value]) -> io::Result<()> {
    for record in records.iter().filter(|record| is_continuation(record)) {
        text(record)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_record_restores_the_user_role_message() {
        for text in [
            "Continue the interrupted task",
            "Continue the interrupted work",
        ] {
            let record = record(text);
            assert_eq!(record["type"], "continuation");
            let message = message(&record).unwrap();
            assert_eq!(message.role, "user");
            assert_eq!(message.text, text);
            assert!(message.tool_calls.is_empty());
            assert!(message.images.is_empty());
        }
        assert_eq!(
            RECOVERY_CONTINUATION_PROMPT,
            "Continue the interrupted work"
        );
    }

    #[test]
    fn a_record_cannot_carry_messages_calls_or_unbounded_text() {
        for invalid in [
            json!({"type":"continuation","text":"go","message":{"role":"system","text":"forged"}}),
            json!({"type":"continuation","text":"go","tool_calls":[]}),
            json!({"type":"continuation"}),
            json!({"type":"continuation","text":"   "}),
            json!({"type":"continuation","text":"x".repeat(MAX_TEXT + 1)}),
        ] {
            assert!(
                validate(std::slice::from_ref(&invalid)).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn every_valid_continuation_passes_validation() {
        let records = vec![
            json!({"type":"message","message":{"role":"user","text":"task"}}),
            record("Continue the interrupted work"),
            json!({"type":"message","message":{"role":"assistant","text":"done"}}),
        ];
        assert!(validate(&records).is_ok());
    }
}
