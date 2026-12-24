//! Unit coverage for the pruning port in `prune_policy.rs`.

use super::*;
use spore_models::ToolCall;

fn call(id: &str, name: &str, arguments: serde_json::Value) -> Message {
    let mut message = Message::assistant_text("");
    message.tool_calls.push(ToolCall {
        id: id.to_string(),
        name: name.to_string(),
        arguments,
    });
    message
}

fn result(id: &str, body: &str, is_error: bool) -> Message {
    Message::tool(id, body, is_error)
}

/// Every protection off: the pass may reduce anything it wants, at once.
fn eager() -> Policy {
    Policy {
        keep_recent: 0,
        keep_recent_groups: 0,
        min_saving_chars: 0,
        ..Policy::default()
    }
}

#[test]
fn bash_bodies_keep_their_head_and_tail() {
    let body = format!("{}{}", "h".repeat(8_192), "tailmarker");
    let mut messages = vec![
        call("call-1", "bash", serde_json::json!({ "command": "ls" })),
        result("call-1", &body, false),
    ];

    super::prune_policy::prune(&mut messages, &eager());

    let text = &messages[1].text;
    assert!(text.starts_with("h".repeat(Policy::default().bash_head_chars).as_str()));
    assert!(text.contains("[... tool result middle pruned ...]"));
    assert!(text.ends_with("tailmarker"));
    assert!(text.len() < body.len());
}

#[test]
fn the_saving_gate_keeps_small_requests_untouched() {
    let body = "h".repeat(9_000);
    let mut messages = vec![
        call("call-1", "bash", serde_json::json!({})),
        result("call-1", &body, false),
    ];

    super::prune_policy::prune(
        &mut messages,
        &Policy {
            keep_recent: 0,
            keep_recent_groups: 0,
            ..Policy::default()
        },
    );

    assert_eq!(messages[1].text, body);
}

#[test]
fn old_failures_reduce_and_keep_their_status() {
    let body = "f".repeat(20_000);
    let mut messages = vec![
        call("call-1", "bash", serde_json::json!({})),
        result("call-1", &body, true),
        call("call-2", "bash", serde_json::json!({})),
        result("call-2", &body, true),
    ];

    super::prune_policy::prune(&mut messages, &eager());

    for index in [1, 3] {
        let message = &messages[index];
        assert!(message.is_error);
        assert!(message.text.starts_with("[historical \"bash\" failure"));
        assert!(message.text.contains("[... old failure body omitted ...]"));
        assert!(
            message
                .text
                .ends_with("[recovery: the session journal keeps the full failure]")
        );
        assert!(message.text.len() < body.len());
    }
}

#[test]
fn a_short_failure_is_left_whole() {
    let body = "f".repeat(20_000);
    let tiny = "not found";
    let mut messages = vec![
        call("call-1", "bash", serde_json::json!({})),
        result("call-1", &body, true),
        call("call-2", "bash", serde_json::json!({})),
        result("call-2", &body, true),
        call("call-3", "bash", serde_json::json!({})),
        result("call-3", tiny, true),
    ];

    super::prune_policy::prune(&mut messages, &eager());

    assert_eq!(messages[5].text, tiny);
}

#[test]
fn successful_results_reduce_to_the_target() {
    let body = "r".repeat(40_000);
    let mut messages = vec![
        call("call-1", "custom", serde_json::json!({})),
        result("call-1", &body, false),
        call("call-2", "custom", serde_json::json!({})),
        result("call-2", &body, false),
    ];

    super::prune_policy::prune(&mut messages, &eager());

    // The newest result fits the budget and stays whole; the older one becomes a
    // marker with a short excerpt of its body.
    assert_eq!(messages[3].text, body);
    assert!(
        messages[1]
            .text
            .starts_with("[pruned: old \"custom\" result")
    );
    assert!(messages[1].text.contains("40000 bytes; status unchanged"));
    assert!(!messages[1].is_error);
}

#[test]
fn recent_work_is_never_reduced() {
    let body = "z".repeat(40_000);
    let mut messages = vec![
        call("call-1", "bash", serde_json::json!({})),
        result("call-1", &body, false),
    ];

    super::prune_policy::prune(&mut messages, &Policy::default());

    assert_eq!(messages[1].text, body);
}

#[test]
fn a_body_that_already_carries_a_notice_is_left_alone() {
    let body = format!(
        "[pruned: old \"custom\" result, 40000 bytes; status unchanged; the session journal keeps the full result]\n{}",
        "r".repeat(40_000)
    );
    let mut messages = vec![
        call("call-1", "custom", serde_json::json!({})),
        result("call-1", &body, false),
    ];

    super::prune_policy::prune(&mut messages, &eager());

    assert_eq!(messages[1].text, body);
}

#[test]
fn a_superseded_read_collapses_to_a_notice() {
    let mut messages = vec![
        call(
            "call-1",
            "read",
            serde_json::json!({ "path": "src/lib.rs" }),
        ),
        result("call-1", "old body", false),
        call(
            "call-2",
            "read",
            serde_json::json!({ "path": "./src/lib.rs" }),
        ),
        result("call-2", "new body", false),
    ];

    super::prune_policy::prune(&mut messages, &eager());

    assert_eq!(
        messages[1].text,
        "[pruned: this read of src/lib.rs is out of date; the file was read again later]"
    );
    assert_eq!(messages[3].text, "new body");
}

#[test]
fn a_read_without_a_later_read_is_kept_until_the_budget_needs_it() {
    let mut messages = vec![
        call(
            "call-1",
            "read",
            serde_json::json!({ "path": "src/lib.rs" }),
        ),
        result("call-1", "body", false),
    ];

    super::prune_policy::prune(&mut messages, &eager());

    assert_eq!(messages[1].text, "body");
}

#[test]
fn an_earlier_edit_result_is_superseded_by_a_later_read() {
    let mut messages = vec![
        call(
            "call-1",
            "edit",
            serde_json::json!({ "path": "src/lib.rs" }),
        ),
        result("call-1", "applied", false),
        call(
            "call-2",
            "read",
            serde_json::json!({ "path": "src/lib.rs" }),
        ),
        result("call-2", "fresh", false),
    ];

    super::prune_policy::prune(&mut messages, &eager());

    assert_eq!(
        messages[1].text,
        "[pruned: this edit result for src/lib.rs is out of date; the file was read again later]"
    );
}

#[test]
fn a_later_todo_result_replaces_an_earlier_one() {
    let mut messages = vec![
        call("call-1", "todo", serde_json::json!({})),
        result("call-1", "2 items", false),
        call("call-2", "todo", serde_json::json!({})),
        result("call-2", "3 items", false),
    ];

    super::prune_policy::prune(&mut messages, &eager());

    assert_eq!(
        messages[1].text,
        "[pruned: a later todo result replaces this one]"
    );
    assert_eq!(messages[3].text, "3 items");
}

fn long_history(results: usize, body: &str) -> Vec<Message> {
    (0..results)
        .flat_map(|n| {
            let id = format!("call-{n}");
            [
                call(&id, "custom", serde_json::json!({})),
                result(&id, body, false),
            ]
        })
        .collect()
}

#[test]
fn relief_targets_move_in_batches_and_keep_the_newest_results() {
    let history = |n| long_history(n, "x");
    // Eight results: four stay verbatim, one batch of four is eligible.
    assert_eq!(relief_targets(&history(8), 4, 4).len(), 4);
    // Nine to eleven results do not move the boundary, so the prefix is stable.
    for n in 9..=11 {
        assert_eq!(relief_targets(&history(n), 4, 4).len(), 4);
    }
    assert_eq!(relief_targets(&history(12), 4, 4).len(), 8);
    assert!(relief_targets(&history(4), 4, 4).is_empty());
}

#[test]
fn a_reduced_body_keeps_its_bytes_until_escalation_forces_it() {
    let mut messages: spore_models::Messages = (0..8)
        .flat_map(|index| {
            let id = format!("call-{index}");
            let body = format!("{index}{}", "r".repeat(3_999));
            [
                call(&id, "custom", serde_json::json!({})),
                result(&id, &body, false),
            ]
        })
        .collect::<Vec<_>>()
        .into();
    let targets = relief_targets(&messages, 4, 4);
    assert!(shrink_results(&mut messages, &targets, 1_000, false));
    let first = messages.clone();
    // A tighter limit without force must leave the sent bytes unchanged.
    assert!(!shrink_results(&mut messages, &targets, 200, false));
    assert_eq!(messages, first);
    // Escalation shortens the same body again.
    assert!(shrink_results(&mut messages, &targets, 200, true));
    assert_ne!(messages, first);
    // The newest results stay verbatim in both passes.
    assert!(messages.last().unwrap().text.starts_with("7rrrr"));
}

#[test]
fn repeated_unchanged_results_keep_one_excerpt_and_reference_the_same_evidence() {
    let body = "r".repeat(4_000);
    let mut messages: spore_models::Messages = long_history(8, &body).into();
    let targets = relief_targets(&messages, 4, 4);
    assert!(shrink_results(&mut messages, &targets, 1_000, false));
    let reference = evidence_reference(&body);
    for index in [1, 3, 5, 7] {
        let text = &messages[index].text;
        assert!(text.starts_with("[pruned: old \"custom\" result"), "{text}");
        assert!(text.contains(&reference), "{text}");
        assert!(text.contains("repeated unchanged evidence"), "{text}");
        assert!(text.contains(PRUNE_MARKER), "{text}");
        assert!(!text.contains("rrrrrrrrrrrrrrrr"), "{text}");
    }
    assert_eq!(messages.last().unwrap().text, body);
}

#[test]
fn call_index_keeps_the_last_duplicate_without_changing_arguments() {
    let mut messages = vec![
        call("duplicate", "read", serde_json::json!({"path":"old"})),
        call("", "read", serde_json::json!({"path":"ignored"})),
        call(
            "duplicate",
            "edit",
            serde_json::json!({
                "path":"current", "old_text":"x".repeat(32_768), "new_text":"replacement"
            }),
        ),
        result("duplicate", "applied", false),
        call("later", "read", serde_json::json!({"path":"current"})),
        result("later", "fresh", false),
        result("missing", "orphan", false),
    ];
    let original = messages.clone();
    super::prune_policy::prune(&mut messages, &eager());
    assert_eq!(
        messages[3].text,
        "[pruned: this edit result for current is out of date; the file was read again later]"
    );
    for index in [0, 1, 2, 4, 5, 6] {
        assert_eq!(messages[index], original[index]);
    }
}

fn pruning_median(calls: usize) -> std::time::Duration {
    let mut samples = Vec::new();
    for _ in 0..7 {
        let mut proposal = Message::assistant_text("");
        for index in 0..calls {
            proposal.tool_calls.push(ToolCall {
                id: format!("call-{index}"),
                name: "read".into(),
                arguments: serde_json::json!({}),
            });
        }
        let body = "x".repeat(2_000);
        let mut messages: spore_models::Messages = vec![Message::user("task"), proposal].into();
        for index in 0..calls {
            messages.push(result(&format!("call-{index}"), &body, false));
        }
        let targets = relief_targets(&messages, 0, 1);
        let started = std::time::Instant::now();
        assert!(shrink_results(&mut messages, &targets, 100, false));
        samples.push(started.elapsed());
        assert!(
            messages[2..]
                .iter()
                .all(|message| message.text.contains(PRUNE_MARKER))
        );
    }
    samples.sort();
    samples[samples.len() / 2]
}

#[test]
fn pruning_five_hundred_tool_calls_scales_near_linearly() {
    let small = pruning_median(50);
    let large = pruning_median(500);
    assert!(
        large < small * 30 + std::time::Duration::from_millis(5),
        "pruning 500 calls took {large:?}, pruning 50 calls took {small:?}"
    );
}
