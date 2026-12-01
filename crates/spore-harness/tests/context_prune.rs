use spore_agent::ContextPass;
use spore_harness::{config::ContextPruneConfig, context::ContextManager};
use spore_models::scripted::ScriptedProvider;
use spore_models::{Message, Request, ToolCall};
use std::sync::Arc;

fn provider() -> Arc<ScriptedProvider> {
    Arc::new(ScriptedProvider::new(vec![]))
}

fn call(id: &str, name: &str) -> Message {
    let mut message = Message::assistant_text("");
    message.tool_calls.push(ToolCall {
        id: id.to_string(),
        name: name.to_string(),
        arguments: serde_json::json!({}),
    });
    message
}

fn model_view(manager: &ContextManager, messages: Vec<Message>) -> Vec<Message> {
    manager
        .model_view(Request {
            system: "test".into(),
            messages,
            tools: vec![],
            max_output_tokens: 100,
        })
        .unwrap()
        .messages
}

fn recent(messages: &mut Vec<Message>) {
    for index in 0..8 {
        messages.push(Message::user(format!("recent {index}")));
    }
}

#[test]
fn old_results_reduce_once_the_budget_is_exceeded() {
    let manager = ContextManager::new(provider());
    let body = "x".repeat(40_000);
    let mut messages = vec![
        Message::user("old task"),
        call("old-1", "custom"),
        Message::tool("old-1", body.as_str(), false),
        call("old-2", "custom"),
        Message::tool("old-2", body.as_str(), false),
    ];
    recent(&mut messages);

    let view = model_view(&manager, messages);

    assert_eq!(view[4].text, body);
    assert!(view[2].text.starts_with("[pruned: old \"custom\" result"));
    assert!(view[2].text.contains("40000 bytes; status unchanged"));
}

#[test]
fn work_inside_the_recent_window_is_never_reduced() {
    let manager = ContextManager::new(provider());
    let body = "x".repeat(40_000);
    let messages = vec![
        Message::user("old task"),
        call("old-1", "custom"),
        Message::tool("old-1", body.as_str(), false),
        call("old-2", "custom"),
        Message::tool("old-2", body.as_str(), false),
        // A live turn, so the completed interaction can still be archived.
        Message::user("current task"),
    ];

    let view = model_view(&manager, messages);

    assert_eq!(view[2].text, body);
    assert_eq!(view[4].text, body);
}

#[test]
fn explicit_disable_preserves_the_whole_model_view() {
    let manager = ContextManager::new(provider()).with_context_prune(&ContextPruneConfig {
        enabled: false,
        ..ContextPruneConfig::default()
    });
    let body = "x".repeat(40_000);
    let mut messages = vec![
        Message::user("old task"),
        call("old-1", "custom"),
        Message::tool("old-1", body.as_str(), false),
        call("old-2", "custom"),
        Message::tool("old-2", body.as_str(), false),
    ];
    recent(&mut messages);

    let view = model_view(&manager, messages);

    assert_eq!(view[2].text, body);
    assert_eq!(view[4].text, body);
}

#[test]
fn the_stale_tool_chars_override_still_caps_bash_results() {
    let manager = ContextManager::new(provider()).with_stale_tool_chars(Some(256));
    let body = "b".repeat(4_000);
    let mut messages = vec![
        Message::user("old task"),
        call("old-1", "bash"),
        Message::tool("old-1", body.as_str(), false),
    ];
    recent(&mut messages);

    let view = model_view(&manager, messages);

    assert!(view[2].text.contains("[... tool result middle pruned ...]"));
    assert!(view[2].text.len() < body.len());
}

#[test]
fn explicit_pruning_reuses_sent_replacements_when_history_grows() {
    let manager = ContextManager::new(provider()).with_stale_tool_chars(Some(256));
    let mut messages = vec![
        Message::user("old task"),
        call("bash", "bash"),
        Message::tool("bash", "b".repeat(4_000), false),
    ];
    recent(&mut messages);
    let first = model_view(&manager, messages.clone());
    assert!(
        first[2]
            .text
            .contains("[... tool result middle pruned ...]")
    );
    for index in 0..6 {
        let id = format!("large-{index}");
        messages.push(call(&id, "custom"));
        messages.push(Message::tool(&id, "x".repeat(40_000), false));
    }
    recent(&mut messages);
    let second = model_view(&manager, messages);
    assert_eq!(second[2], first[2]);
    assert!(
        second
            .iter()
            .any(|message| message.text.starts_with("[pruned: old \"custom\" result"))
    );
}

#[test]
fn a_small_request_is_left_alone() {
    let manager = ContextManager::new(provider());
    let body = "x".repeat(30_000);
    let mut messages = vec![
        Message::user("old task"),
        call("old-1", "custom"),
        Message::tool("old-1", body.as_str(), false),
    ];
    recent(&mut messages);

    let view = model_view(&manager, messages);

    // Below the result budget nothing is rewritten, so the prompt prefix stays
    // stable while ordinary turns grow.
    assert_eq!(view[2].text, body);
}

fn roomy_manager() -> ContextManager {
    // 32k window with no reserve: the trigger sits near 30k tokens.
    ContextManager::new(provider())
        .with_compact_reserve_tokens(0)
        .with_compact_threshold_percent(95)
}

fn history(results: usize, body: &str) -> Vec<Message> {
    let mut messages = vec![Message::user("old task")];
    for index in 0..results {
        let id = format!("old-{index}");
        messages.push(call(&id, "custom"));
        messages.push(Message::tool(&id, body, false));
    }
    recent(&mut messages);
    messages
}

#[test]
fn nothing_is_pruned_while_the_context_fits() {
    let manager = roomy_manager();
    let body = "x".repeat(40_000);
    // Two results exceed the result budget, but the context is far from full.
    let view = model_view(&manager, history(2, &body));
    assert_eq!(view[2].text, body);
    assert_eq!(view[4].text, body);
}

#[test]
fn replacements_are_sent_unchanged_once_pressure_prunes() {
    let manager = roomy_manager();
    let body = "x".repeat(40_000);
    // Eight results are about 80k tokens, over the trigger.
    let first = model_view(&manager, history(8, &body));
    assert!(first[2].text.starts_with("[pruned: old \"custom\" result"));

    // The next request only appends. Every earlier byte must be reused.
    let mut longer = history(8, &body);
    longer.push(Message::user("one more"));
    let second = model_view(&manager, longer);
    assert_eq!(second[..first.len()], first[..]);
}
