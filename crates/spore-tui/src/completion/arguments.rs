//! Finite slash-command arguments. Free-form text never opens this menu.
use super::{CompletionItem, CompletionKind, InputToken, Trigger};
use crate::commands::{CommandKind, command_spec};
use serde_json::Value;

fn context(query: &str) -> Option<(CommandKind, Vec<&str>, &str)> {
    let mut words = query.split_whitespace().collect::<Vec<_>>();
    let command = words
        .first()?
        .strip_prefix("//")
        .map(|name| format!("/{name}"));
    let spec = command_spec(command.as_deref().unwrap_or(words[0]))?;
    words.remove(0);
    let leaf = if query.ends_with(char::is_whitespace) {
        ""
    } else {
        words.pop()?
    };
    Some((spec.kind, words, leaf))
}

fn limited_slot(kind: CommandKind, words: &[&str]) -> bool {
    use CommandKind::*;
    matches!(
        (kind, words),
        (Goal, [])
            | (Goal, ["select" | "update" | "delete"])
            | (ApiProxy, [])
            | (ApiProxy, ["set", ..])
            | (
                Mode | ApprovalPolicy
                    | Delegate
                    | Adhd
                    | Storage
                    | Session
                    | Thinking
                    | SendQueue
                    | SendSteer,
                []
            )
    )
}

pub(super) fn token(chars: &[char], cursor: usize) -> Option<InputToken> {
    let prefix: String = chars[..cursor].iter().collect();
    // A doubled slash can invoke a command after draft text. A single slash
    // after prose is a skill mention, not a command argument context.
    let start = prefix
        .char_indices()
        .rev()
        .find_map(|(index, _)| {
            (prefix[index..].starts_with("//")
                && (index == 0 || prefix[..index].ends_with(char::is_whitespace)))
            .then_some(index)
        })
        .unwrap_or(0);
    let query = prefix[start..].trim_start();
    let (kind, words, leaf) = context(query)?;
    if !limited_slot(kind, &words) {
        return None;
    }
    Some(InputToken {
        start: cursor.saturating_sub(leaf.chars().count()),
        trigger: Trigger::Argument,
        query: query.into(),
        scope: None,
    })
}

pub(super) fn items(
    query: &str,
    goals: &[Value],
    efforts: Option<&[Value]>,
) -> Vec<CompletionItem> {
    use CommandKind::*;
    let Some((kind, words, leaf)) = context(query) else {
        return Vec::new();
    };
    let static_values: &[&str] = match (kind, words.as_slice()) {
        (Goal, []) => &[
            "set", "select", "save", "update", "delete", "list", "status", "pause", "resume",
            "clear",
        ],
        (Mode, []) => &["ask", "act"],
        (ApprovalPolicy, []) => &["status", "off", "lax", "strict", "profile"],
        (Delegate | Adhd, []) => &["on", "off", "status"],
        (Storage, []) => &["clean"],
        (Session, []) => &["delete", "trash"],
        (SendQueue | SendSteer, []) => &["always"],
        (Thinking, []) => &["default"],
        (ApiProxy, []) => &["configure", "set", "status", "log", "enable", "disable"],
        _ => &[],
    };
    let mut values = static_values
        .iter()
        .map(|value| (*value).to_owned())
        .collect::<Vec<_>>();
    match (kind, words.as_slice()) {
        (Goal, [action @ ("select" | "update" | "delete")]) => {
            if goals.is_empty() && *action == "select" {
                values.extend(
                    [
                        "solve",
                        "quality",
                        "security-analysis",
                        "performance-analysis",
                        "architecture-analysis",
                        "full-analysis",
                        "document",
                    ]
                    .map(str::to_owned),
                );
            }
            for goal in goals {
                if *action != "select" && goal["builtin"] != false {
                    continue;
                }
                if let Some(name) = goal["name"].as_str()
                    && !name.is_empty()
                    && name.len() <= 64
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                {
                    values.push(name.to_owned());
                }
            }
        }
        (Thinking, []) => {
            if let Some(efforts) = efforts {
                values.extend(efforts.iter().filter_map(Value::as_str).map(str::to_owned));
                if values.iter().any(|value| value == "none") {
                    values.push("off".into());
                }
            }
        }
        (ApiProxy, ["set", ..]) => {
            if leaf.starts_with("reasoning_level=") || leaf.starts_with("reasoning-level=") {
                let key = leaf
                    .split_once('=')
                    .map(|(key, _)| key)
                    .unwrap_or("reasoning_level");
                values.extend(
                    spore_protocol::api_proxy::REASONING_CHOICES
                        .map(|value| format!("{key}={value}")),
                );
            } else if leaf.starts_with("compatibility=") {
                values.extend(
                    spore_protocol::api_proxy::COMPATIBILITY_CHOICES
                        .map(|value| format!("compatibility={value}")),
                );
            } else {
                values.extend(
                    spore_protocol::api_proxy::KEYS
                        .iter()
                        .map(|key| format!("{}=", key.trim_start_matches("api_proxy.")))
                        .filter(|key| {
                            !words
                                .iter()
                                .skip(1)
                                .any(|word| word.starts_with(key.as_str()))
                        }),
                );
            }
        }
        _ => {}
    }
    let lower = leaf.to_ascii_lowercase();
    values
        .into_iter()
        .filter(|value| value.to_ascii_lowercase().starts_with(&lower))
        .map(|value| CompletionItem {
            label: value.clone(),
            insert: value,
            kind: CompletionKind::Argument,
            is_skill: false,
            is_file: false,
            priority: 0,
        })
        .collect()
}
