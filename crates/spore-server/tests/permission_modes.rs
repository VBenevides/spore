use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use spore_models::{Reply, ToolCall, scripted::Step};
use std::{path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

const EVENT_TIMEOUT: Duration = Duration::from_secs(5);

type ClientWrite = tokio::io::WriteHalf<tokio::io::DuplexStream>;
type ClientLines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;

struct Fixture {
    _root: tempfile::TempDir,
    work: PathBuf,
    session: String,
    write: ClientWrite,
    lines: ClientLines,
    server: JoinHandle<std::io::Result<Option<String>>>,
}

impl Fixture {
    async fn new(policy: spore_policy::approval_policy::Mode, command: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let script = root.path().join("script.json");
        let steps = vec![
            Step {
                reply: Reply {
                    tool_calls: vec![ToolCall {
                        id: "call-1".into(),
                        name: "bash".into(),
                        arguments: json!({"command": command}),
                    }],
                    ..Default::default()
                },
                ..Default::default()
            },
            Step {
                reply: Reply {
                    text: "done".into(),
                    ..Default::default()
                },
                ..Default::default()
            },
        ];
        std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
        let config = Config {
            workspace: work.clone(),
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            script: Some(script),
            ..Default::default()
        };
        let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
            .await
            .unwrap();
        app.set_approval_policy(policy).unwrap();
        let session = app.snapshot()["session"].as_str().unwrap().to_owned();
        let (client, server) = tokio::io::duplex(65_536);
        let (read, write) = tokio::io::split(server);
        let server = tokio::spawn(spore_server::serve(
            app,
            read,
            write,
            CancellationToken::new(),
        ));
        let (read, write) = tokio::io::split(client);
        let mut fixture = Self {
            _root: root,
            work,
            session,
            write,
            lines: BufReader::new(read).lines(),
            server,
        };
        fixture
            .send("init", "initialize", json!({"version": 1}))
            .await;
        let initialized = fixture.next().await;
        assert!(initialized.get("result").is_some(), "{initialized}");
        fixture
    }

    async fn send(&mut self, id: &str, method: &str, params: Value) {
        self.write
            .write_all(
                format!(
                    "{}\n",
                    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    }

    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(EVENT_TIMEOUT, self.lines.next_line())
            .await
            .expect("server output deadline exceeded")
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn prompt(&mut self) {
        self.send("prompt", "prompt", json!({"text":"work"})).await;
        let accepted = loop {
            let value = self.next().await;
            if value["id"] == "prompt" {
                break value;
            }
        };
        assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    }

    async fn deny(&mut self, request: &Value) {
        self.send(
            "deny",
            "approve_tool",
            json!({
                "session": self.session,
                "id": request["id"],
                "digest": request["digest"],
                "allow": false,
            }),
        )
        .await;
    }

    async fn approve(&mut self, request: &Value) {
        self.send(
            "approve",
            "approve_tool",
            json!({
                "session": self.session,
                "id": request["id"],
                "digest": request["digest"],
                "allow": true,
            }),
        )
        .await;
    }

    async fn shutdown(mut self) {
        self.write.shutdown().await.unwrap();
        tokio::time::timeout(EVENT_TIMEOUT, self.server)
            .await
            .expect("server shutdown deadline exceeded")
            .unwrap()
            .unwrap();
    }
}

fn event(value: &Value) -> Option<&str> {
    value["params"]["event"].as_str()
}

fn event_data(value: &Value) -> &Value {
    &value["params"]["data"]
}

async fn events_until_finished(fixture: &mut Fixture) -> Vec<Value> {
    tokio::time::timeout(EVENT_TIMEOUT, async {
        let mut events = Vec::new();
        loop {
            let value = fixture.next().await;
            let finished = event(&value) == Some("turn_finished");
            if event(&value).is_some() {
                events.push(value);
            }
            if finished {
                break;
            }
        }
        events
    })
    .await
    .expect("turn deadline exceeded")
}

#[tokio::test]
async fn lax_safe_command_runs_without_an_approval_request() {
    let mut fixture = Fixture::new(spore_policy::approval_policy::Mode::Lax, "pwd").await;
    fixture.prompt().await;
    let events = events_until_finished(&mut fixture).await;
    assert!(
        events
            .iter()
            .all(|value| event(value) != Some("tool_approval_requested")),
        "{events:?}"
    );
    let finished = events.last().unwrap();
    assert_eq!(event_data(finished)["status"], "completed", "{finished}");
    let output = events
        .iter()
        .find(|value| event(value) == Some("tool_finished"))
        .map(event_data)
        .unwrap()["output"]
        .as_str()
        .unwrap();
    let workspace = fixture.work.canonicalize().unwrap();
    assert!(
        output.trim().contains(workspace.to_str().unwrap()),
        "pwd output {output:?} did not show {workspace:?}"
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn lax_opaque_script_asks_with_guard_context() {
    let mut fixture = Fixture::new(
        spore_policy::approval_policy::Mode::Lax,
        "python fixture.py",
    )
    .await;
    fixture.prompt().await;
    let request = tokio::time::timeout(EVENT_TIMEOUT, async {
        loop {
            let value = fixture.next().await;
            if event(&value) == Some("tool_approval_requested") {
                break event_data(&value)["request"].clone();
            }
            assert_ne!(event(&value), Some("turn_finished"), "{value}");
        }
    })
    .await
    .expect("approval deadline exceeded");

    assert_eq!(request["risk"], "medium", "{request}");
    assert!(
        request["operations"]
            .as_array()
            .is_some_and(|operations| operations
                .iter()
                .filter_map(Value::as_str)
                .any(|operation| operation.contains("python fixture.py"))),
        "{request}"
    );
    fixture.approve(&request).await;
    let events = events_until_finished(&mut fixture).await;
    assert_eq!(event_data(events.last().unwrap())["status"], "completed");
    assert!(
        events
            .iter()
            .all(|value| event(value) != Some("tool_approval_requested")),
        "the approved call must not ask twice: {events:?}"
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn lax_dangerous_write_asks_and_denial_stops_it() {
    let mut fixture = Fixture::new(spore_policy::approval_policy::Mode::Lax, "rm -rf /").await;
    fixture.prompt().await;
    let request = tokio::time::timeout(EVENT_TIMEOUT, async {
        loop {
            let value = fixture.next().await;
            if event(&value) == Some("tool_approval_requested") {
                break event_data(&value)["request"].clone();
            }
            assert_ne!(event(&value), Some("turn_finished"), "{value}");
        }
    })
    .await
    .expect("approval deadline exceeded");
    assert_eq!(request["risk"], "high", "{request}");
    fixture.deny(&request).await;
    let events = events_until_finished(&mut fixture).await;
    let finished = events.last().unwrap();
    assert_eq!(event_data(finished)["status"], "failed", "{finished}");
    assert!(
        event_data(finished)["text"]
            .as_str()
            .is_some_and(|text| text.to_ascii_lowercase().contains("denied")),
        "{finished}"
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn strict_protected_read_asks() {
    let mut fixture = Fixture::new(spore_policy::approval_policy::Mode::Strict, "cat .env").await;
    std::fs::write(fixture.work.join(".env"), "SECRET=1\n").unwrap();
    fixture.prompt().await;
    let request = tokio::time::timeout(EVENT_TIMEOUT, async {
        loop {
            let value = fixture.next().await;
            if event(&value) == Some("tool_approval_requested") {
                break event_data(&value)["request"].clone();
            }
            assert_ne!(event(&value), Some("turn_finished"), "{value}");
        }
    })
    .await
    .expect("approval deadline exceeded");
    fixture.deny(&request).await;
    let events = events_until_finished(&mut fixture).await;
    let finished = events.last().unwrap();
    assert_eq!(event_data(finished)["status"], "failed", "{finished}");
    assert!(
        event_data(finished)["text"]
            .as_str()
            .is_some_and(|text| text.to_ascii_lowercase().contains("denied")),
        "{finished}"
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn strict_safe_command_runs_without_approval() {
    let mut fixture = Fixture::new(spore_policy::approval_policy::Mode::Strict, "pwd").await;
    fixture.prompt().await;
    let events = events_until_finished(&mut fixture).await;
    assert!(
        events
            .iter()
            .all(|value| event(value) != Some("tool_approval_requested")),
        "{events:?}"
    );
    assert_eq!(event_data(events.last().unwrap())["status"], "completed");
    fixture.shutdown().await;
}

#[tokio::test]
async fn lax_null_device_redirect_runs_without_an_approval_request() {
    let mut fixture = Fixture::new(
        spore_policy::approval_policy::Mode::Lax,
        "echo hi > /dev/null",
    )
    .await;
    fixture.prompt().await;
    let events = events_until_finished(&mut fixture).await;
    assert!(
        events
            .iter()
            .all(|value| event(value) != Some("tool_approval_requested")),
        "{events:?}"
    );
    assert_eq!(event_data(events.last().unwrap())["status"], "completed");
    fixture.shutdown().await;
}

#[tokio::test]
async fn strict_grep_pattern_is_not_an_outside_read() {
    let mut fixture = Fixture::new(
        spore_policy::approval_policy::Mode::Strict,
        "grep -rn \"//go:build\" --include=\"*.go\" .",
    )
    .await;
    fixture.prompt().await;
    let events = events_until_finished(&mut fixture).await;
    assert!(
        events
            .iter()
            .all(|value| event(value) != Some("tool_approval_requested")),
        "{events:?}"
    );
    assert_eq!(event_data(events.last().unwrap())["status"], "completed");
    fixture.shutdown().await;
}
