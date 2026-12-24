//! The model history of a journal, kept between calls and extended on append.
use serde::Deserialize;
use serde_json::Value;
use spore_models::{ImagePart, Message};
use std::{
    collections::{HashMap, HashSet},
    io,
    path::Path,
};

/// Encoded session images kept for later history reads.
const IMAGE_CACHE_BYTES: usize = spore_models::MAX_TOTAL_IMAGE_BYTES;

#[derive(Default)]
pub(super) struct Cache {
    view: Option<View>,
    images: Images,
}

impl Cache {
    /// Forget the view after records were replaced rather than appended.
    pub(super) fn reset(&mut self) {
        self.view = None;
    }

    pub(super) fn history(
        &mut self,
        records: &[Value],
        archive: Option<&super::ArchiveReader>,
        images: &Path,
        session: &str,
    ) -> io::Result<Vec<Message>> {
        let extended = self
            .view
            .as_mut()
            .is_some_and(|view| view.extend(records).is_some());
        if !extended {
            self.view = None;
            self.view = Some(View::build(records, archive)?);
        }
        let view = self.view.as_ref().expect("a view was just built");
        let mut messages = view.messages.clone();
        if !view.pending.is_empty() {
            messages = super::close_interrupted_calls(messages);
        }
        self.images.rehydrate(&mut messages, images, session);
        Ok(messages)
    }
}

struct View {
    /// Records that the view covers.
    records: usize,
    messages: Vec<Message>,
    /// Tool calls without a recorded outcome.
    pending: HashSet<String>,
    prompts: HashSet<u64>,
    timed: HashSet<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Timing {
    #[serde(rename = "type")]
    _kind: String,
    prompt_id: u64,
    #[serde(rename = "elapsed_ms")]
    _elapsed_ms: u64,
    status: String,
}

impl View {
    /// Validate and restore the whole journal.
    fn build(records: &[Value], archive: Option<&super::ArchiveReader>) -> io::Result<Self> {
        let messages = crate::pages::restore_with_archive(records, archive)?;
        let mut prompts = HashSet::new();
        let mut timed = HashSet::new();
        for (index, record) in records.iter().enumerate() {
            if is_prompt(record) {
                prompts.insert(index as u64 + 1);
            }
            if record["type"] == "interaction_timing"
                && let Some(id) = record["prompt_id"].as_u64()
            {
                timed.insert(id);
            }
        }
        Ok(Self {
            records: records.len(),
            messages,
            pending: super::pending_calls(records)?,
            prompts,
            timed,
        })
    }

    /// Add the records after the view. `None` means that a record needs the
    /// whole journal to be validated again. The view is then unusable.
    fn extend(&mut self, records: &[Value]) -> Option<()> {
        for (index, record) in records.get(self.records..)?.iter().enumerate() {
            let position = self.records + index;
            if spore_agent::journal::is_archived(record) {
                return None;
            }
            match record["type"].as_str()? {
                // No history check reads these.
                "usage" | "empty_reply" | "provider_failure" | "pi_session" => {}
                "tool_intent" => {
                    self.pending.insert(record["id"].as_str()?.to_owned());
                }
                kind @ ("message" | "tool_outcome") => {
                    let message = Message::deserialize(&record["message"]).ok()?;
                    if kind == "tool_outcome" {
                        self.pending.remove(record["id"].as_str()?);
                    }
                    if message.role != "assistant" && !message.tool_calls.is_empty() {
                        return None;
                    }
                    if message.role == "user" {
                        self.prompts.insert(position as u64 + 1);
                    } else if message.role == "assistant" {
                        for call in &message.tool_calls {
                            // A full check reports a repeated or unowned call.
                            if self.prompts.is_empty() || !self.pending.insert(call.id.clone()) {
                                return None;
                            }
                        }
                    }
                    if let Some(id) = &message.tool_call_id {
                        self.pending.remove(id);
                    }
                    self.messages.push(message);
                }
                "interaction_timing" => {
                    let timing = Timing::deserialize(record).ok()?;
                    if !matches!(timing.status.as_str(), "completed" | "failed" | "cancelled")
                        || !self.prompts.contains(&timing.prompt_id)
                        || !self.timed.insert(timing.prompt_id)
                    {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        self.records = records.len();
        Some(())
    }
}

fn is_prompt(record: &Value) -> bool {
    spore_agent::journal::kind(record) == Some("message")
        && spore_agent::journal::role(record) == Some("user")
}

#[derive(Default)]
struct Images {
    parts: HashMap<String, (crate::attachments::Stamp, ImagePart)>,
    bytes: usize,
}

impl Images {
    /// Fill in session images. An image that cannot be read is removed.
    fn rehydrate(&mut self, messages: &mut [Message], images: &Path, session: &str) {
        for message in messages {
            message.images.retain_mut(|image| {
                if !image.data.is_empty() {
                    return true;
                }
                let Some(source) = image
                    .source
                    .clone()
                    .filter(|source| source.starts_with(crate::attachments::SESSION_IMAGE_PREFIX))
                else {
                    return true;
                };
                let Some(part) = self.part(images, session, &source) else {
                    return false;
                };
                *image = part;
                true
            });
        }
    }

    fn part(&mut self, images: &Path, session: &str, source: &str) -> Option<ImagePart> {
        let stamp = crate::attachments::session_image_stamp(images, session, source).ok()?;
        if let Some((known, part)) = self.parts.get(source)
            && *known == stamp
        {
            return Some(part.clone());
        }
        let (media_type, bytes) =
            crate::attachments::session_image_bytes(images, session, source).ok()?;
        let part = ImagePart::new(media_type, &bytes, Some(source)).ok()?;
        if let Some((_, old)) = self.parts.remove(source) {
            self.bytes -= old.data.len();
        }
        if self.bytes + part.data.len() > IMAGE_CACHE_BYTES {
            self.parts.clear();
            self.bytes = 0;
        }
        if part.data.len() <= IMAGE_CACHE_BYTES {
            self.bytes += part.data.len();
            self.parts.insert(source.to_owned(), (stamp, part.clone()));
        }
        Some(part)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> Vec<Value> {
        vec![
            json!({"type":"message","message":{"role":"user","text":"question"}}),
            json!({"type":"message","message":{"role":"assistant","text":"answer"}}),
        ]
    }

    #[test]
    fn projection_records_extend_the_view_without_changing_history() {
        let mut records = base();
        let mut view = View::build(&records, None).unwrap();
        let before = view.messages.clone();
        records.push(json!({"type":"pi_session","data":{"entries":[]}}));
        assert!(view.extend(&records).is_some());
        assert_eq!(view.records, records.len());
        assert_eq!(view.messages, before);
        records.push(json!({"type":"pi_session","malformed":true}));
        assert!(view.extend(&records).is_some());
        assert_eq!(view.records, records.len());
        assert_eq!(view.messages, before);
    }

    #[test]
    fn history_changing_records_still_extend_or_request_a_rebuild() {
        let mut records = base();
        let mut view = View::build(&records, None).unwrap();
        records.push(json!({"type":"message","message":{"role":"user","text":"next"}}));
        assert!(view.extend(&records).is_some());
        assert_eq!(view.messages.len(), 3);
        records.push(json!({"type":"message","message":{"role":"assistant","text":"","tool_calls":[{"id":"call-1","name":"read","arguments":{}}]}}));
        records.push(json!({"type":"tool_outcome","id":"call-1","message":{"role":"tool","text":"ok","tool_call_id":"call-1","is_error":false}}));
        assert!(view.extend(&records).is_some());
        assert_eq!(view.messages.len(), 5);
        assert!(view.pending.is_empty());
        records.push(json!({"type":"steering","prompt_id":1,"text":"more"}));
        assert!(view.extend(&records).is_none());
        records.pop();
        records
            .push(json!({"type":"context_checkpoint","through":1,"active_from":3,"summary":"old"}));
        assert!(view.extend(&records).is_none());
    }
}
