//! Offline compaction policy checks for complete and mixed backend presets.
use async_trait::async_trait;
use spore_agent::{
    Agent, ContextPass, SessionStore, Turn,
    native::{Composition, Source},
};
use spore_harness::{config::Config, context::ContextManager, native};
use spore_models::{Message, ModelError, ModelEvent, ModelInfo, Provider, Reply, Request, Usage};
use spore_policy::{Mode, ToolPolicy, fake::FakeEnvironment};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct OfflineProvider(Mutex<Vec<Request>>, u64);
#[async_trait]
impl Provider for OfflineProvider {
    fn model(&self) -> ModelInfo {
        ModelInfo {
            context_tokens: 100_000,
            output_tokens: 4_096,
            ..Default::default()
        }
    }
    async fn stream(
        &self,
        request: Request,
        _: mpsc::Sender<ModelEvent>,
        _: CancellationToken,
    ) -> Result<Reply, ModelError> {
        let main = request.system == "main"
            && !request
                .messages
                .last()
                .is_some_and(|message| message.text.contains("Output only the summary."));
        self.0.lock().unwrap().push(request);
        Ok(Reply {
            text: if main {
                "done"
            } else {
                "A short offline summary."
            }
            .into(),
            usage: Usage {
                input_tokens: if main { self.1 } else { 40 },
                output_tokens: 8,
                ..Default::default()
            },
            ..Default::default()
        })
    }
}
fn manager(provider: Arc<dyn Provider>, config: &Config) -> Arc<ContextManager> {
    Arc::new(
        ContextManager::new(provider)
            .with_compact_reserve_tokens(config.compact_reserve_tokens)
            .with_compact_threshold_percent(config.compact_threshold_percent)
            .with_compact_after_tokens(config.compact_after_tokens)
            .with_compact_keep_recent_tokens(config.compact_keep_recent_tokens),
    )
}
fn history() -> Vec<Message> {
    vec![
        Message::user("old request ".repeat(200)),
        Message::assistant_text("old answer ".repeat(200)),
        Message::user("recent request"),
        Message::assistant_text("recent answer"),
    ]
}
fn request() -> Request {
    Request {
        system: "main".into(),
        messages: history().into(),
        tools: vec![],
        max_output_tokens: 128,
    }
}
#[derive(Default)]
struct Memory(Vec<serde_json::Value>);
impl SessionStore for Memory {
    fn records(&self) -> &[serde_json::Value] {
        &self.0
    }
    fn append(&mut self, record: serde_json::Value) -> std::io::Result<()> {
        self.0.push(record);
        Ok(())
    }
}

#[tokio::test]
async fn slim_context_uses_absolute_percent_reserve_and_measured_usage() {
    for (after, percent, reserve, threshold) in [
        (512, 80, 16_384, 512),
        (0, 10, 16_384, 10_000),
        (0, 80, 99_000, 1_000),
    ] {
        let provider = Arc::new(OfflineProvider(Mutex::new(vec![]), 40));
        let config = Config {
            compact_after_tokens: after,
            compact_threshold_percent: percent,
            compact_reserve_tokens: reserve,
            compact_keep_recent_tokens: 64,
            agent_backend: Composition {
                context: Some(Source::Pi),
                ..Default::default()
            },
            ..Default::default()
        };
        let regular = manager(provider.clone(), &config);
        assert_eq!(regular.compaction_limit(), threshold);
        let slim = native::context(&config, provider.clone(), regular.clone()).unwrap();
        slim.observe(&Usage {
            input_tokens: 1,
            cache_read_tokens: threshold as u64 - 3,
            output_tokens: 1,
            ..Default::default()
        });
        let (_, below) = slim.prepare(request(), CancellationToken::new()).await;
        assert!(
            below.is_empty(),
            "a measured value below the threshold must beat the estimate"
        );
        slim.observe(&Usage {
            input_tokens: 1,
            cache_read_tokens: threshold as u64 - 3,
            output_tokens: 1,
            cache_write_tokens: 1,
        });
        let (prepared, summaries) = slim.prepare(request(), CancellationToken::new()).await;
        prepared.unwrap();
        assert_eq!(
            regular.compaction_policy().unwrap().measured_context_tokens,
            None
        );
        assert!(
            !summaries.is_empty(),
            "threshold {threshold} must trigger at equality"
        );
        assert!(
            slim.model_view(request()).unwrap().messages[0]
                .text
                .contains("offline summary")
        );
    }
}

#[tokio::test]
async fn slim_context_reads_live_policy_changes_from_the_regular_manager() {
    let provider = Arc::new(OfflineProvider(Mutex::new(vec![]), 40));
    let config = Config {
        compact_after_tokens: 80_000,
        compact_keep_recent_tokens: 64,
        agent_backend: Composition {
            context: Some(Source::Pi),
            ..Default::default()
        },
        ..Default::default()
    };
    let regular = manager(provider.clone(), &config);
    let slim = native::context(&config, provider.clone(), regular.clone()).unwrap();
    regular.update_compaction(16_384, 80, 512, 64);
    slim.observe(&Usage {
        input_tokens: 512,
        ..Default::default()
    });
    let (prepared, summaries) = slim.prepare(request(), CancellationToken::new()).await;
    prepared.unwrap();
    assert!(
        !summaries.is_empty(),
        "the existing slim wrapper must see the runtime update"
    );
}

#[tokio::test]
async fn every_loop_and_context_combination_uses_the_host_threshold() {
    for loop_source in [Source::Spore, Source::Pi] {
        for context_source in [Source::Spore, Source::Pi] {
            let provider = Arc::new(OfflineProvider(Mutex::new(vec![]), 40));
            let config = Config {
                compact_after_tokens: 512,
                compact_keep_recent_tokens: 64,
                agent_backend: Composition {
                    agent_loop: Some(loop_source),
                    context: Some(context_source),
                    ..Default::default()
                },
                ..Default::default()
            };
            let regular = manager(provider.clone(), &config);
            let pass = native::context(&config, provider.clone(), regular).unwrap();
            pass.observe(&Usage {
                input_tokens: 512,
                ..Default::default()
            });
            let agent = Agent::new(
                provider.clone(),
                vec![],
                Arc::new(FakeEnvironment::default()),
                ToolPolicy::new(Mode::Act, std::iter::empty::<&str>()),
            )
            .unwrap()
            .with_context(pass)
            .with_native_composition(config.agent_backend);
            let (tx, mut rx) = mpsc::channel(256);
            let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
            let mut history = history();
            let mut store = Memory::default();
            let result = agent
                .run(
                    Turn {
                        system: "main",
                        prompt: "next request",
                        history: &mut history,
                        store: &mut store,
                    },
                    tx,
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            drain.await.unwrap();
            assert_eq!(result, "done");
            let calls = provider.0.lock().unwrap();
            assert!(
                calls.len() >= 2,
                "{loop_source:?}/{context_source:?}: no summary request"
            );
            let is_summary = |call: &Request| {
                call.system != "main"
                    || call
                        .messages
                        .last()
                        .is_some_and(|message| message.text.contains("Output only the summary."))
            };
            assert!(
                calls.iter().any(|call| !is_summary(call)),
                "{loop_source:?}/{context_source:?}: no main request"
            );
            assert!(
                calls.iter().any(is_summary),
                "{loop_source:?}/{context_source:?}: no summary request"
            );
        }
    }
}

#[tokio::test]
async fn both_presets_compact_after_a_final_reply_crosses_the_threshold() {
    for loop_source in [Source::Spore, Source::Pi] {
        for context_source in [Source::Spore, Source::Pi] {
            let provider = Arc::new(OfflineProvider(Mutex::new(vec![]), 512));
            let config = Config {
                compact_after_tokens: 512,
                compact_keep_recent_tokens: 64,
                agent_backend: Composition {
                    agent_loop: Some(loop_source),
                    context: Some(context_source),
                    ..Default::default()
                },
                ..Default::default()
            };
            let regular = manager(provider.clone(), &config);
            let pass = native::context(&config, provider.clone(), regular).unwrap();
            pass.observe(&Usage {
                input_tokens: 1,
                ..Default::default()
            });
            let agent = Agent::new(
                provider.clone(),
                vec![],
                Arc::new(FakeEnvironment::default()),
                ToolPolicy::new(Mode::Act, std::iter::empty::<&str>()),
            )
            .unwrap()
            .with_context(pass.clone())
            .with_native_composition(config.agent_backend);
            let (tx, mut rx) = mpsc::channel(256);
            let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
            let mut history = history();
            let mut store = Memory::default();
            let result = agent
                .run(
                    Turn {
                        system: "main",
                        prompt: "next request",
                        history: &mut history,
                        store: &mut store,
                    },
                    tx,
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            drain.await.unwrap();
            assert_eq!(result, "done");
            let calls = provider.0.lock().unwrap();
            assert!(
                calls.len() >= 2,
                "{loop_source:?}/{context_source:?}: no final compaction"
            );
            assert_eq!(calls[0].system, "main");
            assert_eq!(calls[0].messages.last().unwrap().text, "next request");
            assert_eq!(
                pass.compaction_policy().unwrap().measured_context_tokens,
                None
            );
            assert!(
                store
                    .0
                    .iter()
                    .any(|record| record["source"] == "compaction")
            );
        }
    }
}
