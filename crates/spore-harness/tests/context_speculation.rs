use spore_agent::ContextPass;
use spore_harness::context::ContextManager;
use spore_models::{scripted::*, *};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn summary_step(text: &str) -> Step {
    Step {
        reply: Reply {
            text: text.into(),
            usage: Usage {
                input_tokens: 40,
                output_tokens: 20,
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    }
}

fn filled(chars: usize) -> String {
    "x".repeat(chars)
}

fn history(tail_chars: usize) -> Request {
    Request {
        system: "test".into(),
        messages: vec![
            Message::user("Never delete user files."),
            Message::tool("one", filled(80_000), false),
            Message::user("current task"),
            Message::tool("two", filled(tail_chars), false),
        ]
        .into(),
        tools: vec![],
        max_output_tokens: 100,
    }
}

fn above_trigger(mut request: Request) -> Request {
    // Keep the summary boundary and grow only the current interaction.
    request.messages[3] = Message::tool("two", filled(20_000), false);
    request
}

/// One compaction per turn. The second pass finds a small request and does no work.
#[tokio::test]
async fn compaction_runs_once_and_a_second_pass_finds_nothing_to_do() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        summary_step("first summary"),
        summary_step("second summary"),
    ]));
    let manager = ContextManager::new(provider.clone()).with_compact_reserve_tokens(8_000);
    let compacted = manager
        .apply(above_trigger(history(1_000)), CancellationToken::new())
        .await
        .expect("the summary runs inside the call");
    assert!(
        compacted.messages[0].text.contains("first summary"),
        "{}",
        compacted.messages[0].text
    );
    assert_eq!(provider.requests().len(), 1, "one summary per compaction");
    let again = manager
        .apply(compacted.clone(), CancellationToken::new())
        .await
        .expect("a compacted request needs no second summary");
    assert_eq!(again.messages[0].text, compacted.messages[0].text);
    assert_eq!(
        provider.requests().len(),
        1,
        "a compacted request does not summarize again"
    );
}

/// E3: the stored summary describes the current content, never an earlier draft.
#[tokio::test]
async fn a_summary_reflects_the_content_of_the_current_request() {
    let provider = Arc::new(ScriptedProvider::new(vec![summary_step("changed summary")]));
    let manager = ContextManager::new(provider.clone()).with_compact_reserve_tokens(8_000);
    let mut changed = above_trigger(history(1_000));
    changed.messages[0] = Message::user("Never delete user files, and never move them.");
    let transition = manager
        .apply(changed, CancellationToken::new())
        .await
        .expect("the inline summary completes");
    assert!(
        transition.messages[0].text.contains("changed summary"),
        "{}",
        transition.messages[0].text
    );
    let sent = &provider.requests()[0];
    assert!(
        sent.messages
            .iter()
            .any(|message| message.text.contains("and never move them")),
        "the summary request carries the current history"
    );
}

/// E4: a cancelled turn stops the summary and stores nothing.
#[tokio::test]
async fn a_cancelled_summary_fails_and_stores_nothing() {
    let provider = Arc::new(ScriptedProvider::new(vec![summary_step("unused summary")]));
    let manager = ContextManager::new(provider.clone()).with_compact_reserve_tokens(8_000);
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let result = manager
        .apply(above_trigger(history(1_000)), cancelled)
        .await;
    assert!(result.is_err(), "a cancelled turn stops the summary");
    assert_eq!(
        provider.requests().len(),
        0,
        "no summary starts after a cancel"
    );
    assert_eq!(manager.carried_summary(), None, "nothing is stored");
}

#[tokio::test]
async fn a_failed_summary_reports_the_error_and_stores_nothing() {
    let provider = Arc::new(ScriptedProvider::new(vec![Step {
        error: Some("provider failed".into()),
        ..Default::default()
    }]));
    let manager = ContextManager::new(provider).with_compact_reserve_tokens(8_000);
    let result = manager
        .apply(above_trigger(history(1_000)), CancellationToken::new())
        .await;
    let error = result.expect_err("the provider error is reported");
    assert!(error.to_string().contains("provider failed"), "{error}");
    assert_eq!(manager.carried_summary(), None, "nothing is stored");
}

/// E2: one compaction prints one report.
#[tokio::test]
async fn one_compaction_prints_one_report() {
    let provider = Arc::new(ScriptedProvider::new(vec![summary_step("summary")]));
    let manager = ContextManager::new(provider);
    let (events, mut received) = tokio::sync::mpsc::channel(16);
    let (result, usage) = manager
        .prepare_with_events(
            above_trigger(history(1_000)),
            CancellationToken::new(),
            events,
        )
        .await;
    assert!(result.is_ok());
    drop(manager);
    let mut reports = 0;
    while let Ok(event) = received.try_recv() {
        if let spore_agent::AgentEvent::CompactionReport { reused, .. } = event {
            assert!(!reused, "no report claims a reused summary");
            reports += 1;
        }
    }
    assert_eq!(reports, 1, "one compaction prints one report");
    assert_eq!(usage.len(), 1, "the summary is billed once");
}
