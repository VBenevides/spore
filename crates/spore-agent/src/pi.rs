//! Rust port of the reviewed Pi 1.10.0 prompt, truncation and compaction rules.
//! See pi_contract.json and docs/native-backends.md for provenance and deviations.
use super::PI_CONTRACT;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use spore_models::{Message, ModelError, ModelInfo, Provider, Reply, Request, Usage};
use std::{
    collections::BTreeSet,
    sync::{Arc, OnceLock},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub const RESERVE_TOKENS: usize = 16_384;
pub const KEEP_RECENT_TOKENS: usize = 20_000;
pub const SUMMARY_TOKENS: usize = 16_384;
pub const SPLIT_SUMMARY_MAX_TOKENS: usize = 8_000;
pub const MAX_LINES: usize = 2_000;
pub const MAX_BYTES: usize = 50 * 1024;

pub fn contract() -> &'static Value {
    static CONTRACT: OnceLock<Value> = OnceLock::new();
    CONTRACT.get_or_init(|| serde_json::from_str(PI_CONTRACT).expect("embedded Pi contract"))
}

pub fn assets(cwd: &str, selected: &[String]) -> Value {
    let mut data = contract().clone();
    // Adapt product identity without changing the pinned upstream reference.
    data["sections"]["preamble"] = json!(
        "You are Spore, a coding assistant running inside the Spore agent harness. Help users inspect files, run commands, and modify code."
    );
    data["sections"]["docs"] = json!(
        "<docs>\nSpore documentation (read only when the user asks about Spore itself):\n- Use the installed spore --help or spore-server --help for CLI options.\n- If the user provides a Spore source checkout, use its README.md and docs/ directory.\n- Relevant source documents: docs/native-backends.md, docs/server.md, docs/tui.md, docs/prompt.md, docs/resources.md, docs/execution.md, and docs/authentication.md.\n- Resolve these paths under that checkout, not the current project.\n- Do not assume that source documentation or extra executables are installed.\n- If the relevant documentation is unavailable, ask the user for its location.\n</docs>"
    );
    let mut snippets = Vec::new();
    let mut rules = Vec::<String>::new();
    if selected.iter().any(|t| t == "bash")
        && !selected
            .iter()
            .any(|t| matches!(t.as_str(), "grep" | "find" | "ls"))
    {
        rules.push("Use bash for file operations like ls, rg, find".into());
    }
    for tool in selected {
        if let Some(snippet) = data["snippets"][tool].as_str() {
            snippets.push(format!("- {tool}: {snippet}"));
        }
        if let Some(guidelines) = data["guidelines"][tool].as_array() {
            for rule in guidelines.iter().filter_map(Value::as_str) {
                // Pi's process-local PI_* model/session variables do not exist in
                // the host sandbox. Never advertise access to host credentials.
                if rule.contains("PI_*") {
                    continue;
                }
                if !rules.iter().any(|r| r == rule) {
                    rules.push(rule.into());
                }
            }
        }
    }
    rules.extend([
        "Be concise in your responses".into(),
        "Show file paths clearly when working with files".into(),
    ]);
    data["sections"]["tools"] = json!(format!(
        "<tools>\n{}\n\nAdditional tools may be available.\n</tools>",
        if snippets.is_empty() {
            "(none)".into()
        } else {
            snippets.join("\n")
        }
    ));
    data["sections"]["rules"] = json!(format!(
        "<rules>\n{}\n</rules>",
        rules
            .iter()
            .map(|r| format!("- {r}"))
            .collect::<Vec<_>>()
            .join("\n")
    ));
    data["sections"]["cwd"] = json!(format!("<cwd>\n{}\n</cwd>", cwd.replace('\\', "/")));
    // This port accepts text only. Do not promise unsupported image attachments.
    data["tools"][0]["description"] = json!(
        "Read the contents of a UTF-8 text file. Output is truncated to 2000 lines or 50KB (whichever is hit first). Use offset/limit for large files. When you need the full file, continue with offset until complete."
    );
    data["tools"][1]["description"] = json!(
        "Execute a bash command in the current working directory. Returns stdout and stderr. Output is truncated to last 2000 lines or 50KB (whichever is hit first). Full host captures are retained. Optionally provide a timeout in seconds; host timeout and execution policy still apply."
    );
    data["system"] = json!(
        ["preamble", "tools", "rules", "docs", "cwd"]
            .iter()
            .filter_map(|s| data["sections"][s].as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    );
    data["selected_tools"] = json!(selected);
    data["source_sha256"] = json!(format!("{:x}", Sha256::digest(PI_CONTRACT.as_bytes())));
    data
}

/// Pi's 2,000-line / 50 KiB limits, including UTF-8-safe partial tail lines.
/// Head truncation never displays a partial line, so it cannot grant its receipt.
pub fn truncate(text: &str, tail: bool) -> (String, bool) {
    let lines: Vec<_> = text.split_terminator('\n').collect();
    if lines.len() <= MAX_LINES && text.len() <= MAX_BYTES {
        return (text.into(), false);
    }
    let mut output = Vec::new();
    let mut bytes = 0;
    for line in if tail {
        lines.iter().rev().copied().collect::<Vec<_>>()
    } else {
        lines.clone()
    } {
        if output.len() == MAX_LINES {
            break;
        }
        let separator = usize::from(!output.is_empty());
        if bytes + separator + line.len() > MAX_BYTES {
            if tail && (output.is_empty() || output.iter().all(|l: &&str| l.trim().is_empty())) {
                let remaining = MAX_BYTES.saturating_sub(bytes + separator);
                let mut start = line.len().saturating_sub(remaining);
                while !line.is_char_boundary(start) {
                    start += 1;
                }
                output.push(&line[start..]);
            }
            break;
        }
        output.push(line);
        bytes += separator + line.len();
    }
    if tail {
        output.reverse();
    }
    (output.join("\n"), true)
}

fn chars(text: &str) -> usize {
    text.encode_utf16().count()
}
pub fn estimate_tokens(message: &Message) -> usize {
    // Pi estimates each image as 4,800 characters, independent of encoded size.
    let mut size = chars(&message.text) + message.images.len() * 4800;
    if let Some(thinking) = message
        .provider_data
        .as_ref()
        .and_then(|d| d[spore_models::SPORE_REASONING_KEY].as_str())
    {
        size += chars(thinking);
    }
    for call in &message.tool_calls {
        size += chars(&call.name) + chars(&call.arguments.to_string());
    }
    size.div_ceil(4)
}
pub fn should_compact(messages: &[Message], window: usize, reserve: usize) -> bool {
    messages.iter().map(estimate_tokens).sum::<usize>() > window.saturating_sub(reserve)
}

pub struct Compaction {
    pub cut: usize,
    pub requests: Vec<Request>,
    previous: String,
    split: bool,
    files: String,
}
pub fn summary_output_limit(model_output: usize, summary_tokens: usize, split_turn: bool) -> usize {
    let cap = if split_turn {
        summary_tokens.min(SPLIT_SUMMARY_MAX_TOKENS)
    } else {
        summary_tokens
    };
    model_output.min(cap).max(1)
}

/// Doubling is enough for a summary that stopped just past a split cap, and the
/// model output limit plus the room the prompt leaves in the window still bound
/// it. A cap that cannot grow keeps the retry identical to the first attempt.
pub fn wider_output_cap(request: &Request, model: &ModelInfo) -> usize {
    let doubled = request.max_output_tokens.saturating_mul(2);
    let by_model = if model.output_tokens == 0 {
        doubled
    } else {
        doubled.min(model.output_tokens)
    };
    if model.context_tokens == 0 {
        return by_model;
    }
    let room = model
        .context_tokens
        .saturating_sub(request.estimated_tokens())
        .max(1);
    by_model.min(room).max(request.max_output_tokens)
}

/// Return the one retry allowed for an empty or truncated summary.
pub fn summary_retry(
    provider: &Arc<dyn Provider>,
    request: &Request,
    reply: &Reply,
) -> Option<(Arc<dyn Provider>, Request)> {
    let cut_off = reply.truncated || reply.stop_reason == "length";
    if !(reply.text.trim().is_empty() || cut_off) || !reply.tool_calls.is_empty() {
        return None;
    }
    let retry = provider
        .without_reasoning()
        .unwrap_or_else(|| provider.clone());
    let mut retried = request.clone();
    if cut_off {
        retried.max_output_tokens = wider_output_cap(&retried, &retry.model());
    }
    Some((retry, retried))
}

async fn stream_summary(
    provider: Arc<dyn Provider>,
    request: Request,
    cancel: CancellationToken,
    usage: &mut Vec<Usage>,
) -> Result<Reply, ModelError> {
    let (tx, mut rx) = mpsc::channel(128);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let reply = provider.stream(request, tx, cancel).await;
    let _ = drain.await;
    let reply = reply?;
    usage.push(reply.usage.clone());
    Ok(reply)
}

/// Run one summary request with the bounded empty or truncated retry.
pub async fn summary_reply(
    provider: Arc<dyn Provider>,
    request: Request,
    cancel: CancellationToken,
    usage: &mut Vec<Usage>,
) -> Result<Reply, ModelError> {
    let reply = stream_summary(provider.clone(), request.clone(), cancel.clone(), usage).await?;
    let Some((retry, retried)) = summary_retry(&provider, &request, &reply) else {
        validate_summary(&reply)?;
        return Ok(reply);
    };
    let reply = stream_summary(retry, retried, cancel, usage).await?;
    validate_summary(&reply)?;
    Ok(reply)
}

impl Compaction {
    /// Pure Pi cut-point rules: user/assistant boundaries, never orphan tool results.
    pub fn prepare(messages: &[Message], keep: usize, output: usize) -> Option<Self> {
        Self::prepare_with_limit(messages, keep, output, output)
    }

    pub fn prepare_with_limit(
        messages: &[Message],
        keep: usize,
        model_output: usize,
        summary_tokens: usize,
    ) -> Option<Self> {
        let points: Vec<_> = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role != "tool")
            .map(|(i, _)| i)
            .collect();
        let mut cut = *points.first()?;
        let mut tokens = 0;
        for i in (0..messages.len()).rev() {
            let count = estimate_tokens(&messages[i]);
            if count == 0 {
                continue;
            }
            tokens += count;
            if tokens >= keep {
                cut = points
                    .iter()
                    .copied()
                    .find(|p| *p >= i)
                    .unwrap_or(*points.last()?);
                break;
            }
        }
        if cut == 0 {
            return None;
        }
        Self::build(messages, cut, model_output, summary_tokens)
    }

    /// Manual compaction keeps the latest interaction even when it fits within
    /// the recent-token budget. It needs an older completed interaction.
    pub fn prepare_manual(messages: &[Message], output: usize) -> Option<Self> {
        Self::prepare_manual_with_limit(messages, output, output)
    }

    pub fn prepare_manual_with_limit(
        messages: &[Message],
        model_output: usize,
        summary_tokens: usize,
    ) -> Option<Self> {
        let cut = messages
            .iter()
            .rposition(|message| message.role == "user")?;
        if cut == 0 {
            return None;
        }
        let useful = messages[..cut].iter().enumerate().any(|(index, message)| {
            message.role != "user" && !(index == 0 && summary_text(&message.text).is_some())
        });
        if !useful {
            return None;
        }
        Self::build(messages, cut, model_output, summary_tokens)
    }

    /// Manual compaction with the recent-token budget. A view above the budget
    /// uses the ordinary cut points, including a split turn with two summary
    /// requests. A view that fits still takes the forced manual cut.
    pub fn prepare_manual_with_budget(
        messages: &[Message],
        keep: usize,
        model_output: usize,
        summary_tokens: usize,
    ) -> Option<Self> {
        Self::prepare_with_limit(messages, keep, model_output, summary_tokens)
            .or_else(|| Self::prepare_manual_with_limit(messages, model_output, summary_tokens))
    }

    fn build(
        messages: &[Message],
        cut: usize,
        model_output: usize,
        summary_tokens: usize,
    ) -> Option<Self> {
        let turn = if messages[cut].role == "assistant" {
            (0..cut).rev().find(|i| messages[*i].role == "user")
        } else {
            None
        };
        let split = turn.is_some();
        let output = summary_output_limit(model_output, summary_tokens, split);
        let history_end = turn.unwrap_or(cut);
        let previous = messages
            .first()
            .and_then(|m| summary_text(&m.text))
            .unwrap_or("")
            .to_owned();
        let start = usize::from(!previous.is_empty());
        let mut requests = Vec::new();
        if history_end > start {
            let mut text = format!(
                "<conversation>\n{}\n</conversation>\n\n",
                serialize(&messages[start..history_end])
            );
            if previous.is_empty() {
                text.push_str(contract()["summary_prompt"].as_str()?);
            } else {
                text.push_str(&format!("<previous-summary>\n{previous}\n</previous-summary>\n\nThe messages above are NEW conversation messages to incorporate into the existing summary provided in <previous-summary> tags.\n\n{}", contract()["summary_update"].as_str()?));
            }
            requests.push(summary_request(text, output));
        }
        if let Some(turn) = turn {
            requests.push(summary_request(
                format!(
                    "# Conversation\n{}\n\n# Instructions\n{}",
                    serialize(&messages[turn..cut]),
                    contract()["turn_summary"].as_str()?
                ),
                output,
            ));
        }
        if requests.is_empty() {
            return None;
        }
        let mut read = BTreeSet::new();
        let mut modified = BTreeSet::new();
        for message in &messages[..cut] {
            for call in &message.tool_calls {
                if let Some(path) = call.arguments["path"].as_str() {
                    match call.name.as_str() {
                        "read" => {
                            read.insert(path.to_owned());
                        }
                        "write" | "edit" => {
                            modified.insert(path.to_owned());
                        }
                        _ => {}
                    }
                }
            }
        }
        // Carry deterministic file lists even when a summary model omits them.
        for (tag, set) in [("read-files", &mut read), ("modified-files", &mut modified)] {
            if let Some((_, rest)) = previous.split_once(&format!("<{tag}>\n"))
                && let Some((paths, _)) = rest.split_once(&format!("\n</{tag}>"))
            {
                set.extend(paths.lines().map(str::to_owned));
            }
        }
        read.retain(|p| !modified.contains(p));
        let mut files = String::new();
        for (tag, paths) in [("read-files", read), ("modified-files", modified)] {
            if !paths.is_empty() {
                files.push_str(&format!(
                    "\n\n<{tag}>\n{}\n</{tag}>",
                    paths.into_iter().collect::<Vec<_>>().join("\n")
                ));
            }
        }
        Some(Self {
            cut,
            requests,
            previous,
            split,
            files,
        })
    }
    pub fn finish(&self, messages: &[Message], summaries: &[String]) -> Vec<Message> {
        let mut summary = if self.split {
            let history = if summaries.len() > 1 {
                summaries[0].as_str()
            } else if self.previous.is_empty() {
                "No prior history."
            } else {
                &self.previous
            };
            format!(
                "{history}\n\n---\n\n**Turn Context (split turn):**\n\n{}",
                summaries.last().expect("completed summary")
            )
        } else {
            summaries[0].clone()
        };
        summary.push_str(&self.files);
        let mut view = vec![Message::user(format!(
            "The conversation history before this point was compacted into the following summary:\n\n<summary>\n{summary}\n</summary>"
        ))];
        view.extend_from_slice(&messages[self.cut..]);
        view
    }
}
fn summary_text(text: &str) -> Option<&str> {
    text.strip_prefix("The conversation history before this point was compacted into the following summary:\n\n<summary>\n")?.strip_suffix("\n</summary>")
}
fn summary_request(text: String, output: usize) -> Request {
    Request {
        system: contract()["summary_system"]
            .as_str()
            .expect("summary system")
            .into(),
        messages: vec![Message::user(text)].into(),
        tools: vec![],
        max_output_tokens: output,
    }
}
pub fn validate_summary(reply: &Reply) -> Result<(), ModelError> {
    if reply.truncated
        || reply.stop_reason == "length"
        || !reply.tool_calls.is_empty()
        || reply.text.trim().is_empty()
    {
        return Err(ModelError::Invalid(
            "Spore compaction requires a complete nonempty text summary without tools.".into(),
        ));
    }
    Ok(())
}
fn serialize(messages: &[Message]) -> String {
    let mut parts = Vec::new();
    for message in messages {
        if !message.text.is_empty() {
            let role = match message.role.as_str() {
                "assistant" => "Assistant",
                "tool" => "Tool result",
                _ => "User",
            };
            let mut text = message.text.clone();
            if message.role == "tool" && chars(&text) > 2000 {
                let mut count = 0;
                let head: String = text
                    .chars()
                    .take_while(|c| {
                        count += c.len_utf16();
                        count <= 2000
                    })
                    .collect();
                text = format!(
                    "{head}\n\n[... {} more characters truncated]",
                    chars(&text) - 2000
                );
            }
            parts.push(format!("[{role}]: {text}"));
        }
        if !message.tool_calls.is_empty() {
            let calls = message
                .tool_calls
                .iter()
                .map(|c| {
                    let args = c
                        .arguments
                        .as_object()
                        .map(|a| {
                            a.iter()
                                .map(|(k, v)| format!("{k}={v}"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default();
                    format!("{}({args})", c.name)
                })
                .collect::<Vec<_>>()
                .join("; ");
            parts.push(format!("[Assistant tool calls]: {calls}"));
        }
    }
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn image_estimates_match_pi_without_counting_encoded_bytes() {
        let image = spore_models::ImagePart::new("image/png", b"\x89PNG\r\n\x1a\n", None).unwrap();
        let mut message = Message::user("look").with_image(image.clone());
        assert_eq!(estimate_tokens(&message), 1201);
        message.images.push(image);
        assert_eq!(estimate_tokens(&message), 2401);
    }
    #[test]
    fn truncation_preserves_complete_head_lines_and_utf8_tail() {
        assert_eq!(
            truncate("zero\nfalse\n", true),
            ("zero\nfalse\n".into(), false)
        );
        assert_eq!(
            truncate(&"x".repeat(MAX_BYTES + 1), false),
            (String::new(), true)
        );
        let (tail, truncated) = truncate(&"🦀".repeat(MAX_BYTES), true);
        assert!(truncated && tail.len() == MAX_BYTES);
        let (head, truncated) = truncate(&"a\n".repeat(2001), false);
        assert!(truncated);
        assert_eq!(head.split('\n').count(), 2000);
    }
    #[test]
    fn compaction_never_starts_at_a_tool_result_and_omits_private_reasoning() {
        let mut assistant = Message::assistant_text("working");
        assistant.tool_calls.push(spore_models::ToolCall {
            id: "id".into(),
            name: "read".into(),
            arguments: json!({"path":"a","zero":0,"flag":false}),
        });
        assistant.provider_data = Some(json!({"spore_reasoning":"PRIVATE"}));
        let messages = vec![
            Message::user("old"),
            Message::assistant_text("done"),
            Message::user("new"),
            assistant,
            Message::tool("id", "x".repeat(20000), false),
        ];
        let plan = Compaction::prepare(&messages, 100, 1024).unwrap();
        assert_eq!(plan.cut, 3);
        assert!(
            !plan
                .requests
                .iter()
                .any(|r| r.messages[0].text.contains("PRIVATE"))
        );
        let view = plan.finish(&messages, &["history".into(), "turn".into()]);
        assert_eq!(view[1].role, "assistant");
        assert_eq!(view[2].tool_call_id.as_deref(), Some("id"));
        assert!(should_compact(&messages, 1000, 100));
        assert!(!should_compact(&[], 1000, 100));
    }
    #[test]
    fn manual_compaction_keeps_latest_interaction_below_keep_budget() {
        let summary = Message::user(
            "The conversation history before this point was compacted into the following summary:\n\n<summary>\nold summary\n</summary>",
        );
        let messages = vec![
            summary.clone(),
            Message::user("first question"),
            Message::assistant_text("first answer"),
            Message::user("second question"),
            Message::assistant_text("second answer"),
        ];
        let plan = Compaction::prepare_manual(&messages, 1024).unwrap();
        assert_eq!(plan.cut, 3);
        assert_eq!(plan.requests.len(), 1);
        let request = &plan.requests[0].messages[0].text;
        assert!(request.contains("first question"), "{request}");
        assert!(request.contains("first answer"), "{request}");
        assert!(!request.contains("second question"), "{request}");
        let view = plan.finish(&messages, &["merged summary".into()]);
        assert!(view[0].text.contains("merged summary"));
        assert_eq!(view[1].text, "second question");
        assert_eq!(view[2].text, "second answer");
        assert!(Compaction::prepare_manual(&messages[3..], 1024).is_none());
        assert!(
            Compaction::prepare_manual(
                &[
                    summary,
                    Message::user("only question"),
                    Message::assistant_text("only answer")
                ],
                1024
            )
            .is_none()
        );
    }
    #[test]
    fn summary_caps_follow_configured_split_and_model_limits() {
        let mut assistant = Message::assistant_text("working");
        assistant.tool_calls.push(spore_models::ToolCall {
            id: "id".into(),
            name: "read".into(),
            arguments: json!({"path":"a"}),
        });
        let split = vec![
            Message::user("old"),
            Message::assistant_text("done"),
            Message::user("new"),
            assistant,
            Message::tool("id", "x".repeat(20_000), false),
        ];
        let plan = Compaction::prepare_with_limit(&split, 100, 16_384, 10_000).unwrap();
        assert!(plan.split);
        assert_eq!(plan.requests.len(), 2);
        assert!(
            plan.requests
                .iter()
                .all(|request| request.max_output_tokens == 8_000)
        );
        let history = vec![
            Message::user("old question"),
            Message::assistant_text("old answer"),
            Message::user("current question"),
        ];
        let plan = Compaction::prepare_manual_with_limit(&history, 16_384, 4_096).unwrap();
        assert!(!plan.split);
        assert_eq!(plan.requests[0].max_output_tokens, 4_096);
        let plan = Compaction::prepare_manual_with_limit(&history, 2_048, 4_096).unwrap();
        assert_eq!(plan.requests[0].max_output_tokens, 2_048);
    }
    #[test]
    fn failed_summaries_cannot_replace_context() {
        for reply in [
            Reply::default(),
            Reply {
                text: "partial".into(),
                truncated: true,
                ..Default::default()
            },
        ] {
            assert!(validate_summary(&reply).is_err());
        }
    }
}
