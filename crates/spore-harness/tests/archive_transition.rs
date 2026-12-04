use serde_json::{Value, json};
use spore_agent::{Agent, AgentEvent, SessionStore, Turn};
use spore_harness::{context::ContextManager, pages};
use spore_models::{
    Message, Reply, ToolCall,
    scripted::{ScriptedProvider, Step},
};
use spore_policy::{Mode, ToolPolicy, fake::FakeEnvironment};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
struct Store {
    records: Vec<Value>,
    fail: bool,
}
impl SessionStore for Store {
    fn records(&self) -> &[Value] {
        &self.records
    }
    fn append(&mut self, entry: Value) -> std::io::Result<()> {
        if self.fail && entry["type"] == "context_checkpoint" {
            return Err(std::io::Error::other("injected checkpoint failure"));
        }
        self.records.push(entry);
        Ok(())
    }
}
fn store(fail: bool) -> Store {
    let mut assistant = Message::user("OLD_ASSISTANT");
    assistant.role = "assistant".into();
    assistant.tool_calls.push(ToolCall {
        id: "old-call".into(),
        name: "read".into(),
        arguments: json!({"path":"old"}),
    });
    Store {
        records: vec![
            json!({"type":"session","page_context_version":1}),
            json!({"type":"message","message":Message::user("OLD_USER required constraint: safe paths")}),
            json!({"type":"message","message":assistant}),
            json!({"type":"tool_outcome","id":"old-call","message":Message::tool("old-call","OLD_TOOL",false)}),
        ],
        fail,
    }
}
#[tokio::test]
async fn transition_is_durable_before_generation_and_is_not_repeated_on_resume() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        Step {
            reply: Reply {
                text: "Required constraint: safe paths; prior work complete.".into(),
                ..Default::default()
            },
            ..Default::default()
        },
        Step {
            reply: Reply {
                text: "new answer".into(),
                ..Default::default()
            },
            ..Default::default()
        },
        Step {
            reply: Reply {
                text: "future answer".into(),
                ..Default::default()
            },
            ..Default::default()
        },
    ]));
    let manager = Arc::new(ContextManager::new(provider.clone()));
    manager.compact_next();
    let agent = Agent::new(
        provider.clone(),
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Ask, Vec::<String>::new()),
    )
    .unwrap()
    .with_context(manager);
    let mut store = store(false);
    let original = store.records.clone();
    let mut history = pages::restore(&store.records).unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    agent
        .run(
            Turn {
                system: "trusted constraints",
                prompt: "current",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(&store.records[..original.len()], original.as_slice());
    assert_eq!(pages::index(&store.records)[0].archived, Some(true));
    let generated = serde_json::to_string(&provider.requests()[1]).unwrap();
    assert!(
        generated.contains("OLD_USER"),
        "original user instructions stay literal"
    );
    for old in ["OLD_ASSISTANT", "OLD_TOOL"] {
        assert!(!generated.contains(old));
    }
    assert!(generated.contains("safe paths"));
    assert!(generated.contains("trusted constraints"));
    assert_eq!(pages::restore(&store.records).unwrap(), history);
    assert!(
        std::iter::from_fn(|| rx.try_recv().ok())
            .any(|e| matches!(e, AgentEvent::ContextCommitted { .. }))
    );
    let resumed = Arc::new(ContextManager::new(provider.clone()));
    let agent = Agent::new(
        provider.clone(),
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Ask, Vec::<String>::new()),
    )
    .unwrap()
    .with_context(resumed);
    let mut history = pages::restore(&store.records).unwrap();
    let (tx, _rx) = mpsc::channel(64);
    agent
        .run(
            Turn {
                system: "trusted constraints",
                prompt: "future",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .records
            .iter()
            .filter(|r| r["type"] == "context_checkpoint")
            .count(),
        1
    );
    let future = serde_json::to_string(&provider.requests()[2]).unwrap();
    assert!(future.contains("OLD_USER"));
    assert!(!future.contains("OLD_ASSISTANT"));
    assert!(!future.contains("OLD_TOOL"));
}
#[tokio::test]
async fn failed_summary_or_checkpoint_never_confirms_archive_or_runs_the_model() {
    for fail in [false, true] {
        let provider = Arc::new(ScriptedProvider::new(vec![Step {
            error: (!fail).then(|| "summary unavailable".into()),
            reply: Reply {
                text: "required constraints retained".into(),
                ..Default::default()
            },
            ..Default::default()
        }]));
        let manager = Arc::new(ContextManager::new(provider.clone()));
        manager.compact_next();
        let agent = Agent::new(
            provider.clone(),
            vec![],
            Arc::new(FakeEnvironment::default()),
            ToolPolicy::new(Mode::Ask, Vec::<String>::new()),
        )
        .unwrap()
        .with_context(manager);
        let mut store = store(fail);
        let mut history = pages::restore(&store.records).unwrap();
        let (tx, mut rx) = mpsc::channel(64);
        assert!(
            agent
                .run(
                    Turn {
                        system: "trusted",
                        prompt: "current",
                        history: &mut history,
                        store: &mut store
                    },
                    tx,
                    CancellationToken::new()
                )
                .await
                .is_err()
        );
        assert_eq!(pages::index(&store.records)[0].archived, Some(false));
        assert_eq!(provider.requests().len(), 1);
        assert!(
            !std::iter::from_fn(|| rx.try_recv().ok())
                .any(|e| matches!(e, AgentEvent::ContextCommitted { .. }))
        );
        assert!(history.iter().any(|m| m.text.contains("OLD_USER")));
    }
}
