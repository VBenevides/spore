//! A fixed number of parallel calls run together; the others wait in order.
use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::*;
use spore_models::{scripted::*, *};
use spore_policy::{fake::FakeEnvironment, *};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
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

#[derive(Default)]
struct Counts {
    running: usize,
    highest: usize,
    started: Vec<u64>,
}

struct Search {
    counts: Arc<Mutex<Counts>>,
    early: bool,
    delay: Duration,
}

#[async_trait]
impl Tool for Search {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "search".into(),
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
    fn early_start(&self) -> bool {
        self.early
    }
    async fn execute(
        &self,
        arguments: Value,
        _: &dyn ExecutionEnvironment,
        _: CancellationToken,
    ) -> Result<String, ExecutionError> {
        {
            let mut counts = self.counts.lock().unwrap();
            counts.running += 1;
            counts.highest = counts.highest.max(counts.running);
            counts.started.push(arguments["n"].as_u64().unwrap());
        }
        tokio::time::sleep(self.delay).await;
        self.counts.lock().unwrap().running -= 1;
        Ok(format!("found {}", arguments["n"]))
    }
}

struct Run {
    counts: Arc<Mutex<Counts>>,
    history: Vec<Message>,
    result: Result<String, AgentError>,
}

async fn run(
    quota: Option<u32>,
    early: bool,
    delay: Duration,
    cancel_after: Option<Duration>,
) -> Run {
    let calls = (0..50u64)
        .map(|n| ToolCall {
            id: format!("call-{n}"),
            name: "search".into(),
            arguments: json!({"n": n}),
        })
        .collect();
    let step = |tool_calls, text: &str| Step {
        reply: Reply {
            text: text.into(),
            tool_calls,
            ..Default::default()
        },
        ..Default::default()
    };
    let counts = Arc::new(Mutex::new(Counts::default()));
    let agent = Agent::new(
        Arc::new(ScriptedProvider::new(vec![
            step(calls, ""),
            step(vec![], "done"),
        ])),
        vec![Arc::new(Search {
            counts: counts.clone(),
            early,
            delay,
        })],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Act, ["search"]),
    )
    .unwrap()
    .with_process_quota(quota);
    let cancel = CancellationToken::new();
    if let Some(after) = cancel_after {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            cancel.cancel();
        });
    }
    let (tx, mut rx) = mpsc::channel(64);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let mut history = vec![];
    let result = agent
        .run(
            Turn {
                system: "fixture",
                prompt: "search",
                history: &mut history,
                store: &mut Memory::default(),
            },
            tx,
            cancel,
        )
        .await;
    Run {
        counts,
        history,
        result,
    }
}

#[tokio::test]
async fn a_large_group_runs_a_fixed_number_of_calls_in_order() {
    for early in [false, true] {
        for (quota, limit) in [(None, 8), (Some(2), 2), (Some(16), 8)] {
            let run = run(quota, early, Duration::from_millis(10), None).await;
            assert_eq!(run.result.unwrap(), "done");
            let counts = run.counts.lock().unwrap();
            assert_eq!(counts.highest, limit, "early={early} quota={quota:?}");
            assert_eq!(counts.started, (0..50).collect::<Vec<_>>());
            let results: Vec<_> = run
                .history
                .iter()
                .filter(|message| message.role == "tool")
                .map(|message| (message.text.clone(), message.is_error))
                .collect();
            let expected: Vec<_> = (0..50).map(|n| (format!("found {n}"), false)).collect();
            assert_eq!(results, expected);
        }
    }
}

#[tokio::test]
async fn calls_that_wait_do_not_start_after_a_cancel() {
    for early in [false, true] {
        let run = run(
            None,
            early,
            Duration::from_secs(5),
            Some(Duration::from_millis(200)),
        )
        .await;
        assert!(run.result.is_err());
        assert_eq!(run.counts.lock().unwrap().started.len(), 8, "early={early}");
    }
}
