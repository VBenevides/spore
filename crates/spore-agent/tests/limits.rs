use serde_json::Value;
use spore_agent::*;
use spore_models::scripted::*;
use spore_policy::{fake::FakeEnvironment, *};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Memory(Vec<Value>);
impl SessionStore for Memory {
    fn records(&self) -> &[Value] {
        &self.0
    }
    fn append(&mut self, v: Value) -> std::io::Result<()> {
        self.0.push(v);
        Ok(())
    }
}

#[tokio::test]
async fn provider_failure_stops_after_three_attempts_with_one_terminal_event() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        Step {
            error: Some("fixture provider error".into()),
            ..Default::default()
        };
        3
    ]));
    let agent = Agent::new(
        provider.clone(),
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, Vec::<String>::new()),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    let error = agent
        .run(
            Turn {
                system: "",
                prompt: "work",
                history: &mut vec![],
                store: &mut Memory::default(),
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("fixture provider error"));
    assert!(error.to_string().contains("3 attempts"));
    assert_eq!(provider.requests().len(), 3);
    let mut terminals = 0;
    while let Some(event) = rx.recv().await {
        if matches!(event, AgentEvent::Finished { status, .. } if status == "failed") {
            terminals += 1;
        }
    }
    assert_eq!(terminals, 1);
}

#[tokio::test]
async fn cancellation_has_one_terminal_and_no_provider_call() {
    let provider = Arc::new(ScriptedProvider::new(vec![]));
    let agent = Agent::new(
        provider.clone(),
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Ask, Vec::<String>::new()),
    )
    .unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let (tx, mut rx) = mpsc::channel(64);
    assert!(
        agent
            .run(
                Turn {
                    system: "",
                    prompt: "work",
                    history: &mut vec![],
                    store: &mut Memory::default()
                },
                tx,
                cancel
            )
            .await
            .is_err()
    );
    assert!(provider.requests().is_empty());
    let mut terminals = 0;
    while let Some(event) = rx.recv().await {
        if matches!(event, AgentEvent::Finished { status, .. } if status == "cancelled") {
            terminals += 1;
        }
    }
    assert_eq!(terminals, 1);
}
