//! Metadata access shared by the engine and compact archived journal indexes.
//! Archived messages retain identities, not message bodies. They are never durable entries.
use serde_json::Value;

/// Discriminator for an in-memory archived entry. Journal writers reject it.
pub const ARCHIVED_TAG: i64 = -641_204;

pub fn is_archived(record: &Value) -> bool {
    record
        .as_array()
        .is_some_and(|fields| fields.first().and_then(Value::as_i64) == Some(ARCHIVED_TAG))
}

/// Entry kind, without reconstructing an archived JSON object.
pub fn kind(record: &Value) -> Option<&str> {
    if is_archived(record) {
        match record.get(1).and_then(Value::as_u64) {
            Some(0) => Some("message"),
            Some(1) => Some("tool_outcome"),
            _ => None,
        }
    } else {
        record.get("type").and_then(Value::as_str)
    }
}

/// Message role, without reading the archived body from disk.
pub fn role(record: &Value) -> Option<&str> {
    if is_archived(record) {
        match record.get(2).and_then(Value::as_u64) {
            Some(0) => Some("user"),
            Some(1) => Some("assistant"),
            Some(2) => Some("tool"),
            Some(3) => Some("system"),
            _ => None,
        }
    } else {
        record
            .get("message")
            .and_then(|message| message.get("role"))
            .and_then(Value::as_str)
            .or_else(|| record.get("role").and_then(Value::as_str))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn metadata_agrees_for_original_and_archived_messages() {
        for (code, expected) in [(0, "user"), (1, "assistant"), (2, "tool"), (3, "system")] {
            for (entry, name) in [(0, "message"), (1, "tool_outcome")] {
                let original = json!({"type": name, "message":{"role":expected,"text":"body"}});
                let archived = json!([ARCHIVED_TAG, entry, code]);
                assert_eq!(kind(&original), kind(&archived));
                assert_eq!(role(&original), role(&archived));
                assert!(!is_archived(&original));
                assert!(is_archived(&archived));
            }
        }
    }

    #[test]
    fn invalid_or_unknown_metadata_never_invents_a_kind_or_role() {
        for record in [
            Value::Null,
            json!([]),
            json!([0]),
            json!([ARCHIVED_TAG]),
            json!([ARCHIVED_TAG, 99, 99]),
            json!({}),
        ] {
            assert_eq!(kind(&record), None, "{record}");
            assert_eq!(role(&record), None, "{record}");
        }
    }
}
