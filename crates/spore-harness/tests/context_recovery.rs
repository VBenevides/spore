use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::{Agent, AgentError, AgentEvent, ContextPass, SessionStore, Turn};
use spore_harness::context::ContextManager;
use spore_models::{
    Message, ModelError, ModelEvent, ModelInfo, Provider, Reply, Request, ToolCall, Usage,
    scripted::{ScriptedProvider, Step},
};
use spore_policy::{Mode, ToolPolicy, fake::FakeEnvironment};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
enum Outcome {
    Reply(Reply),
    ContextLimit,
    RetryExhaustedLimit,
}

/// The shared scripted provider can only return text provider errors. Recovery
/// needs the typed context-limit states, including an exhausted retry wrapper.
struct TypedProvider {
    steps: Mutex<VecDeque<Outcome>>,
    requests: Mutex<Vec<Request>>,
    model: ModelInfo,
}

impl TypedProvider {
    fn new(steps: Vec<Outcome>) -> Self {
        Self::with_model(steps, ModelInfo::default())
    }
    fn with_model(steps: Vec<Outcome>, model: ModelInfo) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
            requests: Mutex::new(vec![]),
            model,
        }
    }
    fn requests(&self) -> Vec<Request> {
        self.requests.lock().expect("request lock").clone()
    }
    fn remaining(&self) -> usize {
        self.steps.lock().expect("step lock").len()
    }
}

#[async_trait]
impl Provider for TypedProvider {
    fn model(&self) -> ModelInfo {
        self.model.clone()
    }
    async fn stream(
        &self,
        request: Request,
        _events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        self.requests.lock().expect("request lock").push(request);
        match self
            .steps
            .lock()
            .expect("step lock")
            .pop_front()
            .expect("unexpected provider call; script exhausted")
        {
            Outcome::Reply(reply) => Ok(reply),
            Outcome::ContextLimit => Err(ModelError::ContextLimit),
            Outcome::RetryExhaustedLimit => Err(ModelError::RetryExhausted {
                attempts: 2,
                source: Box::new(ModelError::ContextLimit),
            }),
        }
    }
}

/// Rejects oversized requests instead of assuming a scripted fallback fits.
#[derive(Default)]
struct SectionProvider {
    requests: Mutex<Vec<Request>>,
    invalid_section: bool,
    max_input_bytes: Option<usize>,
}

#[async_trait]
impl Provider for SectionProvider {
    fn model(&self) -> ModelInfo {
        ModelInfo::default()
    }

    async fn stream(
        &self,
        request: Request,
        _events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        self.requests.lock().unwrap().push(request.clone());
        if request.messages.iter().map(|m| m.text.len()).sum::<usize>()
            > self.max_input_bytes.unwrap_or(8_000)
        {
            return Err(ModelError::ContextLimit);
        }
        Ok(Reply {
            text: if self.invalid_section && request.messages[0].text.contains("rolling summary") {
                ""
            } else {
                "rolling summary"
            }
            .into(),
            usage: Usage {
                input_tokens: 100,
                output_tokens: 10,
                ..Default::default()
            },
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn oversized_restored_history_is_summarized_in_sections_without_losing_source_bytes() {
    let summaries = Arc::new(SectionProvider::default());
    let manager = Arc::new(ContextManager::new(summaries.clone()));
    let completion = Arc::new(TypedProvider::new(vec![
        Outcome::ContextLimit,
        answer("resumed", 1, 1),
    ]));
    let agent = agent(completion.clone(), manager);
    let mut history = old_history();
    history[2].text = "ação🦀".repeat(5_000);
    let expected = serde_json::to_string(&history).unwrap();
    let mut store = Memory::seeded(&history);
    let (result, events) = run(&agent, &mut history, &mut store, "current task").await;
    assert_eq!(result.unwrap(), "resumed");
    let stages: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ContextCompaction { active, stage } => {
                Some((*active, stage.as_deref().unwrap_or("")))
            }
            _ => None,
        })
        .collect();
    assert_eq!(stages.first(), Some(&(true, "preparing")));
    assert_eq!(
        stages.iter().filter(|(active, _)| !active).count(),
        1,
        "one recovery must not end/restart activity between provider requests"
    );
    assert!(!stages.last().unwrap().0);
    assert!(
        stages
            .iter()
            .any(|(_, stage)| stage.contains("summarizing section 2"))
    );
    assert!(
        stages
            .iter()
            .any(|(_, stage)| stage.contains("100% complete"))
    );
    assert_eq!(completion.requests().len(), 2);
    let calls = summaries.requests.lock().unwrap();
    assert!(calls.len() > 3);
    let sections: Vec<_> = calls
        .iter()
        .filter(|r| {
            r.messages.len() == 1
                && r.messages[0].text.starts_with("Previous section summary")
                && r.messages[0].text.len() <= 8_000
        })
        .collect();
    let mut source = String::new();
    for (index, request) in sections.iter().enumerate() {
        let text = &request.messages[0].text;
        if index > 0 {
            assert!(text.contains("rolling summary"));
        }
        source.push_str(
            text.split_once("serialized message):\n")
                .unwrap()
                .1
                .rsplit_once("\n\nProduce one updated summary")
                .unwrap()
                .0,
        );
        assert!(request.tools.is_empty());
    }
    assert_eq!(source, expected);
    assert_eq!(
        store
            .records()
            .iter()
            .filter(|r| r["type"] == "context_checkpoint")
            .count(),
        1
    );
    assert!(history.iter().any(|m| m.text == "Never delete user files."));
}

#[tokio::test]
async fn invalid_section_never_commits_a_partial_checkpoint() {
    let summaries = Arc::new(SectionProvider {
        invalid_section: true,
        ..Default::default()
    });
    let manager = Arc::new(ContextManager::new(summaries));
    let completion = Arc::new(TypedProvider::new(vec![Outcome::ContextLimit]));
    let agent = agent(completion, manager);
    let mut history = old_history();
    history[2].text = "large transcript ".repeat(3_000);
    let original = history.clone();
    let mut store = Memory::seeded(&history);
    let (result, _) = run(&agent, &mut history, &mut store, "current task").await;
    assert!(result.is_err());
    assert_eq!(history[..original.len()], original);
    assert!(
        !store
            .records()
            .iter()
            .any(|r| r["type"] == "context_checkpoint")
    );
    assert!(
        store
            .records()
            .iter()
            .any(|r| r["type"] == "usage" && r["source"] == "compaction")
    );
}

#[tokio::test]
async fn section_size_uses_a_token_budget_rather_than_a_byte_budget() {
    let summaries = Arc::new(SectionProvider {
        max_input_bytes: Some(100_000),
        ..Default::default()
    });
    let manager = ContextManager::new(summaries.clone());
    let request = Request {
        system: String::new(),
        messages: vec![
            Message::user("preserve me"),
            Message::assistant_text("history ".repeat(24_000)),
            Message::user("current task"),
        ]
        .into(),
        tools: vec![],
        max_output_tokens: 100,
    };
    let (result, usage) = manager.recover(request, CancellationToken::new()).await;
    assert!(result.unwrap().is_some());
    assert!(
        usage.len() <= 3,
        "do not needlessly serialize dozens of small requests"
    );
    let requests = summaries.requests.lock().unwrap();
    let section = requests
        .iter()
        .find(|r| r.messages[0].text.starts_with("Previous section summary"))
        .unwrap();
    assert!(
        section.messages[0].text.len() > 32_000,
        "32k tokens must not be mistaken for 32k bytes"
    );
}

#[tokio::test]
async fn section_recovery_has_a_hard_request_budget() {
    let summaries = Arc::new(SectionProvider::default());
    let manager = ContextManager::new(summaries.clone());
    let request = Request {
        system: String::new(),
        messages: vec![
            Message::user("preserve me"),
            Message::assistant_text("large transcript ".repeat(70_000)),
            Message::user("current task"),
        ]
        .into(),
        tools: vec![],
        max_output_tokens: 100,
    };
    let (result, usage) = manager.recover(request, CancellationToken::new()).await;
    assert!(result.unwrap_err().is_context_limit());
    assert!(!usage.is_empty());
    assert_eq!(summaries.requests.lock().unwrap().len(), 66);
}

#[tokio::test]
async fn exhausted_summary_context_recovery_reports_the_context_cause() {
    let summaries = Arc::new(TypedProvider::new(vec![Outcome::ContextLimit; 2]));
    let manager = Arc::new(ContextManager::new(summaries));
    let completion = Arc::new(TypedProvider::new(vec![Outcome::ContextLimit]));
    let agent = agent(completion, manager);
    let mut history = old_history();
    let mut store = Memory::seeded(&history);
    let (result, _) = run(&agent, &mut history, &mut store, "current task").await;
    assert!(matches!(
        result,
        Err(AgentError::ContextRecovery {
            reason: "summary input still exceeds the model context limit after bounded recovery"
        })
    ));
}

fn history_with_stale_tools() -> Request {
    let mut messages = vec![Message::user("Keep every user constraint.")];
    for index in 0..12 {
        let id = format!("tool-{index}");
        messages.push(Message::assistant(&Reply {
            tool_calls: vec![ToolCall {
                id: id.clone(),
                name: "bash".into(),
                arguments: json!({"command":"test"}),
            }],
            ..Default::default()
        }));
        messages.push(Message::tool(
            id,
            format!("head {} tail", "stale-body-".repeat(500)),
            false,
        ));
    }
    messages.push(Message::user("Current task stays verbatim."));
    Request {
        messages: messages.into(),
        max_output_tokens: 100,
        system: "Current system instructions".into(),
        tools: vec![],
    }
}

#[tokio::test]
async fn every_compaction_path_summarizes_the_same_pruned_model_view() {
    for mode in ["manual", "automatic", "forced"] {
        let provider = Arc::new(TypedProvider::new(vec![answer(
            "Keep every user constraint.",
            10,
            2,
        )]));
        let manager = ContextManager::new(provider.clone())
            .with_stale_tool_chars(Some(64))
            .with_compact_reserve_tokens(0);
        let request = history_with_stale_tools();
        let original = request.clone();
        let split = request.messages.len() - 1;
        let view = manager.model_view(request.clone()).unwrap();
        assert_ne!(view.messages[2].text, original.messages[2].text);
        let (result, usage) = match mode {
            "manual" => {
                manager.compact_next();
                manager.prepare(request, CancellationToken::new()).await
            }
            "automatic" => {
                manager.observe(&Usage {
                    input_tokens: 120_000,
                    ..Default::default()
                });
                manager.prepare(request, CancellationToken::new()).await
            }
            "forced" => {
                let (result, usage) = manager.recover(request, CancellationToken::new()).await;
                (result.map(|request| request.unwrap()), usage)
            }
            other => panic!("unknown mode {other}"),
        };
        let recovered = result.unwrap();
        assert_eq!(usage.len(), 1, "{mode}");
        assert_eq!(
            recovered.messages.last(),
            original.messages.last(),
            "{mode}"
        );
        let requests = provider.requests();
        assert_eq!(requests.len(), 1, "{mode}");
        assert_eq!(requests[0].system, original.system, "{mode}");
        assert_eq!(
            requests[0].messages[..split],
            view.messages[..split],
            "{mode}"
        );
        assert!(
            requests[0]
                .messages
                .last()
                .is_some_and(|message| message.text.contains("Summarize the following")),
            "{mode}"
        );
        assert_eq!(view.messages[..split][0], original.messages[0], "{mode}");
        assert_ne!(
            view.messages[..split][2].text,
            original.messages[2].text,
            "{mode}"
        );
        assert_eq!(
            original.messages[2].text.matches("stale-body-").count(),
            500
        );
    }
}

#[tokio::test]
async fn disabled_pruning_preserves_full_summary_input() {
    let provider = Arc::new(TypedProvider::new(vec![answer("summary", 10, 2)]));
    let manager = ContextManager::new(provider.clone()).with_context_prune(
        &spore_harness::config::ContextPruneConfig {
            enabled: false,
            ..Default::default()
        },
    );
    let request = history_with_stale_tools();
    let original = request.clone();
    manager
        .recover(request, CancellationToken::new())
        .await
        .0
        .unwrap()
        .unwrap();
    let requests = provider.requests();
    assert_eq!(
        requests[0].messages[..original.messages.len() - 1],
        original.messages[..original.messages.len() - 1]
    );
    assert!(
        requests[0]
            .messages
            .last()
            .is_some_and(|message| message.text.contains("Summarize the following"))
    );
}

#[tokio::test]
async fn summary_text_excludes_provider_replay_without_changing_normal_requests() {
    {
        let provider = Arc::new(TypedProvider::new(vec![answer("summary", 10, 2)]));
        let manager = ContextManager::new(provider.clone()).with_compact_reserve_tokens(0);
        let replay = json!([
            {"type":"reasoning","encrypted_content":"opaque-ciphertext-".repeat(65_536)},
            {"type":"function_call","call_id":"read-1","arguments":"{}"}
        ]);
        let mut old = Message::assistant_text("Keep the configuration unchanged.");
        old.provider_data = Some(replay.clone());
        let mut current = Message::assistant_text("Current reasoning must still replay.");
        current.provider_data = Some(json!({"spore_reasoning":"current private reasoning"}));
        let request = Request {
            messages: vec![
                Message::user("User constraint."),
                old,
                Message::user("Current task."),
                current,
            ]
            .into(),
            max_output_tokens: 100,
            system: "System instructions".into(),
            tools: vec![],
        };
        let original = request.clone();
        assert_eq!(
            manager.model_view(request.clone()).unwrap().messages,
            original.messages
        );
        let recovered = manager
            .recover(request, CancellationToken::new())
            .await
            .0
            .unwrap()
            .unwrap();
        let calls = provider.requests();
        assert_eq!(calls.len(), 1);
        let prefix = manager.model_view(original.clone()).unwrap();
        assert_eq!(calls[0].messages[..2], prefix.messages[..2]);
        assert!(
            !calls[0]
                .messages
                .iter()
                .any(|message| message.text.contains("opaque-ciphertext"))
        );
        assert_eq!(calls[0].messages[1].provider_data, Some(replay.clone()));
        assert_eq!(recovered.messages[1], original.messages[0]);
        assert_eq!(recovered.messages[2..], original.messages[2..]);
        assert_eq!(original.messages[1].provider_data, Some(replay));
    }
}

#[tokio::test]
async fn a_changed_pruned_view_is_summarized_from_the_current_request() {
    let provider = Arc::new(TypedProvider::new(vec![answer("new view", 10, 2)]));
    let manager = ContextManager::new(provider.clone())
        .with_stale_tool_chars(Some(64))
        .with_compact_reserve_tokens(0);
    let mut request = history_with_stale_tools();
    manager.observe(&Usage {
        input_tokens: 22_000,
        ..Default::default()
    });
    request.messages.push(Message::assistant(&Reply {
        tool_calls: vec![ToolCall {
            id: "new-call".into(),
            name: "bash".into(),
            arguments: json!({"command":"test"}),
        }],
        ..Default::default()
    }));
    request
        .messages
        .push(Message::tool("new-call", "new output", false));
    let split = request.messages.len() - 3;
    let expected = manager.model_view(request.clone()).unwrap();
    manager.compact_next();
    let (result, usage) = manager.prepare(request, CancellationToken::new()).await;
    assert!(result.unwrap().messages[0].text.contains("new view"));
    assert_eq!(usage.len(), 1, "one summary is billed");
    let calls = provider.requests();
    assert_eq!(calls.len(), 1, "the current view is summarized once");
    assert_eq!(calls[0].messages[..split], expected.messages[..split]);
}

#[tokio::test]
async fn summary_context_rejection_uses_one_standalone_fallback() {
    for rejection in [Outcome::ContextLimit, Outcome::RetryExhaustedLimit] {
        let provider = Arc::new(TypedProvider::new(vec![
            rejection,
            answer("recovered summary", 10, 2),
        ]));
        let manager = ContextManager::new(provider.clone());
        let mut original = history_with_stale_tools();
        original.messages[1].provider_data = Some(json!({"opaque": "ciphertext"}));
        let (result, usage) = manager
            .recover(original.clone(), CancellationToken::new())
            .await;
        assert!(
            result.unwrap().unwrap().messages[0]
                .text
                .contains("recovered summary")
        );
        assert_eq!(usage.len(), 1);
        let calls = provider.requests();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].system, original.system);
        assert!(calls[0].messages[1].provider_data.is_some());
        assert!(calls[1].tools.is_empty());
        assert_eq!(calls[1].messages.len(), 1);
        assert!(!calls[1].messages[0].text.contains("ciphertext"));
        assert!(
            calls[1].messages[0]
                .text
                .contains("Keep every user constraint.")
        );
        assert!(original.messages[1].provider_data.is_some());
    }
}

#[tokio::test]
async fn persistent_summary_context_rejection_is_bounded() {
    let provider = Arc::new(TypedProvider::new(vec![Outcome::ContextLimit; 66]));
    let manager = ContextManager::new(provider.clone()).with_stale_tool_chars(Some(64));
    let original = history_with_stale_tools();
    let expected = manager.model_view(original.clone()).unwrap();
    let (result, usage) = manager
        .recover(original.clone(), CancellationToken::new())
        .await;
    assert!(result.unwrap_err().is_context_limit());
    assert!(usage.is_empty());
    let calls = provider.requests();
    assert!(calls.len() > 2 && calls.len() <= 66);
    assert_eq!(
        calls[0].messages[..expected.messages.len() - 1],
        expected.messages[..expected.messages.len() - 1]
    );
    assert!(original.messages[2].text.contains("stale-body-"));
}

#[tokio::test]
async fn a_single_oversized_history_message_fails_without_truncating_it() {
    let provider = Arc::new(TypedProvider::new(vec![
        Outcome::ContextLimit,
        Outcome::ContextLimit,
    ]));
    let manager = ContextManager::new(provider.clone());
    let (result, usage) = manager
        .recover(
            Request {
                messages: vec![
                    Message::user("indivisible constraints"),
                    Message::user("current"),
                ]
                .into(),
                max_output_tokens: 100,
                system: String::new(),
                tools: vec![],
            },
            CancellationToken::new(),
        )
        .await;
    assert!(result.unwrap_err().is_context_limit());
    assert!(usage.is_empty());
    let calls = provider.requests();
    assert_eq!(calls.len(), 2);
    assert!(
        calls[1].messages[0]
            .text
            .contains("indivisible constraints")
    );
}

#[tokio::test]
async fn startup_pressure_uses_the_pruned_view_instead_of_saved_tool_bodies() {
    let provider = Arc::new(TypedProvider::with_model(
        vec![],
        ModelInfo {
            context_tokens: 500_000,
            output_tokens: 128_000,
            ..Default::default()
        },
    ));
    let manager = ContextManager::new(provider.clone())
        .with_stale_tool_chars(Some(64))
        .with_compact_after_tokens(200_000);
    let mut request = history_with_stale_tools();
    request.messages[2].text = "old tool output ".repeat(60_000);
    assert!(request.estimated_tokens() > 200_000);
    let view = manager.model_view(request.clone()).unwrap();
    assert!(view.estimated_tokens() < 200_000);
    let original = request.clone();
    let (tx, mut rx) = mpsc::channel(8);
    let (result, usage) = manager
        .prepare_with_events(request, CancellationToken::new(), tx)
        .await;
    assert_eq!(result.unwrap().messages, original.messages);
    assert!(usage.is_empty());
    assert!(provider.requests().is_empty());
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn measured_134k_context_does_not_cross_a_200k_trigger_for_a_500k_model() {
    let provider = Arc::new(TypedProvider::with_model(
        vec![],
        ModelInfo {
            context_tokens: 500_000,
            output_tokens: 128_000,
            ..Default::default()
        },
    ));
    let manager = ContextManager::new(provider.clone()).with_compact_after_tokens(200_000);
    manager.observe(&Usage {
        input_tokens: 133_700,
        output_tokens: 300,
        ..Default::default()
    });
    let request = history_with_stale_tools();
    let original = request.clone();
    let (tx, mut rx) = mpsc::channel(8);
    let (result, usage) = manager
        .prepare_with_events(request, CancellationToken::new(), tx)
        .await;
    assert_eq!(result.unwrap().messages, original.messages);
    assert!(usage.is_empty());
    assert!(provider.requests().is_empty());
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn replay_metadata_does_not_trigger_startup_compaction() {
    let provider = Arc::new(TypedProvider::new(vec![]));
    let manager = ContextManager::new(provider.clone()).with_compact_after_tokens(200_000);
    let replay = json!([{"type":"reasoning","encrypted_content":"opaque".repeat(200_000)}]);
    let mut old = Message::assistant_text("Small visible answer.");
    old.provider_data = Some(replay.clone());
    let request = Request {
        system: String::new(),
        tools: vec![],
        max_output_tokens: 100,
        messages: vec![
            Message::user("Earlier task"),
            old,
            Message::user("Current task"),
        ]
        .into(),
    };
    let original = request.clone();
    let (tx, mut rx) = mpsc::channel(8);
    let (prepared, usage) = manager
        .prepare_with_events(request, CancellationToken::new(), tx)
        .await;
    assert_eq!(prepared.unwrap().messages, original.messages);
    assert!(usage.is_empty());
    assert!(provider.requests().is_empty());
    assert!(
        rx.try_recv().is_err(),
        "no summary request means no compaction activity"
    );
    assert_eq!(original.messages[1].provider_data, Some(replay));
}

#[tokio::test]
async fn summary_activity_brackets_success_and_failure_without_transcript_notices() {
    for mode in ["prepare", "recover"] {
        for outcome in [answer("summary", 10, 2), Outcome::ContextLimit] {
            let succeeded = matches!(&outcome, Outcome::Reply(_));
            let mut outcomes = vec![outcome];
            if !succeeded {
                outcomes.extend(vec![Outcome::ContextLimit; 65]);
            }
            let provider = Arc::new(TypedProvider::new(outcomes));
            let manager = ContextManager::new(provider).with_compact_reserve_tokens(0);
            let (tx, mut rx) = mpsc::channel(256);
            let request = history_with_stale_tools();
            let cancel = CancellationToken::new();
            match mode {
                "prepare" => {
                    manager.compact_next();
                    let _ = manager.prepare_with_events(request, cancel, tx).await;
                }
                "recover" => {
                    let _ = manager.recover_with_events(request, cancel, tx).await;
                }
                other => panic!("unknown mode {other}"),
            }
            assert!(
                matches!(
                    rx.try_recv().unwrap(),
                    AgentEvent::ContextCompaction { active: true, .. }
                ),
                "{mode}"
            );
            let mut rest = Vec::new();
            while let Ok(event) = rx.try_recv() {
                rest.push(event);
            }
            assert!(
                matches!(
                    rest.last(),
                    Some(AgentEvent::ContextCompaction { active: false, .. })
                ),
                "{mode}"
            );
            let reports = rest
                .iter()
                .filter(|event| matches!(event, AgentEvent::CompactionReport { .. }))
                .count();
            assert_eq!(reports, usize::from(succeeded), "{mode}");
        }
    }
}

#[tokio::test]
async fn summary_activity_is_visible_while_the_provider_is_pending_and_stops_on_cancel() {
    let provider = Arc::new(spore_models::scripted::ScriptedProvider::new(vec![
        spore_models::scripted::Step {
            delay_ms: 30_000,
            ..Default::default()
        },
    ]));
    let manager = Arc::new(ContextManager::new(provider));
    manager.compact_next();
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let (tx, mut rx) = mpsc::channel(8);
    let task = tokio::spawn(async move {
        manager
            .prepare_with_events(history_with_stale_tools(), task_cancel, tx)
            .await
    });
    let active = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        active,
        AgentEvent::ContextCompaction { active: true, .. }
    ));
    assert!(!task.is_finished());
    cancel.cancel();
    let stopped = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        stopped,
        AgentEvent::ContextCompaction { active: false, .. }
    ));
    assert!(matches!(task.await.unwrap().0, Err(ModelError::Cancelled)));
}

#[derive(Default)]
struct Memory(Vec<Value>);
impl SessionStore for Memory {
    fn records(&self) -> &[Value] {
        &self.0
    }
    fn append(&mut self, record: Value) -> std::io::Result<()> {
        self.0.push(record);
        Ok(())
    }
}
impl Memory {
    fn seeded(history: &[Message]) -> Self {
        Self(
            history
                .iter()
                .map(|message| json!({"type":"message","message":message}))
                .collect(),
        )
    }
}

fn answer(text: &str, input: u64, output: u64) -> Outcome {
    Outcome::Reply(Reply {
        text: text.into(),
        usage: Usage {
            input_tokens: input,
            output_tokens: output,
            ..Default::default()
        },
        ..Default::default()
    })
}

fn summary_provider(text: &str, input: u64, output: u64) -> ScriptedProvider {
    ScriptedProvider::new(vec![Step {
        reply: Reply {
            text: text.into(),
            usage: Usage {
                input_tokens: input,
                output_tokens: output,
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    }])
}

/// An older interaction and the current one. The old messages are also seeded
/// into the journal so a checkpoint can archive exactly one prompt.
fn old_history() -> Vec<Message> {
    let mut call = Message::user("old assistant");
    call.role = "assistant".into();
    call.tool_calls.push(ToolCall {
        id: "old-call".into(),
        name: "read".into(),
        arguments: json!({"path":"old"}),
    });
    vec![
        Message::user("Never delete user files."),
        call,
        Message::tool("old-call", "old output", false),
    ]
}

fn agent(completion: Arc<dyn Provider>, context: Arc<ContextManager>) -> Agent {
    Agent::new(
        completion,
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, Vec::<String>::new()),
    )
    .unwrap()
    .with_context(context)
}

async fn run(
    agent: &Agent,
    history: &mut Vec<Message>,
    store: &mut Memory,
    prompt: &str,
) -> (Result<String, AgentError>, Vec<AgentEvent>) {
    let (tx, mut rx) = mpsc::channel(128);
    let result = agent
        .run(
            Turn {
                system: "fixture",
                prompt,
                history,
                store,
            },
            tx,
            CancellationToken::new(),
        )
        .await;
    let mut events = vec![];
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    (result, events)
}

#[tokio::test]
async fn context_limit_forces_one_compaction_and_retries_exactly_once() {
    let completion = Arc::new(TypedProvider::new(vec![
        Outcome::ContextLimit,
        answer("recovered answer", 7, 2),
    ]));
    let summaries = Arc::new(summary_provider(
        "Historical constraint: never delete user files.",
        40,
        20,
    ));
    let manager = Arc::new(ContextManager::new(summaries.clone()));
    let agent = agent(completion.clone(), manager);
    let mut history = old_history();
    let mut store = Memory::seeded(&history);

    let (result, events) = run(&agent, &mut history, &mut store, "current task").await;
    assert_eq!(result.unwrap(), "recovered answer");

    // One forced summary and one completion retry. The first completion failed
    // before it produced output and sends the unchanged history.
    assert_eq!(summaries.requests().len(), 1);
    assert_eq!(completion.requests().len(), 2);
    assert_eq!(completion.remaining(), 0);
    let first = &completion.requests()[0];
    let retry = &completion.requests()[1];
    assert_eq!(
        first.messages,
        old_history()
            .into_iter()
            .chain([Message::user("current task")])
            .collect::<Vec<_>>()
    );
    assert_eq!(retry.messages.len(), 4);
    assert_eq!(retry.messages[1], old_history()[0]);
    assert_eq!(retry.messages[0].role, "assistant");
    assert!(retry.messages[0].text.contains("Historical constraint"));
    assert_eq!(retry.messages[2].text, "current task");
    assert_eq!(retry.messages[3].text, "Continue the interrupted work");
    assert_eq!(retry.max_output_tokens, 4_000);

    // The checkpoint covers exactly the older interaction and is durable before
    // the retry.
    let checkpoints = store
        .records()
        .iter()
        .filter(|record| record["type"] == "context_checkpoint")
        .collect::<Vec<_>>();
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0]["through"], 1);
    assert_eq!(checkpoints[0]["active_from"], 4);
    assert!(
        checkpoints[0]["summary"]
            .as_str()
            .unwrap()
            .contains("Historical constraint")
    );
    let checkpoint_index = store
        .records()
        .iter()
        .position(|record| record["type"] == "context_checkpoint")
        .unwrap();
    let continuation_index = store
        .records()
        .iter()
        .position(|record| {
            record["type"] == "continuation" && record["text"] == "Continue the interrupted work"
        })
        .expect("the recovery continuation is persisted");
    assert!(continuation_index > checkpoint_index);

    // The continuation is durable context, not a prompt: it opens no page, the
    // turn's terminal timing stays attached to the page that started it, and
    // every display read validates.
    let prompt_id = store
        .records()
        .iter()
        .position(|record| {
            record["type"] == "message"
                && record["message"]["role"] == "user"
                && record["message"]["text"] == "current task"
        })
        .map(|index| index as u64 + 1)
        .expect("the prompt is saved once");
    assert_eq!(
        spore_harness::pages::index(store.records())
            .last()
            .unwrap()
            .prompt_id,
        prompt_id
    );
    assert!(
        spore_harness::pages::elapsed_ms(store.records(), prompt_id)
            .unwrap()
            .is_some()
    );
    assert!(spore_harness::pages::validate_metadata(store.records()).is_ok());

    // Summary usage is recorded as auxiliary compaction usage and emitted.
    let usage = store
        .records()
        .iter()
        .filter(|record| record["type"] == "usage" && record["source"] == "compaction")
        .collect::<Vec<_>>();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0]["usage"]["input_tokens"], 40);
    assert_eq!(usage[0]["usage"]["output_tokens"], 20);
    assert!(
        events.iter().any(|event| matches!(
            event,
            AgentEvent::Usage(usage) if usage.input_tokens == 40 && usage.output_tokens == 20
        )),
        "{events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::ContextCommitted { .. }))
            .count(),
        1
    );
    let context_update = events
        .iter()
        .position(|event| matches!(event, AgentEvent::ContextSize { .. }))
        .expect("committed recovery publishes the compacted size");
    let commit = events
        .iter()
        .position(|event| matches!(event, AgentEvent::ContextCommitted { .. }))
        .unwrap();
    assert!(context_update > commit);
    let estimated = store.records()[checkpoint_index]["context_tokens"]
        .as_u64()
        .unwrap();
    assert!(estimated > 0);
    assert!(
        matches!(events[context_update], AgentEvent::ContextSize { tokens } if tokens == estimated)
    );
    for notice in [
        "Model context limit reached; compacting older conversation.",
        "Context compacted; continuing the interrupted work.",
    ] {
        assert!(
            events.iter().any(|event| matches!(
                event,
                AgentEvent::Notice { message } if message == notice
            )),
            "{events:?}"
        );
    }
    // The recovery continuation is not a page switch.
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::PromptSaved { .. }))
            .count(),
        1
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::Finished { text, status, .. } if text == "recovered answer" && status == "completed"
    )));

    // Durable history now contains the summary, the complete current
    // interaction, the recovery continuation, and the retried answer.
    assert_eq!(history.len(), 5);
    assert!(history[0].text.contains("Historical constraint"));
    assert_eq!(history[1], old_history()[0]);
    assert_eq!(history[2].text, "current task");
    assert_eq!(history[3].text, "Continue the interrupted work");
    assert_eq!(history[4].text, "recovered answer");
}

#[tokio::test]
async fn a_second_context_limit_is_terminal_without_a_third_call() {
    let completion = Arc::new(TypedProvider::new(vec![
        Outcome::ContextLimit,
        Outcome::ContextLimit,
        answer("must not be requested", 0, 0),
    ]));
    let summaries = Arc::new(summary_provider("historical summary", 40, 20));
    let manager = Arc::new(ContextManager::new(summaries.clone()));
    let agent = agent(completion.clone(), manager);
    let mut history = old_history();
    let mut store = Memory::seeded(&history);

    let (result, events) = run(&agent, &mut history, &mut store, "current task").await;
    let error = result.unwrap_err();
    assert!(matches!(error, AgentError::ContextLimit), "{error:?}");
    assert_eq!(
        error.to_string(),
        "model context limit exceeded after one compaction retry"
    );
    // Exactly one recovery followed by one completion retry. The third scripted
    // answer proves that no further call occurred.
    assert_eq!(completion.requests().len(), 2);
    assert_eq!(completion.remaining(), 1);
    assert_eq!(summaries.requests().len(), 1);
    let retry = &completion.requests()[1];
    assert_eq!(retry.messages.len(), 4);
    assert_eq!(retry.messages[1], old_history()[0]);
    assert_eq!(
        retry.messages.last().unwrap().text,
        "Continue the interrupted work"
    );
    assert_eq!(
        store
            .records()
            .iter()
            .filter(|record| record["type"] == "context_checkpoint")
            .count(),
        1
    );
    assert_eq!(
        store
            .records()
            .iter()
            .filter(|record| record["type"] == "usage" && record["source"] == "compaction")
            .count(),
        1
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::Finished { text, status, .. }
            if status == "failed" && text == "model context limit exceeded after one compaction retry"
    )));
}

#[tokio::test]
async fn context_retry_caps_the_output_reservation() {
    struct Recovery;
    #[async_trait]
    impl spore_agent::ContextPass for Recovery {
        async fn apply(
            &self,
            request: Request,
            _cancel: CancellationToken,
        ) -> Result<Request, ModelError> {
            Ok(request)
        }
        async fn recover(
            &self,
            request: Request,
            _cancel: CancellationToken,
        ) -> (Result<Option<Request>, ModelError>, Vec<Usage>) {
            let split = request
                .messages
                .iter()
                .rposition(|message| message.role == "user")
                .unwrap_or(0);
            if !request.messages[..split]
                .iter()
                .any(|message| message.role == "user")
            {
                return (Ok(None), vec![]);
            }
            let mut summary = Message::user("Recovered summary.");
            summary.role = "assistant".into();
            let messages = std::iter::once(summary)
                .chain(request.messages[split..].iter().cloned())
                .collect();
            (
                Ok(Some(Request {
                    messages,
                    ..request
                })),
                vec![],
            )
        }
    }

    for (model, expected) in [
        (
            ModelInfo {
                context_tokens: 32_768,
                output_tokens: 4_096,
                ..Default::default()
            },
            4_096,
        ),
        (
            ModelInfo {
                context_tokens: 1_048_576,
                output_tokens: 384_000,
                ..Default::default()
            },
            32_768,
        ),
    ] {
        let completion = Arc::new(TypedProvider::with_model(
            vec![Outcome::ContextLimit, answer("capped retry answer", 1, 1)],
            model.clone(),
        ));
        let agent = Agent::new(
            completion.clone(),
            vec![],
            Arc::new(FakeEnvironment::default()),
            ToolPolicy::new(Mode::Act, Vec::<String>::new()),
        )
        .unwrap()
        .with_context(Arc::new(Recovery));
        let mut history = old_history();
        let mut store = Memory::seeded(&history);

        let (result, _events) = run(&agent, &mut history, &mut store, "current task").await;
        assert_eq!(result.unwrap(), "capped retry answer");
        let requests = completion.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].max_output_tokens, model.output_tokens);
        assert_eq!(requests[1].max_output_tokens, expected);
        assert_eq!(
            requests[1].messages.last().unwrap().text,
            "Continue the interrupted work"
        );
    }
}

#[tokio::test]
async fn an_exhausted_retry_that_wraps_a_context_limit_still_recovers() {
    let completion = Arc::new(TypedProvider::new(vec![
        Outcome::RetryExhaustedLimit,
        answer("wrapped recovery answer", 3, 1),
    ]));
    let summaries = Arc::new(summary_provider("wrapped-history summary", 11, 5));
    let manager = Arc::new(ContextManager::new(summaries.clone()));
    let agent = agent(completion.clone(), manager);
    let mut history = old_history();
    let mut store = Memory::seeded(&history);

    let (result, events) = run(&agent, &mut history, &mut store, "current task").await;
    assert_eq!(result.unwrap(), "wrapped recovery answer");
    assert_eq!(completion.requests().len(), 2);
    assert_eq!(summaries.requests().len(), 1);
    assert_eq!(
        store
            .records()
            .iter()
            .filter(|record| record["type"] == "context_checkpoint")
            .count(),
        1
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::Finished { text, status, .. }
            if text == "wrapped recovery answer" && status == "completed"
    )));
}

#[tokio::test]
async fn no_older_interaction_is_a_clear_terminal_recovery_error() {
    let completion = Arc::new(TypedProvider::new(vec![Outcome::ContextLimit]));
    let summaries = Arc::new(summary_provider("unused summary", 1, 1));
    let manager = Arc::new(ContextManager::new(summaries.clone()));
    let agent = agent(completion.clone(), manager);
    let mut history = vec![];
    let mut store = Memory::default();

    let (result, events) = run(&agent, &mut history, &mut store, "only task").await;
    let error = result.unwrap_err();
    assert!(
        matches!(
            error,
            AgentError::ContextRecovery {
                reason: "no older interaction remains to compact"
            }
        ),
        "{error:?}"
    );
    assert_eq!(completion.requests().len(), 1);
    assert!(summaries.requests().is_empty());
    assert!(
        !store
            .records()
            .iter()
            .any(|record| record["type"] == "context_checkpoint")
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::Finished { text, status, .. }
            if status == "failed" && text.contains("no older interaction remains to compact")
    )));
}

#[tokio::test]
async fn a_long_summary_is_accepted() {
    let summary = "Historical constraint. ".repeat(450);
    assert!(summary.chars().count() > 9_000);
    let completion = Arc::new(TypedProvider::new(vec![
        Outcome::ContextLimit,
        answer("recovered", 7, 2),
    ]));
    let summaries = Arc::new(summary_provider(&summary, 40, 20));
    let manager = Arc::new(ContextManager::new(summaries.clone()));
    let agent = agent(completion.clone(), manager);
    let mut history = old_history();
    let mut store = Memory::seeded(&history);

    let (result, _events) = run(&agent, &mut history, &mut store, "current task").await;
    assert_eq!(result.unwrap(), "recovered");
    assert_eq!(summaries.requests().len(), 1);
    let requests = completion.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].messages[0].text.contains(&summary));
    assert_eq!(
        requests[1].messages.last().unwrap().text,
        "Continue the interrupted work"
    );
}

#[tokio::test]
async fn a_summary_that_stays_truncated_is_terminal() {
    // The reasoning attempt and its reasoning-free retry are both cut off, so
    // the summary is still terminal.
    let truncated = || {
        let reply = || Reply {
            text: "partial".into(),
            stop_reason: "length".into(),
            truncated: true,
            ..Default::default()
        };
        ScriptedProvider::new(vec![
            Step {
                reply: reply(),
                ..Default::default()
            },
            Step {
                reply: reply(),
                ..Default::default()
            },
        ])
    };
    let completion = Arc::new(TypedProvider::new(vec![
        Outcome::ContextLimit,
        answer("must not be requested", 0, 0),
    ]));
    let summaries = Arc::new(truncated());
    let manager = Arc::new(ContextManager::new(summaries.clone()));
    let agent = agent(completion.clone(), manager);
    let mut history = old_history();
    let mut store = Memory::seeded(&history);

    let (result, events) = run(&agent, &mut history, &mut store, "current task").await;
    let error = result.unwrap_err();
    assert!(
        matches!(
            error,
            AgentError::ContextRecovery {
                reason: "forced summary could not be produced"
            }
        ),
        "{error:?}"
    );
    assert_eq!(completion.requests().len(), 1);
    assert_eq!(completion.remaining(), 1);
    assert_eq!(
        summaries.requests().len(),
        2,
        "one reasoning attempt and one retry"
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::Finished { text, status, .. }
            if status == "failed" && text.contains("forced summary could not be produced")
    )));

    // The validator itself keeps the reason available to direct callers.
    let summaries = Arc::new(truncated());
    let manager = ContextManager::new(summaries);
    let request = Request {
        system: "fixture".into(),
        messages: old_history()
            .into_iter()
            .chain([Message::user("current task")])
            .collect(),
        tools: vec![],
        max_output_tokens: ModelInfo::default().output_tokens,
    };
    let (result, _usage) = manager.recover(request, CancellationToken::new()).await;
    let error = result.unwrap_err().to_string();
    assert_eq!(
        error,
        "invalid model request: invalid summary response: generation hit the model output limit"
    );
}

#[tokio::test]
async fn an_empty_summary_is_retried_but_completion_is_not() {
    let completion = Arc::new(TypedProvider::new(vec![
        Outcome::ContextLimit,
        answer("must not be requested", 0, 0),
    ]));
    // Both the reasoning attempt and its reasoning-free retry stay empty, so
    // the summary is still terminal. The completion is never retried.
    let empty = Step {
        reply: Reply {
            text: "   ".into(),
            usage: Usage {
                input_tokens: 9,
                output_tokens: 4,
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let summaries = Arc::new(ScriptedProvider::new(vec![empty.clone(), empty]));
    let manager = Arc::new(ContextManager::new(summaries.clone()));
    let agent = agent(completion.clone(), manager);
    let mut history = old_history();
    let mut store = Memory::seeded(&history);

    let (result, events) = run(&agent, &mut history, &mut store, "current task").await;
    let error = result.unwrap_err();
    assert!(
        matches!(
            error,
            AgentError::ContextRecovery {
                reason: "forced summary could not be produced"
            }
        ),
        "{error:?}"
    );
    assert_eq!(completion.requests().len(), 1);
    assert_eq!(completion.remaining(), 1);
    assert_eq!(
        summaries.requests().len(),
        2,
        "one reasoning attempt and one retry"
    );
    // Every rejected summary was billed, so both usages remain visible.
    assert_eq!(
        store
            .records()
            .iter()
            .filter(|record| record["type"] == "usage" && record["source"] == "compaction")
            .count(),
        2
    );
    assert!(
        !store
            .records()
            .iter()
            .any(|record| record["type"] == "context_checkpoint")
    );
    assert!(
        history
            .iter()
            .any(|message| message.text.contains("Never delete"))
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::Finished { text, status, .. }
            if status == "failed" && text.contains("forced summary could not be produced")
    )));
}

#[tokio::test]
async fn an_oversized_recovered_request_is_sent_and_the_provider_decides() {
    // A real manager validates summary responses before this point. This fake
    // bypasses validation to exercise the engine contract for any ContextPass
    // that returns a valid but still oversized transition.
    struct OverBudgetRecovery;
    #[async_trait]
    impl spore_agent::ContextPass for OverBudgetRecovery {
        async fn apply(
            &self,
            request: Request,
            _cancel: CancellationToken,
        ) -> Result<Request, ModelError> {
            Ok(request)
        }
        async fn recover(
            &self,
            request: Request,
            _cancel: CancellationToken,
        ) -> (Result<Option<Request>, ModelError>, Vec<Usage>) {
            let split = request
                .messages
                .iter()
                .rposition(|message| message.role == "user")
                .unwrap_or(0);
            if !request.messages[..split]
                .iter()
                .any(|message| message.role == "user")
            {
                return (Ok(None), vec![]);
            }
            let mut summary = Message::user(format!("Historical summary: {}", "s".repeat(140_000)));
            summary.role = "assistant".into();
            let messages = std::iter::once(summary)
                .chain(request.messages[split..].iter().cloned())
                .collect();
            (
                Ok(Some(Request {
                    messages,
                    ..request
                })),
                vec![],
            )
        }
    }

    let completion = Arc::new(TypedProvider::new(vec![
        Outcome::ContextLimit,
        answer("recovered oversized answer", 0, 0),
    ]));
    let agent = Agent::new(
        completion.clone(),
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, Vec::<String>::new()),
    )
    .unwrap()
    .with_context(Arc::new(OverBudgetRecovery));
    let mut history = old_history();
    let mut store = Memory::seeded(&history);
    // The initial request fits. The oversized recovered summary pushes the
    // retry view over the model context, which is now the provider's decision.
    let prompt = "x".repeat(25_000);

    let (result, events) = run(&agent, &mut history, &mut store, &prompt).await;
    assert_eq!(result.unwrap(), "recovered oversized answer");
    assert_eq!(completion.requests().len(), 2);
    assert_eq!(completion.remaining(), 0);
    let retry = &completion.requests()[1];
    assert_eq!(retry.messages.len(), 3);
    assert!(retry.messages[0].text.contains("Historical summary"));
    assert_eq!(retry.messages[1].text, prompt);
    assert_eq!(retry.messages[2].text, "Continue the interrupted work");
    assert!(
        retry.estimated_tokens() + retry.max_output_tokens > ModelInfo::default().context_tokens
    );
    // The checkpoint is durable before the oversized request is sent.
    assert_eq!(
        store
            .records()
            .iter()
            .filter(|record| record["type"] == "context_checkpoint")
            .count(),
        1
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::Finished { text, status, .. }
            if status == "completed" && text == "recovered oversized answer"
    )));
}

#[tokio::test]
async fn pruning_relieved_pressure_skips_compaction_end_to_end() {
    let mut call = Message::user("old assistant");
    call.role = "assistant".into();
    call.tool_calls.push(ToolCall {
        id: "old-call".into(),
        name: "read".into(),
        arguments: json!({"path":"old"}),
    });
    let history = [
        vec![
            Message::user("old task"),
            call,
            Message::tool("old-call", "x".repeat(80_000), false),
            Message::user("previous task"),
        ],
        (0..8)
            .map(|index| Message::user(format!("filler {index}")))
            .collect(),
    ]
    .concat();
    // Before pruning this is above the 15,616 token trigger. Once the old result
    // is reduced against the historical-result budget it is below it.
    let request = Request {
        system: "fixture".into(),
        messages: history
            .iter()
            .cloned()
            .chain([Message::user("current task")])
            .collect(),
        tools: vec![],
        max_output_tokens: 4096,
    };
    assert!(
        request.estimated_tokens() + request.max_output_tokens
            > spore_harness::context::compaction_threshold(32_000, 16_384)
    );

    let completion = Arc::new(ScriptedProvider::new(vec![Step {
        reply: Reply {
            text: "answer".into(),
            ..Default::default()
        },
        ..Default::default()
    }]));
    // Any summary request would exhaust this provider and fail the run.
    let summaries = Arc::new(ScriptedProvider::new(vec![]));
    let manager = Arc::new(ContextManager::new(summaries.clone()));
    let agent = agent(completion.clone(), manager);
    let mut history = history;
    let mut store = Memory::seeded(&history);

    let (result, events) = run(&agent, &mut history, &mut store, "current task").await;
    assert_eq!(result.unwrap(), "answer");
    assert!(summaries.requests().is_empty());
    assert_eq!(completion.requests().len(), 1);
    let sent = &completion.requests()[0];
    assert_eq!(sent.messages[2].role, "tool");
    assert!(
        sent.messages[2]
            .text
            .starts_with("[pruned: old \"read\" result")
    );
    assert!(sent.messages[2].text.chars().count() < 1_000);
    assert!(
        !store
            .records()
            .iter()
            .any(|record| record["type"] == "context_checkpoint")
    );
    assert!(
        !store
            .records()
            .iter()
            .any(|record| record["type"] == "usage" && record["source"] == "compaction")
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::Finished { text, status, .. } if text == "answer" && status == "completed"
    )));
}

#[tokio::test]
async fn an_interaction_that_starts_over_the_limit_compacts_while_it_runs() {
    let prompt = "p".repeat(80_000);
    let completion = Arc::new(TypedProvider::with_model(
        vec![answer("started under the limit", 5, 1)],
        ModelInfo {
            context_tokens: 32_000,
            output_tokens: 4_096,
            ..Default::default()
        },
    ));
    let summaries = Arc::new(summary_provider(
        "Historical constraint: never delete user files.",
        40,
        20,
    ));
    let manager = Arc::new(ContextManager::new(summaries.clone()));
    let agent = agent(completion.clone(), manager);
    let mut history = old_history();
    let mut store = Memory::seeded(&history);

    let (result, events) = run(&agent, &mut history, &mut store, &prompt).await;
    assert_eq!(result.unwrap(), "started under the limit");

    // The iteration starts with the live history while the summary runs in
    // parallel. It commits the compacted older prefix plus the full current
    // interaction when the turn finishes.
    assert_eq!(completion.requests().len(), 1);
    let sent = &completion.requests()[0];
    assert_eq!(sent.messages.len(), 4);
    assert_eq!(sent.messages[0], old_history()[0]);
    assert!(
        sent.messages
            .iter()
            .any(|message| message.text == "old output")
    );
    assert_eq!(sent.messages.last().unwrap().text, prompt);
    assert_eq!(summaries.requests().len(), 1);
    assert!(
        !summaries.requests()[0]
            .messages
            .iter()
            .any(|message| message.text == prompt),
        "the background summary covers only the older interaction"
    );
    assert_eq!(
        store
            .records()
            .iter()
            .filter(|record| record["type"] == "context_checkpoint")
            .count(),
        1,
        "the finished interaction fits, so the boundary pass adds nothing"
    );
    assert_eq!(history.len(), 4);
    assert_eq!(history[0].role, "assistant");
    assert!(history[0].text.contains("never delete user files"));
    assert_eq!(history[1], old_history()[0]);
    assert_eq!(history[2].text, prompt);
    assert_eq!(history[3].text, "started under the limit");
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::Finished { status, .. } if status == "completed"
    )));
}

#[tokio::test]
async fn a_finished_interaction_compacts_before_the_turn_reports_completion() {
    // The prompt alone stays under the 15,616 token trigger; the finished
    // interaction does not, so only the boundary pass can compact it. The byte
    // estimate is the fallback here, because the scripted reply reports no usage.
    let prompt = "p".repeat(36_000);
    let produced = "a".repeat(30_000);
    let completion = Arc::new(TypedProvider::with_model(
        vec![Outcome::Reply(Reply {
            text: produced.clone(),
            ..Default::default()
        })],
        ModelInfo {
            context_tokens: 32_000,
            output_tokens: 4_096,
            ..Default::default()
        },
    ));
    let summaries = Arc::new(summary_provider(
        "Historical constraint: never delete user files.",
        40,
        20,
    ));
    let manager = Arc::new(ContextManager::new(summaries.clone()));
    let agent = agent(completion.clone(), manager);
    let mut history = old_history();
    let mut store = Memory::seeded(&history);

    let (result, events) = run(&agent, &mut history, &mut store, &prompt).await;
    assert_eq!(result.unwrap(), produced);

    // The completion still saw the older interaction, so nothing compacted at the
    // start of the interaction and exactly one summary runs at the end of it.
    assert_eq!(completion.requests().len(), 1);
    assert!(
        completion.requests()[0]
            .messages
            .iter()
            .any(|message| message.text == "Never delete user files.")
    );
    assert_eq!(summaries.requests().len(), 1);
    let checkpoints = store
        .records()
        .iter()
        .filter(|record| record["type"] == "context_checkpoint")
        .collect::<Vec<_>>();
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0]["through"], 1);
    assert_eq!(checkpoints[0]["active_from"], 4);
    let assistant = store
        .records()
        .iter()
        .position(|record| record["message"]["text"] == produced.as_str())
        .expect("the answer is journaled before the transition");
    let checkpoint = store
        .records()
        .iter()
        .position(|record| record["type"] == "context_checkpoint")
        .expect("the checkpoint exists");
    assert!(checkpoint > assistant);

    // History preserves the original constraint beside the summary and tail.
    assert_eq!(history.len(), 4);
    assert_eq!(history[0].role, "assistant");
    assert!(history[0].text.contains("never delete user files"));
    assert_eq!(history[1].text, "Never delete user files.");
    assert_eq!(history[2].text, prompt);
    assert_eq!(history[3].text, produced);
    assert_eq!(
        store
            .records()
            .iter()
            .filter(|record| record["type"] == "usage" && record["source"] == "compaction")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::ContextCommitted { .. }))
            .count(),
        1
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::Finished { status, .. } if status == "completed"
    )));
}

#[tokio::test]
async fn saved_evidence_references_survive_compaction_restart_and_cancellation() {
    let provider = Arc::new(TypedProvider::new(vec![answer(
        "summary with evidence",
        10,
        2,
    )]));
    let manager = ContextManager::new(provider.clone())
        .with_stale_tool_chars(Some(64))
        .with_compact_reserve_tokens(0);
    let request = history_with_stale_tools();
    let original = request.clone();
    let view = manager.model_view(request.clone()).unwrap();
    assert!(
        view.messages
            .iter()
            .any(|message| message.text.contains("evidence sha256:"))
    );
    let split = request.messages.len() - 1;

    let (result, usage) = manager
        .recover(request.clone(), CancellationToken::new())
        .await;
    let recovered = result.unwrap().unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(recovered.messages.last(), original.messages.last());
    let calls = provider.requests();
    assert_eq!(calls.len(), 1, "compaction must not execute tools");
    assert_eq!(calls[0].messages[..split], view.messages[..split]);
    assert!(
        calls[0].messages[..split]
            .iter()
            .any(|message| message.text.contains("evidence sha256:"))
    );
    assert_eq!(request.messages, original.messages);
    assert_eq!(request.system, original.system);
    assert!(request.tools.is_empty());
    assert_eq!(request.max_output_tokens, original.max_output_tokens);

    let restarted = ContextManager::new(Arc::new(TypedProvider::new(vec![])))
        .with_stale_tool_chars(Some(64))
        .with_compact_reserve_tokens(0);
    let restarted_view = restarted.model_view(request.clone()).unwrap();
    assert_eq!(restarted_view.messages, view.messages);
    assert_eq!(restarted_view.system, view.system);
    assert!(restarted_view.tools.is_empty());
    assert_eq!(restarted_view.max_output_tokens, view.max_output_tokens);

    let cancelled_provider = Arc::new(TypedProvider::new(vec![]));
    let cancelled = ContextManager::new(cancelled_provider.clone())
        .with_stale_tool_chars(Some(64))
        .with_compact_reserve_tokens(0);
    let token = CancellationToken::new();
    token.cancel();
    let (result, usage) = cancelled.prepare(request.clone(), token).await;
    assert!(matches!(result, Err(ModelError::Cancelled)));
    assert!(usage.is_empty());
    assert!(cancelled_provider.requests().is_empty());
    assert_eq!(request.messages, original.messages);
    assert_eq!(request.system, original.system);
    assert!(request.tools.is_empty());
    assert_eq!(request.max_output_tokens, original.max_output_tokens);
}
