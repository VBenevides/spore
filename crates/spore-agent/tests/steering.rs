use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::steering::Input;
use spore_agent::*;
use spore_models::{scripted::*, *};
use spore_policy::{fake::FakeEnvironment, *};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Memory {
    records: Vec<Value>,
    fail_steering: bool,
}
impl SessionStore for Memory {
    fn records(&self) -> &[Value] {
        &self.records
    }
    fn append(&mut self, value: Value) -> std::io::Result<()> {
        if self.fail_steering && value["type"] == "steering" {
            return Err(std::io::Error::other("fixture steering sync failure"));
        }
        self.records.push(value);
        Ok(())
    }
}
struct Mutation(Arc<AtomicUsize>);
#[async_trait]
impl Tool for Mutation {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "mutate".into(),
            description: "fixture".into(),
            parameters: json!({}),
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
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("changed once".into())
    }
}
fn final_step(text: &str) -> Step {
    Step {
        reply: Reply {
            text: text.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[tokio::test]
async fn steering_waits_for_tool_outcomes_and_is_persisted_once() {
    let count = Arc::new(AtomicUsize::new(0));
    let mut first = final_step("working");
    first.reply.tool_calls.push(ToolCall {
        id: "mutation".into(),
        name: "mutate".into(),
        arguments: json!({}),
    });
    let provider = Arc::new(ScriptedProvider::new(vec![first, final_step("final")]));
    let agent = Agent::new(
        provider.clone(),
        vec![Arc::new(Mutation(count.clone()))],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["mutate"]),
    )
    .unwrap();
    let steering = agent.steering();
    steering.begin("turn").unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    let mut history = vec![];
    let mut store = Memory::default();
    let control = async {
        let mut applied = 0;
        while let Some(event) = rx.recv().await {
            match event {
                AgentEvent::ToolStarted { .. } => {
                    assert!(
                        !steering
                            .queue(
                                "turn",
                                Input {
                                    id: "one".into(),
                                    text: "Preserve the public interface".into()
                                }
                            )
                            .unwrap()
                    );
                    assert!(
                        !steering
                            .queue(
                                "turn",
                                Input {
                                    id: "one".into(),
                                    text: "Preserve the public interface".into()
                                }
                            )
                            .unwrap()
                    );
                }
                AgentEvent::SteeringApplied { id, .. } => {
                    assert_eq!(id, "one");
                    assert_eq!(count.load(Ordering::SeqCst), 1);
                    applied += 1;
                }
                AgentEvent::Finished { .. } => break,
                _ => {}
            }
        }
        applied
    };
    let (result, applied) = tokio::join!(
        agent.run(
            Turn {
                system: "test",
                prompt: "work",
                history: &mut history,
                store: &mut store
            },
            tx,
            CancellationToken::new()
        ),
        control
    );
    assert_eq!(result.unwrap(), "final");
    assert_eq!(applied, 1);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let outcome = store
        .records
        .iter()
        .position(|record| record["type"] == "tool_outcome")
        .unwrap();
    let input = store
        .records
        .iter()
        .position(|record| record["type"] == "steering")
        .unwrap();
    assert!(outcome < input);
    assert_eq!(
        store
            .records
            .iter()
            .filter(|record| record["type"] == "steering")
            .count(),
        1
    );
    let messages = &provider.requests()[1].messages;
    assert!(
        messages
            .iter()
            .find(|message| message.role == "user")
            .unwrap()
            .text
            .contains("Preserve the public interface")
    );
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.role == "user")
            .count(),
        1
    );
    assert!(
        steering
            .queue(
                "turn",
                Input {
                    id: "late".into(),
                    text: "late".into()
                }
            )
            .is_err()
    );
}

#[tokio::test]
async fn streaming_boundary_can_continue_a_final_reply_and_failed_sync_is_not_applied() {
    for fail in [false, true] {
        let mut first = final_step("first");
        first.delay_ms = 50;
        let provider = Arc::new(ScriptedProvider::new(vec![first, final_step("second")]));
        let agent = Agent::new(
            provider.clone(),
            vec![],
            Arc::new(FakeEnvironment::default()),
            ToolPolicy::new(Mode::Ask, [] as [&str; 0]),
        )
        .unwrap();
        let steering = agent.steering();
        steering.begin("turn").unwrap();
        let (tx, mut rx) = mpsc::channel(64);
        let mut history = vec![];
        let mut store = Memory {
            fail_steering: fail,
            ..Default::default()
        };
        let control = async {
            while provider.requests().is_empty() {
                tokio::task::yield_now().await;
            }
            steering
                .queue(
                    "turn",
                    Input {
                        id: "one".into(),
                        text: "Also inspect tests".into(),
                    },
                )
                .unwrap();
            let mut events = vec![];
            while let Some(event) = rx.recv().await {
                let finished = matches!(event, AgentEvent::Finished { .. });
                events.push(event);
                if finished {
                    break;
                }
            }
            events
        };
        let (result, events) = tokio::join!(
            agent.run(
                Turn {
                    system: "test",
                    prompt: "work",
                    history: &mut history,
                    store: &mut store
                },
                tx,
                CancellationToken::new()
            ),
            control
        );
        if fail {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("fixture steering sync failure")
            );
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, AgentEvent::SteeringApplied { .. }))
            );
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, AgentEvent::SteeringRejected { .. }))
            );
        } else {
            assert_eq!(result.unwrap(), "second");
            assert_eq!(provider.requests().len(), 2);
        }
    }
}

#[test]
fn steering_ids_are_scoped_bounded_and_cannot_change_text_on_retry() {
    let steering = spore_agent::steering::Steering::default();
    steering.begin("turn").unwrap();
    for index in 0..8 {
        steering
            .queue(
                "turn",
                Input {
                    id: format!("input-{index}"),
                    text: "text".into(),
                },
            )
            .unwrap();
    }
    assert!(
        steering
            .queue(
                "turn",
                Input {
                    id: "overflow".into(),
                    text: "text".into()
                }
            )
            .is_err()
    );
    assert!(
        steering
            .queue(
                "other",
                Input {
                    id: "one".into(),
                    text: "text".into()
                }
            )
            .is_err()
    );
    assert!(
        steering
            .queue(
                "turn",
                Input {
                    id: "input-0".into(),
                    text: "different".into()
                }
            )
            .is_err()
    );
    assert_eq!(steering.finish().unwrap().len(), 8);
}
