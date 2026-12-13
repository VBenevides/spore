use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::*;
use spore_models::{scripted::*, *};
use spore_policy::{fake::FakeEnvironment, *};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Memory(Vec<Value>);
impl SessionStore for Memory {
    fn records(&self) -> &[Value] {
        &self.0
    }
    fn append(&mut self, value: Value) -> std::io::Result<()> {
        self.0.push(value);
        Ok(())
    }
}

struct FixtureProvider(ScriptedProvider);
#[async_trait]
impl Provider for FixtureProvider {
    fn model(&self) -> ModelInfo {
        ModelInfo {
            context_tokens: 2_000_000,
            output_tokens: 262_144,
            ..Default::default()
        }
    }
    async fn stream(
        &self,
        request: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        self.0.stream(request, events, cancel).await
    }
}

struct CountTool(Arc<Mutex<Vec<usize>>>);
#[async_trait]
impl Tool for CountTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "count".into(),
            description: "fixture".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn read_only(&self) -> bool {
        true
    }
    fn parallel_safe(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        arguments: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.0
            .lock()
            .unwrap()
            .push(arguments["index"].as_u64().unwrap() as usize);
        Ok("done".into())
    }
}

fn step(reply: Reply) -> Step {
    Step {
        reply: Reply {
            usage: Usage {
                input_tokens: 1,
                output_tokens: 1,
                ..Default::default()
            },
            ..reply
        },
        ..Default::default()
    }
}

async fn run(
    provider: Arc<FixtureProvider>,
    tools: Vec<Arc<dyn Tool>>,
) -> (String, Vec<Message>, Memory, Vec<AgentEvent>) {
    let agent = Agent::new(
        provider.clone(),
        tools,
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["count"]),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(32);
    let collector = tokio::spawn(async move {
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            events.push(event);
        }
        events
    });
    let mut history = Vec::new();
    let mut store = Memory::default();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        agent.run(
            Turn {
                system: "fixture",
                prompt: "work",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    provider.0.assert_finished().unwrap();
    assert!(
        provider
            .0
            .requests()
            .iter()
            .all(|request| { request.max_output_tokens == provider.model().output_tokens })
    );
    (result, history, store, collector.await.unwrap())
}

fn assert_usage(store: &Memory, events: &[AgentEvent], attempts: usize) {
    let records: Vec<_> = store
        .0
        .iter()
        .filter(|row| row["type"] == "usage")
        .collect();
    assert_eq!(records.len(), attempts);
    assert!(records.iter().all(|row| row["usage"]["output_tokens"] == 1));
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::Usage(_)))
            .count(),
        attempts
    );
}

#[tokio::test]
async fn tool_call_lists_above_sixteen_execute_once_in_order() {
    for count in [16, 17, 64] {
        let completed = Arc::new(Mutex::new(Vec::new()));
        let calls = (0..count)
            .map(|index| ToolCall {
                id: format!("call-{index}"),
                name: "count".into(),
                arguments: json!({"index":index}),
            })
            .collect();
        let provider = Arc::new(FixtureProvider(ScriptedProvider::new(vec![
            step(Reply {
                tool_calls: calls,
                ..Default::default()
            }),
            step(Reply {
                text: "finished".into(),
                ..Default::default()
            }),
        ])));
        let (text, history, store, events) =
            run(provider, vec![Arc::new(CountTool(completed.clone()))]).await;
        assert_eq!(text, "finished");
        let mut completed = completed.lock().unwrap().clone();
        completed.sort_unstable();
        assert_eq!(completed, (0..count).collect::<Vec<_>>());
        let ids: Vec<_> = history
            .iter()
            .filter(|message| message.role == "tool")
            .map(|message| message.tool_call_id.clone().unwrap())
            .collect();
        assert_eq!(
            ids,
            (0..count)
                .map(|index| format!("call-{index}"))
                .collect::<Vec<_>>()
        );
        assert_usage(&store, &events, 2);
    }
}

#[tokio::test]
async fn main_replies_above_one_mib_are_kept_with_or_without_streamed_deltas() {
    let chunk = "é".repeat(16_384);
    let expected = chunk.repeat(33);
    assert!(expected.len() > 1_048_576);
    for streamed in [false, true] {
        let mut response = step(Reply {
            text: expected.clone(),
            ..Default::default()
        });
        if streamed {
            response.deltas = vec![chunk.clone(); 33];
        }
        let provider = Arc::new(FixtureProvider(ScriptedProvider::new(vec![response])));
        let (text, history, store, events) = run(provider, vec![]).await;
        assert_eq!(text, expected);
        assert_eq!(history.last().unwrap().text, expected);
        let deltas: String = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Delta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, if streamed { expected.as_str() } else { "" });
        assert_usage(&store, &events, 1);
    }
}

#[tokio::test]
async fn continuation_accumulation_can_cross_one_mib() {
    let first = "a".repeat(600_000);
    let second = "b".repeat(600_000);
    let expected = format!("{first}{second}done");
    let provider = Arc::new(FixtureProvider(ScriptedProvider::new(vec![
        step(Reply {
            text: first,
            truncated: true,
            ..Default::default()
        }),
        step(Reply {
            text: second,
            truncated: true,
            ..Default::default()
        }),
        step(Reply {
            text: "done".into(),
            ..Default::default()
        }),
    ])));
    let (text, history, store, events) = run(provider, vec![]).await;
    assert_eq!(text, expected);
    assert_eq!(history.last().unwrap().text, expected);
    assert_usage(&store, &events, 3);
}
