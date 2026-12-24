//! Version-pinned, opt-in native component composition. Never selects permissions.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
#[path = "pi.rs"]
pub mod pi;
use tokio_util::sync::CancellationToken;

pub const PI_VERSION: &str = "1.10.0";
/// The pinned source is a build-time reference, never executable runtime code.
pub const PI_CONTRACT: &str = include_str!("pi_contract.json");

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    #[default]
    #[serde(rename = "spore-regular", alias = "spore-native")]
    Spore,
    #[serde(rename = "spore-slim", alias = "pi-rewrite", alias = "pi-native")]
    Pi,
}
impl Source {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "spore-regular" | "spore-native" => Ok(Self::Spore),
            "spore-slim" | "pi-rewrite" | "pi-native" => Ok(Self::Pi),
            _ => Err("component source must be spore-regular or spore-slim. Legacy aliases: spore-native, pi-rewrite, pi-native.".into()),
        }
    }
}

/// Overrides inherit the preset, independently of CLI argument order.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Composition {
    pub preset: Source,
    pub system_prompt: Option<Source>,
    pub instructions: Option<Source>,
    pub tools: Option<Source>,
    pub tool_schemas: Option<Source>,
    pub tool_output: Option<Source>,
    pub agent_loop: Option<Source>,
    pub context: Option<Source>,
    pub transport: Option<Source>,
    pub pi_sdk: Option<PathBuf>,
}
impl Composition {
    pub fn source(&self, part: &str) -> Source {
        let source = match part {
            "system_prompt" => self.system_prompt,
            "instructions" => self.instructions,
            "tools" => self.tools,
            "tool_schemas" => self.tool_schemas.or(self.tools),
            "tool_output" => self.tool_output.or(self.tools),
            "agent_loop" => self.agent_loop,
            "context" => self.context,
            "transport" => self.transport,
            _ => unreachable!("unknown native component"),
        };
        source.unwrap_or(self.preset)
    }
    pub fn uses_pi(&self) -> bool {
        PARTS.iter().any(|part| self.source(part) == Source::Pi)
    }
    pub fn resolved(&self) -> Value {
        let mut value = json!({"preset":self.preset,"spore_version":env!("CARGO_PKG_VERSION"),"pi_version":if self.uses_pi() { Some(PI_VERSION) } else { None }});
        for part in PARTS {
            value[part] = json!(self.source(part));
        }
        value
    }
    pub fn runtime(&self) -> Result<Runtime, String> {
        // Kept for callers of the composition API. --pi-sdk is a deprecated,
        // ignored compatibility option; no package is opened or executed.
        Ok(Runtime)
    }
}
/// Restore a Rust Pi projection only when composition and durable history match.
/// Old SDK checkpoints use a different identity and cannot authorize any tools.
pub(crate) fn session_state(
    records: &[Value],
    history: &[spore_models::Message],
    identity: &Value,
) -> (Vec<Value>, usize) {
    let mut header = None;
    let mut latest: Option<(&Value, &[Value])> = None;
    for record in records.iter().filter(|r| r["type"] == "pi_session") {
        if !same_projection_identity(&record["identity"], identity) {
            header = None;
            latest = None;
            continue;
        }
        if let Some(value) = record["data"].get("header") {
            header = Some(value.clone());
        }
        if header.is_none() {
            continue;
        }
        if let Some(delta) = record["data"]["entries"].as_array() {
            latest = Some((record, delta));
        }
    }
    if let Some((record, delta)) = latest
        && let Some(count) = record["history_count"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
        && count <= history.len()
        && record["history_sha256"] == history_hash(&history[..count])
    {
        let mut entries = Vec::with_capacity(delta.len() + usize::from(header.is_some()));
        if let Some(header) = header {
            entries.push(header);
        }
        entries.extend_from_slice(delta);
        return (entries, count);
    }
    (vec![], 0)
}

/// A checkpoint holds plain messages, so it outlives a change of model, window,
/// output limit, or retry budget. Dropping it then would restore the whole
/// history, which can be too large even to summarize. Component labels are
/// normalized for the naming migration. Prompts, tools, and history hashes must
/// still match exactly.
fn same_projection_identity(stored: &Value, current: &Value) -> bool {
    if stored == current {
        return true;
    }
    let mut stored = stored.clone();
    let mut current = current.clone();
    for identity in [&mut stored, &mut current] {
        if let Some(fields) = identity.as_object_mut() {
            for field in ["model", "context_window", "output_tokens", "retries"] {
                fields.remove(field);
            }
        }
        if let Some(composition) = identity
            .get_mut("composition")
            .and_then(Value::as_object_mut)
        {
            for field in std::iter::once("preset").chain(PARTS) {
                if let Some(source) = composition
                    .get(field)
                    .and_then(Value::as_str)
                    .and_then(|name| Source::parse(name).ok())
                {
                    composition.insert(field.into(), json!(source));
                }
            }
        }
    }
    stored == current
}

pub(crate) fn session_checkpoint(
    data: &Value,
    history: &[spore_models::Message],
    identity: &Value,
) -> Result<Value, String> {
    if !data["entries"].is_array() || data.get("header").is_some_and(|h| h["type"] != "session") {
        return Err("Invalid Spore session checkpoint.".into());
    }
    Ok(
        json!({"type":"pi_session","identity":identity,"history_count":history.len(),"history_sha256":history_hash(history),"data":data}),
    )
}
/// Fixed retry classifications, never provider bodies or credentials. Invalid
/// tool JSON and authorization failures remain terminal host barriers.
pub(crate) fn session_error(error: &spore_models::ModelError) -> Option<&'static str> {
    use spore_models::ModelError;
    match error {
        ModelError::RetryExhausted { source, .. } => session_error(source),
        ModelError::ContextLimit => Some("context window exceeded"),
        ModelError::IncompleteToolCall(_) => None,
        ModelError::EmptyReply => Some("provider returned an empty response"),
        error if error.can_retry() => Some("temporary server error"),
        _ => None,
    }
}

fn history_hash(history: &[spore_models::Message]) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(history).expect("serializable history"))
    )
}

pub const PARTS: [&str; 8] = [
    "system_prompt",
    "instructions",
    "tools",
    "tool_schemas",
    "tool_output",
    "agent_loop",
    "context",
    "transport",
];

/// In-process contract inspection. Execution lives in the Rust loop, context,
/// tools and HTTP transport, not in a sidecar or an interpreter.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Runtime;
impl Runtime {
    pub fn call_sync(&self, request: Value) -> Result<Value, String> {
        match request["action"].as_str() {
            Some("describe") => {
                let tools = request["tools"]
                    .as_array()
                    .map(|tools| {
                        tools
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_else(|| {
                        ["read", "bash", "edit", "write"]
                            .map(str::to_owned)
                            .to_vec()
                    });
                Ok(pi::assets(
                    request["cwd"].as_str().unwrap_or("/workspace"),
                    &tools,
                ))
            }
            Some("format") => {
                let text = request["text"].as_str().ok_or("format requires text")?;
                let (text, truncated) = pi::truncate(text, true);
                Ok(json!({"text":text,"truncated":truncated}))
            }
            _ => Err("Unsupported Spore contract operation.".into()),
        }
    }
    pub async fn call(&self, request: Value, cancel: &CancellationToken) -> Result<Value, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        self.call_sync(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_sources_inherit_and_do_not_depend_on_argument_order() {
        let mut c = Composition {
            system_prompt: Some(Source::Spore),
            ..Default::default()
        };
        c.preset = Source::Pi;
        assert_eq!(c.source("system_prompt"), Source::Spore);
        for part in PARTS.into_iter().filter(|p| *p != "system_prompt") {
            assert_eq!(c.source(part), Source::Pi);
        }
        c.tools = Some(Source::Spore);
        assert_eq!(c.source("tool_schemas"), Source::Spore);
        assert_eq!(c.source("tool_output"), Source::Spore);
        c.tool_output = Some(Source::Pi);
        assert_eq!(c.source("tool_output"), Source::Pi);
    }
    #[test]
    fn rewrite_and_legacy_names_resolve_to_the_same_canonical_components() {
        for name in ["spore-slim", "pi-native"] {
            assert_eq!(Source::parse(name).unwrap(), Source::Pi);
            assert_eq!(
                serde_json::from_value::<Source>(json!(name)).unwrap(),
                Source::Pi
            );
            let mut input = json!({"preset":name});
            for part in PARTS {
                input[part] = json!(name);
            }
            let composition: Composition = serde_json::from_value(input).unwrap();
            let resolved = composition.resolved();
            assert_eq!(resolved["preset"], "spore-slim");
            assert!(composition.uses_pi());
            for part in PARTS {
                assert_eq!(composition.source(part), Source::Pi);
                assert_eq!(resolved[part], "spore-slim");
            }
            let saved = serde_json::to_value(&composition).unwrap();
            assert_eq!(saved["preset"], "spore-slim");
            for part in PARTS {
                assert_eq!(saved[part], "spore-slim");
            }
        }
        for name in ["", "pi", "Pi-rewrite", "spore-slim "] {
            assert!(Source::parse(name).is_err());
            assert!(serde_json::from_value::<Source>(json!(name)).is_err());
        }
    }
    #[test]
    fn projection_identity_accepts_legacy_labels_without_rewriting_other_data() {
        let current = json!({"composition": Composition { preset: Source::Pi, ..Default::default() }.resolved(),
            "system":"Literal pi-rewrite text", "tools":[], "model":"fixture"});
        let mut legacy = current.clone();
        legacy["composition"]["preset"] = json!("pi-rewrite");
        for part in PARTS {
            legacy["composition"][part] = json!("pi-native");
        }
        let history = vec![spore_models::Message::user("Literal spore-native text")];
        let record = session_checkpoint(
            &json!({"header":{"type":"session"},"entries":[{"type":"compaction"}]}),
            &history,
            &legacy,
        )
        .unwrap();
        let (entries, count) = session_state(std::slice::from_ref(&record), &history, &current);
        assert_eq!(entries.len(), 2);
        assert_eq!(count, 1);
        let mut changed = current.clone();
        changed["composition"]["tools"] = json!("spore-regular");
        assert_eq!(
            session_state(std::slice::from_ref(&record), &history, &changed),
            (vec![], 0)
        );
        changed = current;
        changed["system"] = json!("Literal spore-slim text");
        assert_eq!(session_state(&[record], &history, &changed), (vec![], 0));
    }
    #[test]
    fn session_state_keeps_only_the_latest_projection_payload() {
        let identity = json!({"context":"spore-slim"});
        let history = vec![
            spore_models::Message::user("old"),
            spore_models::Message::assistant_text("old answer"),
            spore_models::Message::user("new"),
        ];
        let first = session_checkpoint(
            &json!({"header":{"type":"session"},"entries":[{"type":"compaction","marker":"old"}]}),
            &history[..2],
            &identity,
        )
        .unwrap();
        let second = session_checkpoint(
            &json!({"entries":[{"type":"compaction","marker":"new"}]}),
            &history,
            &identity,
        )
        .unwrap();
        let (entries, count) = session_state(&[first, second], &history, &identity);
        assert_eq!(count, history.len());
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["type"], "session");
        assert_eq!(entries[1]["marker"], "new");
        assert!(!entries.iter().any(|entry| entry["marker"] == "old"));
    }
    #[test]
    fn a_checkpoint_survives_a_model_change() {
        let stored = json!({"system":"prompt","tools":[],"model":"old","context_window":1_000_000,"output_tokens":128_000,"retries":2});
        let current = json!({"system":"prompt","tools":[],"model":"new","context_window":500_000,"output_tokens":64_000,"retries":0});
        let history = vec![spore_models::Message::user("original")];
        let record = session_checkpoint(
            &json!({"header":{"type":"session"},"entries":[{"type":"compaction"}]}),
            &history,
            &stored,
        )
        .unwrap();
        let (entries, count) = session_state(&[record], &history, &current);
        assert_eq!((entries.len(), count), (2, 1));
    }
    #[test]
    fn session_checkpoints_restore_only_the_same_history_and_composition() {
        let identity = json!({"context":"spore-slim"});
        let history = vec![spore_models::Message::user("original")];
        let record = session_checkpoint(&json!({"header":{"type":"session","id":"one"},"entries":[{"id":"a","type":"message"}]}),&history,&identity).unwrap();
        let (entries, count) = session_state(std::slice::from_ref(&record), &history, &identity);
        assert_eq!(entries.len(), 2);
        assert_eq!(count, 1);
        assert_eq!(
            session_state(std::slice::from_ref(&record), &[], &identity),
            (vec![], 0)
        );
        assert_eq!(
            session_state(
                std::slice::from_ref(&record),
                &[spore_models::Message::user("changed")],
                &identity
            ),
            (vec![], 0)
        );
        assert_eq!(
            session_state(&[record], &history, &json!({"context":"spore-regular"})),
            (vec![], 0)
        );
        for data in [
            json!(null),
            json!({}),
            json!({"entries":false}),
            json!({"entries":[],"header":null}),
        ] {
            assert!(session_checkpoint(&data, &history, &identity).is_err());
        }
        assert!(session_checkpoint(&json!({"entries":[]}), &history, &identity).is_ok());
        assert_eq!(
            session_error(&spore_models::ModelError::IncompleteToolCall(None)),
            None
        );
        assert_eq!(session_error(&spore_models::ModelError::Quota), None);
        assert_eq!(session_error(&spore_models::ModelError::Cancelled), None);
        assert_eq!(
            session_error(&spore_models::ModelError::ContextLimit),
            Some("context window exceeded")
        );
    }
    #[test]
    fn defaults_are_all_spore_and_bad_sources_fail_closed() {
        let c = Composition::default();
        assert!(!c.uses_pi());
        assert!(Source::parse("none").is_err());
        assert!(c.runtime().is_ok());
        for value in [
            json!(null),
            json!({"preset":false}),
            json!({"tools":""}),
            json!({"unknown":0}),
        ] {
            assert!(serde_json::from_value::<Composition>(value).is_err());
        }
    }
}
