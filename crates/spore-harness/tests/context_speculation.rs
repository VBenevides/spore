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

#[tokio::test(start_paused = true)]
async fn cancelling_a_foreground_summary_wait_preserves_owned_work_and_usage() {
    for complete_first in [false, true] {
        let mut step = summary_step("owned prepared summary");
        step.delay_ms = 30_000;
        let provider = Arc::new(ScriptedProvider::new(vec![step]));
        let manager = ContextManager::new(provider.clone()).with_compact_reserve_tokens(8_000);
        let request = history(1_000);
        manager
            .speculate(&request, CancellationToken::new())
            .await
            .0
            .unwrap();
        tokio::task::yield_now().await;
        assert_eq!(provider.requests().len(), 1);
        if complete_first {
            tokio::time::advance(std::time::Duration::from_secs(30)).await;
            tokio::task::yield_now().await;
        }
        let foreground = CancellationToken::new();
        let future = manager.prepare(above_trigger(request.clone()), foreground.clone());
        tokio::pin!(future);
        if !complete_first {
            tokio::select! {
                biased;
                result = &mut future => panic!("summary must still be pending: {result:?}"),
                _ = tokio::task::yield_now() => {},
            }
        }
        foreground.cancel();
        let (result, mut usage) =
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut future)
                .await
                .unwrap();
        assert!(matches!(result, Err(ModelError::Cancelled)));
        assert_eq!(request.messages[0].text, "Never delete user files.");
        usage.extend(manager.wait_speculation().await);
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].output_tokens, 20);
        assert!(manager.wait_speculation().await.is_empty());
        let applied = manager
            .apply(above_trigger(request), CancellationToken::new())
            .await
            .unwrap();
        assert!(applied.messages[0].text.contains("owned prepared summary"));
        assert_eq!(provider.requests().len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn cancelled_wait_does_not_publish_a_failed_or_invalid_preparation() {
    for failed in [false, true] {
        let mut step = summary_step("");
        step.delay_ms = 30_000;
        if failed {
            step.error = Some("synthetic provider failure".into());
        }
        let provider = Arc::new(ScriptedProvider::new(vec![step]));
        let manager = ContextManager::new(provider).with_compact_reserve_tokens(8_000);
        let request = history(1_000);
        manager
            .speculate(&request, CancellationToken::new())
            .await
            .0
            .unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let (result, _) = manager
            .prepare(above_trigger(request.clone()), cancel)
            .await;
        assert!(matches!(result, Err(ModelError::Cancelled)));
        manager.wait_speculation().await;
        assert_eq!(manager.carried_summary(), None);
        assert_eq!(request.messages[0].text, "Never delete user files.");
    }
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

/// An append-only interaction must not replace valid prefix preparation.
#[tokio::test(start_paused = true)]
async fn new_interactions_keep_pending_and_completed_preparations() {
    for completed in [false, true] {
        let mut step = summary_step("stable summary");
        step.delay_ms = 30_000;
        let provider = Arc::new(ScriptedProvider::new(vec![step]));
        let manager = ContextManager::new(provider.clone()).with_compact_reserve_tokens(8_000);
        let mut request = history(1_000);
        let (prepared, _) = manager.speculate(&request, CancellationToken::new()).await;
        assert_eq!(prepared.unwrap(), Some(2));
        tokio::task::yield_now().await;
        let mut usage = if completed {
            manager.wait_speculation().await
        } else {
            vec![]
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        for _ in 0..3 {
            request.messages.push(Message::user("next task"));
            let (result, attempts) = manager
                .speculate_with_events(&request, CancellationToken::new(), tx.clone())
                .await;
            result.unwrap();
            usage.extend(attempts);
        }
        usage.extend(manager.wait_speculation().await);
        assert_eq!(usage.len(), 1, "completed={completed}");
        assert_eq!(usage[0].output_tokens, 20);
        assert_eq!(provider.requests().len(), 1);
        while let Ok(event) = rx.try_recv() {
            assert!(!matches!(
                event,
                spore_agent::AgentEvent::Notice { .. }
                    | spore_agent::AgentEvent::CompactionReport {
                        discarded: true,
                        ..
                    }
            ));
        }
        let transition = manager
            .apply(above_trigger(request), CancellationToken::new())
            .await
            .expect("the original prefix still applies");
        assert!(transition.messages[0].text.contains("stable summary"));
        assert_eq!(provider.requests().len(), 1);
        assert_eq!(
            transition
                .messages
                .iter()
                .filter(|m| m.text == "next task")
                .count(),
            3
        );
    }
}

#[tokio::test(start_paused = true)]
async fn suffix_growth_beyond_the_retention_budget_replaces_pending_preparation() {
    let mut step = summary_step("old scope");
    step.delay_ms = 30_000;
    let provider = Arc::new(ScriptedProvider::new(vec![step, summary_step("new scope")]));
    let manager = ContextManager::new(provider.clone())
        .with_compact_reserve_tokens(8_000)
        .with_compact_keep_recent_tokens(1_000);
    let mut request = history(1_000);
    let (prepared, _) = manager.speculate(&request, CancellationToken::new()).await;
    assert_eq!(prepared.unwrap(), Some(2));
    tokio::task::yield_now().await;
    let mut result = Message::user(filled(4_000));
    result.role = "assistant".into();
    request.messages.push(result);
    request.messages.push(Message::user("next task"));
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let (prepared, _) = manager
        .speculate_with_events(&request, CancellationToken::new(), tx)
        .await;
    prepared.unwrap();
    manager.wait_speculation().await;
    assert_eq!(provider.requests().len(), 2);
    assert_eq!(
        provider.requests()[1].messages.len(),
        6,
        "the new target covers five messages"
    );
    let mut replacement = false;
    while let Ok(event) = rx.try_recv() {
        if let spore_agent::AgentEvent::Notice { message } = event {
            replacement |= message.contains("pending context-summary preparation");
        } else {
            assert!(!matches!(
                event,
                spore_agent::AgentEvent::CompactionReport {
                    discarded: true,
                    ..
                }
            ));
        }
    }
    assert!(
        replacement,
        "pending replacement is not a stale completed summary"
    );
}

#[tokio::test(start_paused = true)]
async fn covered_content_and_effective_source_changes_still_invalidate_preparation() {
    for completed in [false, true] {
        for change in ["prefix", "system", "carried summary"] {
            let mut step = summary_step("old summary");
            step.delay_ms = 30_000;
            let provider = Arc::new(ScriptedProvider::new(vec![
                step,
                summary_step("updated summary"),
            ]));
            let manager = ContextManager::new(provider.clone()).with_compact_reserve_tokens(8_000);
            let mut request = history(1_000);
            manager
                .speculate(&request, CancellationToken::new())
                .await
                .0
                .unwrap();
            tokio::task::yield_now().await;
            if completed {
                manager.wait_speculation().await;
            }
            match change {
                "prefix" => request.messages[0].text.push_str(" Preserve backups."),
                "system" => request.system.push_str(" Updated system instructions."),
                _ => manager.set_carried_summary("updated history".into()),
            }
            let (prepared, _) = manager.speculate(&request, CancellationToken::new()).await;
            assert_eq!(
                prepared.unwrap(),
                Some(2),
                "{change}, completed={completed}"
            );
            manager.wait_speculation().await;
            let transition = manager
                .apply(above_trigger(request), CancellationToken::new())
                .await
                .unwrap();
            assert!(transition.messages[0].text.contains("updated summary"));
            assert_eq!(provider.requests().len(), 2);
        }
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

#[tokio::test]
async fn completed_attempts_keep_usage_when_the_retry_fails_or_succeeds() {
    for retry_fails in [true, false] {
        let retry = if retry_fails {
            Step {
                error: Some("retry failed".into()),
                ..Default::default()
            }
        } else {
            summary_step("valid retry summary")
        };
        let provider = Arc::new(ScriptedProvider::new(vec![summary_step(""), retry]));
        let manager = ContextManager::new(provider.clone()).with_compact_reserve_tokens(8_000);
        let request = history(1_000);
        let (prepared, mut usage) = manager.speculate(&request, CancellationToken::new()).await;
        prepared.unwrap();
        usage.extend(manager.wait_speculation().await);
        assert_eq!(usage.len(), if retry_fails { 1 } else { 2 });
        assert_eq!(usage[0].output_tokens, 20);
        assert_eq!(provider.requests().len(), 2);
        let applied = manager.carried_summary();
        assert_eq!(applied, None);
        if !retry_fails {
            let next = manager
                .apply(above_trigger(request), CancellationToken::new())
                .await
                .unwrap();
            assert!(next.messages[0].text.contains("valid retry summary"));
            assert_eq!(provider.requests().len(), 2);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cancellation_during_the_retry_keeps_only_completed_usage() {
    let mut retry = summary_step("never used");
    retry.delay_ms = 30_000;
    let provider = Arc::new(ScriptedProvider::new(vec![summary_step(""), retry]));
    let manager = ContextManager::new(provider.clone()).with_compact_reserve_tokens(8_000);
    let request = history(1_000);
    let cancel = CancellationToken::new();
    manager.speculate(&request, cancel.clone()).await.0.unwrap();
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(provider.requests().len(), 2);
    cancel.cancel();
    let usage = manager.wait_speculation().await;
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].output_tokens, 20);
    assert!(manager.wait_speculation().await.is_empty());
}
