//! Incremental derived data. Archived record bodies are not needed for these reads.
use serde_json::Value;

#[derive(Default)]
pub(super) struct Summary {
    usage: (u64, u64, u64, u64),
    context: Option<(u64, bool)>,
}

impl Summary {
    pub(super) fn from_records(records: &[Value]) -> Self {
        let mut summary = Self::default();
        for record in records {
            summary.observe(record);
        }
        summary
    }

    pub(super) fn observe(&mut self, record: &Value) {
        match record["type"].as_str() {
            Some("context_checkpoint_reset") => self.context = None,
            Some("context_checkpoint") => {
                self.context = record["context_tokens"]
                    .as_u64()
                    .map(|tokens| (tokens, true));
            }
            Some("pi_session") => {
                if let Some(tokens) = record["context_tokens"].as_u64() {
                    self.context = Some((tokens, true));
                }
            }
            _ if crate::application::regular_usage(record) => {
                if let Some((input, output, read, write)) = crate::application::usage_values(record)
                {
                    self.usage.0 = self.usage.0.saturating_add(input);
                    self.usage.1 = self.usage.1.saturating_add(output);
                    self.usage.2 = self.usage.2.saturating_add(read);
                    self.usage.3 = self.usage.3.saturating_add(write);
                    let tokens = input.saturating_add(read).saturating_add(write);
                    if tokens > 0 {
                        self.context = Some((tokens, false));
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn usage_totals(&self) -> (u64, u64, u64, u64) {
        self.usage
    }

    pub(super) fn last_context_size(&self) -> Option<(u64, bool)> {
        self.context
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn incremental_usage_and_context_match_full_scans_after_every_record() {
        let records = vec![
            json!({"type":"message", "message":{"role":"user", "text":"prompt"}}),
            json!({"type":"usage", "usage":{"input_tokens":17, "output_tokens":4,
                "cache_read_tokens":5, "cache_write_tokens":2}}),
            json!({"type":"usage", "source":"compaction", "usage":{"input_tokens":999}}),
            json!({"type":"context_checkpoint", "context_tokens":100}),
            json!({"type":"pi_session", "context_tokens":42}),
            json!({"type":"usage", "usage":{"input_tokens":0}}),
            json!({"type":"usage", "usage":{"input_tokens":13}}),
            json!({"type":"context_checkpoint_reset"}),
            json!({"type":"context_checkpoint"}),
            json!({"type":"usage", "usage":{"input_tokens":u64::MAX, "cache_read_tokens":5}}),
        ];
        let mut summary = Summary::default();
        assert_eq!(summary.usage_totals(), (0, 0, 0, 0));
        assert_eq!(summary.last_context_size(), None);
        for (index, record) in records.iter().enumerate() {
            summary.observe(record);
            let prefix = &records[..=index];
            assert_eq!(
                summary.usage_totals(),
                crate::application::usage_totals(prefix),
                "record {index}"
            );
            assert_eq!(
                summary.last_context_size(),
                crate::application::last_context_size(prefix),
                "record {index}"
            );
        }
    }
}
