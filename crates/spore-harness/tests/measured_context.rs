use serde_json::{Value, json};
use spore_agent::{Agent, SessionStore, Turn};
use spore_harness::{context::ContextManager, pages};
use spore_models::{
    Message, Reply, Usage,
    scripted::{ScriptedProvider, Step},
};
use spore_policy::{Mode, ToolPolicy, fake::FakeEnvironment};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct Store {
    records: Vec<Value>,
}
impl SessionStore for Store {
    fn records(&self) -> &[Value] {
        &self.records
    }
    fn append(&mut self, entry: Value) -> std::io::Result<()> {
        self.records.push(entry);
        Ok(())
    }
}

fn store() -> Store {
    let mut answer = Message::user("OLD_ANSWER");
    answer.role = "assistant".into();
    Store {
        records: vec![
            json!({"type":"session","page_context_version":1}),
            json!({"type":"message","message":Message::user("OLD_USER")}),
            json!({"type":"message","message":answer}),
        ],
    }
}

fn agent(provider: Arc<ScriptedProvider>) -> Agent {
    Agent::new(
        provider.clone(),
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Ask, Vec::<String>::new()),
    )
    .unwrap()
    .with_context(Arc::new(ContextManager::new(provider)))
}

fn checkpoints(store: &Store) -> usize {
    store
        .records
        .iter()
        .filter(|record| record["type"] == "context_checkpoint")
        .count()
}

async fn run(agent: &Agent, store: &mut Store, prompt: &str) -> Vec<Message> {
    let mut history = pages::restore(&store.records).unwrap();
    let (tx, _rx) = mpsc::channel(64);
    agent
        .run(
            Turn {
                system: "trusted constraints",
                prompt,
                history: &mut history,
                store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    history
}

#[tokio::test]
async fn a_measured_context_over_the_limit_compacts_at_the_interaction_boundary() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        Step {
            reply: Reply {
                text: "new answer".into(),
                usage: Usage {
                    input_tokens: 30_000,
                    output_tokens: 1_000,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        },
        Step {
            reply: Reply {
                text: "summary of older work".into(),
                ..Default::default()
            },
            ..Default::default()
        },
    ]));
    let agent = agent(provider.clone());
    let mut store = store();
    run(&agent, &mut store, "current").await;
    assert_eq!(checkpoints(&store), 1, "the measured context compacted");
    assert_eq!(
        provider.requests().len(),
        2,
        "one completion and one summary"
    );
    let summary_source = serde_json::to_string(&provider.requests()[1]).unwrap();
    assert!(
        summary_source.contains("OLD_USER"),
        "the archive source is the older interaction"
    );
    assert_eq!(pages::index(&store.records)[0].archived, Some(true));
}

#[tokio::test]
async fn a_measured_context_below_the_limit_outvotes_a_large_estimate() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        Step {
            reply: Reply {
                text: "first answer".into(),
                usage: Usage {
                    input_tokens: 1_000,
                    output_tokens: 100,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        },
        Step {
            reply: Reply {
                text: "second answer".into(),
                usage: Usage {
                    input_tokens: 1_100,
                    output_tokens: 100,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        },
    ]));
    let agent = agent(provider.clone());
    let mut store = store();
    let mut history = run(&agent, &mut store, "first").await;
    history.push(Message::user("y".repeat(70_000)));
    let (tx, _rx) = mpsc::channel(64);
    agent
        .run(
            Turn {
                system: "trusted constraints",
                prompt: "second",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        checkpoints(&store),
        0,
        "the byte estimate alone does not compact"
    );
    assert_eq!(provider.requests().len(), 2);
}
