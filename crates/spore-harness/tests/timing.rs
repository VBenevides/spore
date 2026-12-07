use serde_json::{Value, json};
use spore_agent::{Agent, AgentEvent, SessionStore, Turn};
use spore_harness::pages;
use spore_models::{
    Reply,
    scripted::{ScriptedProvider, Step},
};
use spore_policy::{Mode, ToolPolicy, fake::FakeEnvironment};
use spore_protocol::timer::TimerTokens;
use std::sync::Arc;
use tokio::{
    sync::mpsc,
    time::{Duration, sleep},
};
use tokio_util::sync::CancellationToken;
struct Store {
    records: Vec<Value>,
    fail: bool,
}
impl SessionStore for Store {
    fn records(&self) -> &[Value] {
        &self.records
    }
    fn append(&mut self, r: Value) -> std::io::Result<()> {
        if self.fail && r["type"] == "interaction_timing" {
            return Err(std::io::Error::other("injected duration write failure"));
        }
        self.records.push(r);
        Ok(())
    }
}
#[tokio::test]
async fn every_durable_terminal_outcome_has_one_monotonic_duration() {
    for outcome in ["completed", "failed", "cancelled"] {
        let provider = Arc::new(ScriptedProvider::new(vec![Step {
            delay_ms: if outcome == "cancelled" { 1000 } else { 30 },
            error: (outcome == "failed").then(|| "provider failure".into()),
            reply: Reply {
                text: "answer".into(),
                ..Default::default()
            },
            ..Default::default()
        }]));
        let agent = Agent::new(
            provider,
            vec![],
            Arc::new(FakeEnvironment::default()),
            ToolPolicy::new(Mode::Ask, Vec::<String>::new()),
        )
        .unwrap();
        let mut store = Store {
            records: vec![],
            fail: false,
        };
        let mut history = vec![];
        let (tx, mut rx) = mpsc::channel(64);
        let cancel = CancellationToken::new();
        if outcome == "cancelled" {
            let c = cancel.clone();
            tokio::spawn(async move {
                sleep(Duration::from_millis(20)).await;
                c.cancel();
            });
        }
        let result = agent
            .run(
                Turn {
                    system: "trusted",
                    prompt: "current",
                    history: &mut history,
                    store: &mut store,
                },
                tx,
                cancel,
            )
            .await;
        assert_eq!(result.is_ok(), outcome == "completed");
        let records = store
            .records
            .iter()
            .filter(|r| r["type"] == "interaction_timing")
            .collect::<Vec<_>>();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["status"], outcome);
        assert!(pages::elapsed_ms(&store.records, 1).unwrap().unwrap() >= 10);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("timing.jsonl");
        let mut session = spore_harness::sessions::Session::create_new(&path).unwrap();
        for record in &store.records {
            session.append(record.clone()).unwrap();
        }
        drop(session);
        let reopened = spore_harness::sessions::Session::open(&path).unwrap();
        assert_eq!(
            pages::elapsed_ms(reopened.records(), 1).unwrap(),
            pages::elapsed_ms(&store.records, 1).unwrap()
        );
        let events = std::iter::from_fn(|| rx.try_recv().ok()).collect::<Vec<_>>();
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::Finished {
                elapsed_ms: Some(_),
                prompt_id: Some(1),
                ..
            }
        )));
        assert!(
            !serde_json::to_string(&pages::restore(&store.records).unwrap())
                .unwrap()
                .contains("elapsed_ms")
        );
    }
}
#[tokio::test]
async fn duration_write_failure_cannot_confirm_success_or_fabricate_a_timer() {
    let provider = Arc::new(ScriptedProvider::new(vec![Step {
        reply: Reply {
            text: "answer".into(),
            ..Default::default()
        },
        ..Default::default()
    }]));
    let agent = Agent::new(
        provider,
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Ask, Vec::<String>::new()),
    )
    .unwrap();
    let mut store = Store {
        records: vec![],
        fail: true,
    };
    let mut history = vec![];
    let (tx, mut rx) = mpsc::channel(64);
    let error = agent
        .run(
            Turn {
                system: "trusted",
                prompt: "current",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("duration write failure"));
    assert_eq!(pages::elapsed_ms(&store.records, 1).unwrap(), None);
    assert!(
        std::iter::from_fn(|| rx.try_recv().ok()).any(
            |e| matches!(e,AgentEvent::Finished{status,elapsed_ms:None,..} if status=="failed")
        )
    );
}
struct WaitTool;
#[async_trait::async_trait]
impl spore_agent::Tool for WaitTool {
    fn definition(&self) -> spore_models::ToolDefinition {
        spore_models::ToolDefinition {
            name: "wait".into(),
            description: "test wait".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn read_only(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        _arguments: Value,
        _environment: &dyn spore_policy::ExecutionEnvironment,
        _cancel: CancellationToken,
    ) -> Result<String, spore_policy::ExecutionError> {
        sleep(Duration::from_millis(40)).await;
        Ok("wait complete".into())
    }
}
#[tokio::test]
async fn elapsed_time_includes_model_waits_and_tool_execution() {
    let provider = Arc::new(ScriptedProvider::new(vec![
        Step {
            delay_ms: 20,
            reply: Reply {
                tool_calls: vec![spore_models::ToolCall {
                    id: "wait-call".into(),
                    name: "wait".into(),
                    arguments: json!({}),
                }],
                ..Default::default()
            },
            ..Default::default()
        },
        Step {
            delay_ms: 20,
            reply: Reply {
                text: "done".into(),
                ..Default::default()
            },
            ..Default::default()
        },
    ]));
    let agent = Agent::new(
        provider,
        vec![Arc::new(WaitTool)],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Ask, ["wait"]),
    )
    .unwrap();
    let mut store = Store {
        records: vec![],
        fail: false,
    };
    let mut history = vec![];
    let (tx, _rx) = mpsc::channel(64);
    agent
        .run(
            Turn {
                system: "trusted",
                prompt: "current",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(pages::elapsed_ms(&store.records, 1).unwrap().unwrap() >= 70);
}
#[tokio::test]
async fn live_samples_and_final_duration_share_the_same_server_clock() {
    let provider = Arc::new(ScriptedProvider::new(vec![Step {
        delay_ms: 1100,
        reply: Reply {
            text: "done".into(),
            ..Default::default()
        },
        ..Default::default()
    }]));
    let agent = Agent::new(
        provider,
        vec![],
        Arc::new(FakeEnvironment::default()),
        ToolPolicy::new(Mode::Ask, Vec::<String>::new()),
    )
    .unwrap();
    let mut store = Store {
        records: vec![],
        fail: false,
    };
    let mut history = vec![];
    let (tx, mut rx) = mpsc::channel(64);
    agent
        .run(
            Turn {
                system: "trusted",
                prompt: "current",
                history: &mut history,
                store: &mut store,
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let events = std::iter::from_fn(|| rx.try_recv().ok()).collect::<Vec<_>>();
    let samples = events
        .iter()
        .filter_map(|e| {
            if let AgentEvent::Elapsed { elapsed_ms } = e {
                Some(*elapsed_ms)
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert!(!samples.is_empty());
    assert!(samples[0] >= 1000);
    assert!(
        samples
            .iter()
            .all(|sample| *sample <= pages::elapsed_ms(&store.records, 1).unwrap().unwrap())
    );
    assert!(matches!(events.last(), Some(AgentEvent::Finished { .. })));
}
#[test]
fn legacy_pages_have_no_invented_duration() {
    let records = vec![json!({"type":"message","message":{"role":"user","text":"old"}})];
    assert_eq!(pages::elapsed_ms(&records, 1).unwrap(), None);
    assert_eq!(
        pages::turn_tokens(&records, 1).unwrap(),
        TimerTokens::default()
    );
}
/// The exact shape an older writer left behind: a recovery line saved as a
/// user message, then the interrupted turn's terminal timing after it. Every
/// page read must still work, and the timing must stay with its own page.
#[test]
fn a_timing_written_after_a_legacy_recovery_page_still_reads() {
    let records = vec![
        json!({"type":"session","page_context_version":1}),
        json!({"type":"message","message":{"role":"user","text":"fix the bug"}}),
        json!({"type":"message","message":{"role":"user","text":"Continue the interrupted work"}}),
        json!({"type":"interaction_timing","prompt_id":2,"elapsed_ms":509_743u64,"status":"completed"}),
    ];
    assert!(pages::validate_metadata(&records).is_ok());
    assert_eq!(pages::index(&records).len(), 2);
    assert_eq!(pages::elapsed_ms(&records, 2).unwrap(), Some(509_743));
    assert_eq!(pages::elapsed_ms(&records, 3).unwrap(), None);
}
#[test]
fn interaction_tokens_report_output_and_context_growth_per_page() {
    let mut records = vec![
        json!({"type":"message","message":{"role":"user","text":"first"}}),
        json!({"type":"usage","usage":{"input_tokens":1000,"output_tokens":120}}),
        json!({"type":"usage","usage":{"input_tokens":1200,"output_tokens":80}}),
        json!({"type":"interaction_timing","prompt_id":1,"elapsed_ms":1000,"status":"completed"}),
        json!({"type":"message","message":{"role":"user","text":"second"}}),
        json!({"type":"usage","usage":{"input_tokens":1600,"output_tokens":50}}),
        json!({
            "type":"usage",
            "source":"compaction",
            "usage":{"input_tokens":9000,"output_tokens":900}
        }),
        json!({"type":"interaction_timing","prompt_id":5,"elapsed_ms":2000,"status":"completed"}),
    ];
    assert_eq!(
        pages::turn_tokens(&records, 1).unwrap(),
        TimerTokens {
            output_tokens: 200,
            context_delta: 1200,
        }
    );
    assert_eq!(
        pages::turn_tokens(&records, 5).unwrap(),
        TimerTokens {
            output_tokens: 50,
            context_delta: 400,
        }
    );
    assert!(pages::turn_tokens(&records, 9).is_err());
    // A shrunk context is reported as a negative change, never as growth.
    records.push(json!({ "type":"message","message":{"role":"user","text":"third"} }));
    records.push(json!({"type":"usage","usage":{"input_tokens":900,"output_tokens":40}}));
    assert_eq!(
        pages::turn_tokens(&records, 9).unwrap(),
        TimerTokens {
            output_tokens: 40,
            context_delta: -700,
        }
    );
}
