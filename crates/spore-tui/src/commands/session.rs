//! Session summary, branch labels, and the session-tree picker.
//!
//! Every label comes from the client snapshot. Endpoint, script, credential,
//! and authentication values are never rendered.

use super::pickers::{PickerKind, Rail, RailFocus};
use super::{Choice, ChoiceAction, Pending, Picker};
use crate::ClientState;
use crate::sanitize;
use serde_json::Value;
use spore_protocol::Command;

/// Local session summary from the existing client snapshot. It deliberately
/// omits endpoint, script, credential, and authentication values.
pub(super) fn route_label(provider: Option<&str>, model: Option<&str>) -> String {
    match (
        provider.filter(|value| !value.is_empty()),
        model.filter(|value| !value.is_empty()),
    ) {
        (Some(provider), Some(model)) => format!("{provider}/{model}"),
        (Some(provider), None) => format!("{provider}/no model"),
        (None, Some(model)) => format!("no provider/{model}"),
        (None, None) => "no model selected".into(),
    }
}

pub fn session_summary(state: &ClientState) -> String {
    let session = state.snapshot["session"]
        .as_str()
        .filter(|value| !value.is_empty())
        .unwrap_or("not available");
    let workspace = state.snapshot["workspace"]
        .as_str()
        .filter(|value| !value.is_empty())
        .unwrap_or("not available");
    let route = route_label(
        state.snapshot["provider"].as_str(),
        state.snapshot["model"].as_str(),
    );
    let mode = state.snapshot["mode"]
        .as_str()
        .map(str::to_ascii_uppercase)
        .unwrap_or_else(|| "unknown".into());
    let pages = state.snapshot["page_count"]
        .as_u64()
        .unwrap_or(state.pages.total as u64);
    let history = state.snapshot["history_entries"]
        .as_u64()
        .map(|value| value.to_string())
        .unwrap_or_else(|| "unknown".into());
    let context = state.snapshot["context_limit"]
        .as_u64()
        .map(|value| value.to_string())
        .unwrap_or_else(|| "unknown".into());
    let bytes = state.snapshot["raw_history_bytes"]
        .as_u64()
        .map(|value| value.to_string())
        .unwrap_or_else(|| "unknown".into());
    format!(
        "Session: {session}\nWorkspace: {workspace}\n{mode} · {route} · pages {pages} · history {history}\nTokens: in {} · out {} · history bytes {bytes} · context limit {context}",
        state.input_tokens, state.output_tokens
    )
}

pub(super) fn session_id(state: &ClientState) -> Option<String> {
    state.snapshot["session"]
        .as_str()
        .filter(|session| !session.is_empty())
        .map(str::to_owned)
}

pub(super) fn current_page(state: &ClientState) -> Option<u64> {
    if state.pages.detached {
        return None;
    }
    state
        .pages
        .index
        .map(|index| index as u64 + 1)
        .or_else(|| {
            state.snapshot["page"]["index"]
                .as_u64()
                .map(|index| index.saturating_add(1))
        })
        .filter(|page| *page > 0)
}

pub(super) fn valid_branch_label(label: &str) -> bool {
    let label = label.trim();
    !label.is_empty()
        && label.chars().count() <= 80
        && !label
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '\\'))
}

#[derive(Clone, Copy)]
pub(super) enum TreeRows {
    Both,
    Pages,
}

pub(super) fn tree_picker(tree: &Value, rows: TreeRows) -> Picker {
    let current = tree["current"].as_str().unwrap_or_default();
    let mut items = Vec::new();
    if matches!(rows, TreeRows::Both) {
        for branch in tree["branches"].as_array().into_iter().flatten() {
            let session = branch["session"].as_str().unwrap_or_default();
            if session.is_empty() {
                continue;
            }
            let label = sanitize(branch["label"].as_str().unwrap_or(session));
            let model = sanitize(branch["model"].as_str().unwrap_or(""));
            let status = sanitize(branch["status"].as_str().unwrap_or("saved"));
            let pages = branch["pages"].as_u64().unwrap_or(0);
            let created = branch["created"].as_u64().unwrap_or(0);
            let marker = if branch["current"] == true {
                "●"
            } else {
                " "
            };
            let mut detail =
                format!("{marker} {label} · {session} · {status} · {pages}p · created {created}");
            if !model.is_empty() {
                detail.push_str(&format!(" · {model}"));
            }
            let preview = sanitize(branch["preview"].as_str().unwrap_or(""));
            if !preview.is_empty() {
                detail.push_str(&format!(" · {preview}"));
            }
            let action = if branch["current"] == true {
                ChoiceAction::Close
            } else {
                ChoiceAction::Send(
                    Command::Resume {
                        session: session.into(),
                    },
                    Pending::Resume,
                )
            };
            items.push(Choice {
                label: detail,
                model: None,
                action,
            });
        }
    }
    let pages = tree["pages"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    for page in pages {
        let number = page["page"].as_u64().unwrap_or(0);
        let prompt_id = page["prompt_id"].as_u64().unwrap_or(0);
        let preview = sanitize(page["preview"].as_str().unwrap_or(""));
        let marker = if page["current"] == true { "●" } else { " " };
        let mut markers = String::new();
        if page["favorite"] == true {
            markers.push_str(" · favorite");
        }
        if page["archived"] == true {
            markers.push_str(" · archived");
        }
        if page["detached"] == true {
            markers.push_str(" · detached");
        }
        let action = if page["current"] == true || page["detached"] == true {
            ChoiceAction::Close
        } else {
            ChoiceAction::Send(
                Command::RewindSession {
                    session: current.into(),
                    page: number,
                },
                Pending::Rewind,
            )
        };
        items.push(Choice {
            label: format!("{marker} Page {number} · {preview} · prompt {prompt_id}{markers}"),
            model: None,
            action,
        });
    }
    let selected = items
        .iter()
        .position(|choice| matches!(choice.action, ChoiceAction::Close))
        .unwrap_or(0);
    Picker {
        title: if matches!(rows, TreeRows::Pages) {
            "Rewind to page"
        } else {
            "Session tree"
        }
        .into(),
        items,
        selected,
        kind: if matches!(rows, TreeRows::Pages) {
            PickerKind::Rewind
        } else {
            PickerKind::Tree
        },
        filter: String::new(),
        searching: false,
        rail: Rail::default(),
        focus: RailFocus::Models,
        usage: None,
    }
}
