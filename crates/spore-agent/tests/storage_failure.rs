use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::*;
use spore_models::{scripted::*, *};
use spore_policy::{fake::FakeEnvironment, *};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct Store {
    records: Vec<Value>,
    reject: &'static str,
}
impl SessionStore for Store {
    fn records(&self) -> &[Value] {
        &self.records
    }
    fn append(&mut self, value: Value) -> std::io::Result<()> {
        if value["type"] == self.reject {
            return Err(std::io::Error::other("injected storage failure"));
        }
        self.records.push(value);
        Ok(())
    }
}
struct Counter(Arc<AtomicUsize>);
#[async_trait]
impl Tool for Counter {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "counter".into(),
            description: "fixture".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn read_only(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        _: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("done".into())
    }
}
#[tokio::test]
async fn failed_journal_writes_stop_before_retrying_side_effects() {
    for (reject, expected) in [("tool_intent", 0), ("tool_outcome", 1)] {
        let count = Arc::new(AtomicUsize::new(0));
        let provider = Arc::new(ScriptedProvider::new(vec![Step {
            reply: Reply {
                tool_calls: vec![ToolCall {
                    id: "one".into(),
                    name: "counter".into(),
                    arguments: json!({}),
                }],
                ..Default::default()
            },
            ..Default::default()
        }]));
        let agent = Agent::new(
            provider.clone(),
            vec![Arc::new(Counter(count.clone()))],
            Arc::new(FakeEnvironment::default()),
            ToolPolicy::new(Mode::Act, ["counter"]),
        )
        .unwrap();
        let mut store = Store {
            records: vec![],
            reject,
        };
        let (tx, _rx) = mpsc::channel(64);
        let error = agent
            .run(
                Turn {
                    system: "test",
                    prompt: "work",
                    history: &mut vec![],
                    store: &mut store,
                },
                tx,
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, AgentError::Storage(_)));
        assert_eq!(count.load(Ordering::SeqCst), expected);
        assert_eq!(provider.requests().len(), 1);
    }
}
