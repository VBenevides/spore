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

/// A history above 60% of the 32000 token window, with one current interaction.
fn history(tail_chars: usize) -> Request {
    Request {
        system: "test".into(),
        messages: vec![
            Message::user("Never delete user files."),
            Message::tool("one", filled(80_000), false),
            Message::user("current task"),
            Message::tool("two", filled(tail_chars), false),
        ],
        tools: vec![],
        max_output_tokens: 100,
    }
}

fn above_trigger(mut request: Request) -> Request {
    // Keep the summary boundary and grow only the current interaction.
    request.messages[3] = Message::tool("two", filled(20_000), false);
    request
}

#[tokio::test]
async fn a_prepared_summary_is_reused_when_the_input_boundary_still_matches() {
    let provider = Arc::new(ScriptedProvider::new(vec![summary_step("summary text")]));
    let manager = ContextManager::new(provider.clone()).with_compact_reserve_tokens(8_000);
    let request = history(1_000);
    let (prepared, _) = manager.speculate(&request, CancellationToken::new()).await;
    assert_eq!(prepared.unwrap(), Some(2));
    let usage = manager.wait_speculation().await;
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].output_tokens, 20);
    // The same boundary is not summarized twice.
    let (again, none) = manager.speculate(&request, CancellationToken::new()).await;
    assert_eq!(again.unwrap(), None);
    assert!(none.is_empty());
    assert_eq!(provider.requests().len(), 1);
    // The reuse path performs no second provider call.
    let transition = manager
        .apply(above_trigger(history(1_000)), CancellationToken::new())
        .await;
    let _ = transition.expect("the prepared summary applies");
    assert_eq!(provider.requests().len(), 1);
}

#[tokio::test]
async fn a_content_change_at_the_same_boundary_is_not_treated_as_a_duplicate() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        summary_step("first summary"),
        summary_step("second summary"),
    ]));
    let manager = ContextManager::new(provider.clone()).with_compact_reserve_tokens(8_000);
    let request = history(1_000);
    let (prepared, _) = manager.speculate(&request, CancellationToken::new()).await;
    assert_eq!(prepared.unwrap(), Some(2));
    manager.wait_speculation().await;
    let mut changed = request.clone();
    changed.messages[0] = Message::user("Never delete user files, and never move them.");
    let (prepared, _) = manager.speculate(&changed, CancellationToken::new()).await;
    assert_eq!(prepared.unwrap(), Some(2));
    manager.wait_speculation().await;
    assert_eq!(provider.requests().len(), 2);
    let transition = manager
        .apply(above_trigger(changed), CancellationToken::new())
        .await
        .expect("the second prepared summary applies");
    assert!(transition.messages[0].text.contains("second summary"));
    assert_eq!(provider.requests().len(), 2);
}

#[tokio::test]
async fn a_changed_boundary_cancellation_or_failure_discards_the_prepared_summary() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        summary_step("stale summary"),
        summary_step("fallback summary"),
        Step {
            error: Some("provider failed".into()),
            ..Default::default()
        },
    ]));
    let manager = ContextManager::new(provider.clone()).with_compact_reserve_tokens(8_000);
    let request = history(1_000);
    let (prepared, _) = manager.speculate(&request, CancellationToken::new()).await;
    assert_eq!(prepared.unwrap(), Some(2));
    manager.wait_speculation().await;
    // A changed input boundary invalidates the stored summary.
    let mut changed = above_trigger(history(1_000));
    changed.messages[0] = Message::user("Never delete user files, and never move them.");
    let transition = manager
        .apply(changed, CancellationToken::new())
        .await
        .expect("a synchronous summary still completes");
    assert!(
        transition.messages[0].text.contains("fallback summary"),
        "{}",
        transition.messages[0].text
    );
    // A cancelled preparation stores nothing and keeps the synchronous fallback.
    let (cancelled, _) = manager
        .speculate(&request, {
            let cancel = CancellationToken::new();
            cancel.cancel();
            cancel
        })
        .await;
    assert!(cancelled.is_ok());
    assert!(manager.wait_speculation().await.is_empty());
    // A failed summarization is reported and stores nothing.
    manager.discard_speculation();
    let (failed, _) = manager.speculate(&request, CancellationToken::new()).await;
    assert!(failed.is_ok());
    assert!(manager.wait_speculation().await.is_empty());
}

#[tokio::test]
async fn unused_preparation_is_discarded_and_never_leaks_into_another_route() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        summary_step("prepared"),
        summary_step("synchronous"),
    ]));
    let manager = ContextManager::new(provider.clone()).with_compact_reserve_tokens(8_000);
    let request = history(1_000);
    let _ = manager.speculate(&request, CancellationToken::new()).await;
    manager.wait_speculation().await;
    manager.discard_speculation();
    let transition = manager
        .apply(above_trigger(history(1_000)), CancellationToken::new())
        .await
        .expect("synchronous summary");
    assert!(transition.messages[0].text.contains("synchronous"));
    assert_eq!(provider.requests().len(), 2);
    // Small histories never pay for a preparation.
    let (quiet, usage) = manager
        .speculate(
            &Request {
                system: "test".into(),
                messages: vec![Message::user("small")],
                tools: vec![],
                max_output_tokens: 10,
            },
            CancellationToken::new(),
        )
        .await;
    assert_eq!(quiet.unwrap(), None);
    assert!(usage.is_empty());
}
