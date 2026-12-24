use spore_agent::ContextPass;
use spore_harness::context::{ContextManager, compaction_limit, compaction_threshold};
use spore_models::{scripted::*, *};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[test]
fn reserve_threshold_is_window_minus_reserve_with_an_eighty_percent_fallback() {
    assert_eq!(compaction_threshold(32_000, 16_384), 15_616);
    assert_eq!(compaction_threshold(32_000, 0), 32_000);
    // A reserve is clamped below the window so progress remains possible.
    assert_eq!(compaction_threshold(32_000, 40_000), 1);
    // A zero window is unknown and keeps the conservative fallback.
    assert_eq!(compaction_threshold(0, 16_384), 0);
}

#[test]
fn compaction_limit_combines_percent_absolute_and_reserve() {
    // Percent alone.
    assert_eq!(compaction_limit(1_000, 200, 80, 0), 800);
    // The absolute limit wins when it is lower than the percent limit.
    assert_eq!(compaction_limit(1_000, 200, 80, 500), 500);
    // Disabled percent and absolute limits leave the reserve-aware threshold.
    assert_eq!(compaction_limit(1_000, 200, 0, 0), 800);
    // An unknown window keeps the historical fallback.
    assert_eq!(
        compaction_limit(0, 200, 80, 0),
        compaction_threshold(0, 200)
    );
    assert_eq!(compaction_limit(0, 200, 80, 0), 0);
    // An absolute limit still works without a known window.
    assert_eq!(compaction_limit(0, 200, 80, 500), 500);
    // The reserve applies after the percent limit.
    assert_eq!(compaction_limit(1_000, 200, 100, 0), 800);
}

#[tokio::test]
async fn invalid_prefix_summary_falls_back_once_without_tools() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        Step {
            reply: Reply {
                tool_calls: vec![ToolCall {
                    id: "call-1".into(),
                    name: "read".into(),
                    arguments: serde_json::json!({"path": "x"}),
                }],
                ..Default::default()
            },
            ..Default::default()
        },
        Step {
            reply: Reply {
                text: "fallback summary".into(),
                ..Default::default()
            },
            ..Default::default()
        },
    ]));
    let manager = ContextManager::new(provider.clone());
    manager.compact_next();
    let request = Request {
        system: "session system".into(),
        messages: vec![Message::user("old work"), Message::user("current")].into(),
        tools: vec![ToolDefinition {
            name: "read".into(),
            description: "read a file".into(),
            parameters: serde_json::json!({"type": "object"}),
        }],
        max_output_tokens: 100,
    };

    let result = manager
        .apply(request, CancellationToken::new())
        .await
        .unwrap();

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].system, "session system");
    assert!(!requests[1].system.is_empty());
    assert_ne!(requests[1].system, "session system");
    assert!(requests[1].tools.is_empty());
    assert!(result.messages[0].text.contains("fallback summary"));
}

#[tokio::test]
async fn summary_reuses_the_canonical_prefix() {
    let provider = Arc::new(ScriptedProvider::new(vec![Step {
        reply: Reply {
            text: "prefix summary".into(),
            ..Default::default()
        },
        ..Default::default()
    }]));
    let manager = ContextManager::new(provider.clone());
    manager.compact_next();
    let tools = vec![ToolDefinition {
        name: "read".into(),
        description: "read a file".into(),
        parameters: serde_json::json!({"type": "object"}),
    }];
    let request = Request {
        system: "session system".into(),
        messages: vec![Message::user("old work"), Message::user("current")].into(),
        tools: tools.clone(),
        max_output_tokens: 100,
    };

    manager
        .apply(request, CancellationToken::new())
        .await
        .unwrap();

    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].system, "session system");
    assert_eq!(requests[0].tools.len(), 1);
    assert_eq!(requests[0].tools[0].name, "read");
    assert_eq!(requests[0].tools[0].parameters, tools[0].parameters);
    assert_eq!(requests[0].messages[0].text, "old work");
    assert!(
        requests[0]
            .messages
            .last()
            .is_some_and(|message| message.text.contains("Summarize the following"))
    );
}

#[tokio::test]
async fn reserve_threshold_compacts_before_eighty_percent() {
    let provider = Arc::new(ScriptedProvider::new(vec![Step {
        reply: Reply {
            text: "reserve threshold summary".into(),
            ..Default::default()
        },
        ..Default::default()
    }]));
    let manager = ContextManager::new(provider.clone());
    let request = Request {
        system: "test".into(),
        messages: vec![Message::user("x".repeat(70_000)), Message::user("current")].into(),
        tools: vec![],
        max_output_tokens: 100,
    };
    let estimated = request.estimated_tokens() + request.max_output_tokens;
    assert!(estimated > compaction_threshold(32_000, 16_384));
    assert!(estimated <= 32_000 * 4 / 5);
    let result = manager
        .apply(request, CancellationToken::new())
        .await
        .unwrap();
    assert!(
        result.messages[0]
            .text
            .contains("reserve threshold summary")
    );
    assert_eq!(result.messages[1], Message::user("x".repeat(70_000)));
    assert_eq!(result.messages[2].text, "current");
    assert_eq!(provider.requests().len(), 1);
}

#[tokio::test]
async fn compaction_preserves_user_constraints_and_original_history() {
    let provider = Arc::new(ScriptedProvider::new(vec![Step {
        reply: Reply {
            text: "Required constraint: Never delete user files. Earlier work summarized.".into(),
            ..Default::default()
        },
        ..Default::default()
    }]));
    let manager = ContextManager::new(provider);
    manager.compact_next();
    let messages = vec![
        Message::user("Never delete user files."),
        Message::tool("one", "old output", false),
        Message::user("continue"),
    ];
    let original = messages.clone();
    let request = Request {
        system: "test".into(),
        messages: messages.into(),
        tools: vec![],
        max_output_tokens: 100,
    };
    let result = manager
        .apply(request, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        result
            .messages
            .iter()
            .filter(|m| m.role == "user" && m.text == "Never delete user files.")
            .count(),
        1
    );
    assert!(result.messages[0].text.contains("Never delete user files."));
    assert_eq!(result.messages[0].role, "assistant");
    assert_eq!(result.system, "test");
    assert_eq!(result.messages[2].text, "continue");
    assert!(!result.messages.iter().any(|m| m.text == "old output"));
    assert_eq!(original[1].text, "old output");
}

#[tokio::test]
async fn automatic_compaction_retains_the_complete_current_interaction() {
    let provider = Arc::new(ScriptedProvider::new(vec![Step {
        reply: Reply {
            text: "required constraints carried separately".into(),
            ..Default::default()
        },
        ..Default::default()
    }]));
    let manager = ContextManager::new(provider.clone());
    let mut current = Message::user("current response");
    current.role = "assistant".into();
    current.tool_calls.push(ToolCall {
        id: "current-call".into(),
        name: "read".into(),
        arguments: serde_json::json!({}),
    });
    let retained = vec![
        Message::user("current"),
        current,
        Message::tool("current-call", "current result", false),
    ];
    let mut messages = vec![Message::user("x".repeat(70_000))];
    messages.extend(retained.clone());
    let result = manager
        .apply(
            Request {
                system: "protected system constraints".into(),
                messages: messages.into(),
                tools: vec![],
                max_output_tokens: 100,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(result.messages.ends_with(&retained));
    assert_eq!(result.messages.len(), retained.len() + 2);
    assert_eq!(result.messages[1], Message::user("x".repeat(70_000)));
    assert_eq!(provider.requests().len(), 1);
    assert_eq!(result.system, "protected system constraints");
}

#[tokio::test]
async fn failed_manual_summary_is_visible() {
    let manager = ContextManager::new(Arc::new(ScriptedProvider::new(vec![Step {
        error: Some("summary unavailable".into()),
        ..Default::default()
    }])));
    manager.compact_next();
    let result = manager
        .apply(
            Request {
                system: String::new(),
                messages: vec![Message::user("old"), Message::user("hello")].into(),
                tools: vec![],
                max_output_tokens: 10,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("summary unavailable")
    );
}

#[tokio::test]
async fn the_output_reservation_alone_never_triggers_compaction() {
    let provider = Arc::new(ScriptedProvider::new(vec![]));
    let manager = ContextManager::new(provider.clone());
    let trigger = compaction_threshold(32_000, 16_384);
    let request = Request {
        system: "test".into(),
        messages: vec![Message::user("x".repeat(56_000)), Message::user("current")].into(),
        tools: vec![],
        max_output_tokens: 4_096,
    };
    let estimate = request.estimated_tokens();
    assert!(estimate <= trigger, "the estimate alone fits the trigger");
    assert!(
        estimate + request.max_output_tokens > trigger,
        "only the output reservation crossed the trigger"
    );
    let result = manager
        .apply(request, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.messages.len(), 2);
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn measured_context_over_the_limit_compacts_a_small_request() {
    let provider = Arc::new(ScriptedProvider::new(vec![Step {
        reply: Reply {
            text: "measured summary".into(),
            ..Default::default()
        },
        ..Default::default()
    }]));
    let manager = ContextManager::new(provider.clone());
    manager.observe(&Usage {
        input_tokens: 30_000,
        output_tokens: 500,
        cache_read_tokens: 2_000,
        cache_write_tokens: 0,
    });
    let request = Request {
        system: "test".into(),
        messages: vec![Message::user("old"), Message::user("current")].into(),
        tools: vec![],
        max_output_tokens: 100,
    };
    assert!(
        request.estimated_tokens() <= compaction_threshold(32_000, 16_384),
        "the estimate is far below the trigger"
    );
    let result = manager
        .apply(request, CancellationToken::new())
        .await
        .unwrap();
    assert!(result.messages[0].text.contains("measured summary"));
    assert_eq!(result.messages[1].text, "old");
    assert_eq!(result.messages[2].text, "current");
    assert_eq!(provider.requests().len(), 1);
}

#[tokio::test]
async fn a_measured_context_below_the_limit_keeps_a_large_estimate() {
    let provider = Arc::new(ScriptedProvider::new(vec![]));
    let manager = ContextManager::new(provider.clone());
    manager.observe(&Usage {
        input_tokens: 1_000,
        output_tokens: 100,
        ..Default::default()
    });
    let request = Request {
        system: "test".into(),
        messages: vec![Message::user("x".repeat(70_000)), Message::user("current")].into(),
        tools: vec![],
        max_output_tokens: 100,
    };
    assert!(request.estimated_tokens() > compaction_threshold(32_000, 16_384));
    let result = manager
        .apply(request, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.messages.len(), 2);
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn a_reply_without_a_prompt_total_leaves_the_estimate_in_force() {
    let provider = Arc::new(ScriptedProvider::new(vec![Step {
        reply: Reply {
            text: "estimated summary".into(),
            ..Default::default()
        },
        ..Default::default()
    }]));
    let manager = ContextManager::new(provider.clone());
    manager.observe(&Usage {
        input_tokens: 0,
        output_tokens: 900,
        ..Default::default()
    });
    let request = Request {
        system: "test".into(),
        messages: vec![Message::user("x".repeat(70_000)), Message::user("current")].into(),
        tools: vec![],
        max_output_tokens: 100,
    };
    let result = manager
        .apply(request, CancellationToken::new())
        .await
        .unwrap();
    assert!(result.messages[0].text.contains("estimated summary"));
    assert_eq!(provider.requests().len(), 1);
}
