use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use spore_models::scripted::Step;
use spore_models::{Reply, ToolCall};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;
type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;

async fn next(lines: &mut Lines) -> Value {
    let line = tokio::time::timeout(std::time::Duration::from_secs(10), lines.next_line())
        .await
        .expect("a frame must arrive")
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

/// Send one request and return its response with every event read before it.
async fn send(
    write: &mut Writer,
    lines: &mut Lines,
    id: &str,
    method: &str,
    params: Value,
) -> (Value, Vec<Value>) {
    write
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut events = Vec::new();
    loop {
        let value = next(lines).await;
        if value["id"] == id {
            return (value, events);
        }
        events.push(value);
    }
}

/// Read events until the turn reports its terminal event.
async fn until_finished(lines: &mut Lines) -> Vec<Value> {
    let mut events = Vec::new();
    loop {
        let value = next(lines).await;
        let finished = value["params"]["event"] == "turn_finished";
        events.push(value);
        if finished {
            return events;
        }
    }
}

fn count(events: &[Value], name: &str) -> usize {
    events
        .iter()
        .filter(|value| value["params"]["event"] == name)
        .count()
}

fn text_step(text: &str) -> Step {
    Step {
        reply: Reply {
            text: text.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn tool_step(id: &str, name: &str, arguments: Value) -> Step {
    Step {
        reply: Reply {
            tool_calls: vec![ToolCall {
                id: id.into(),
                name: name.into(),
                arguments,
            }],
            ..Default::default()
        },
        ..Default::default()
    }
}

struct Running {
    write: Writer,
    lines: Lines,
    task: tokio::task::JoinHandle<std::io::Result<Option<String>>>,
    session: String,
}

impl Running {
    async fn send(&mut self, id: &str, method: &str, params: Value) -> (Value, Vec<Value>) {
        send(&mut self.write, &mut self.lines, id, method, params).await
    }

    fn stop(self) {
        drop(self.write);
        self.task.abort();
    }
}

async fn server(root: &std::path::Path, steps: Vec<Step>) -> Running {
    let workspace = root.join("work");
    std::fs::create_dir(&workspace).unwrap();
    let script = root.join("script.json");
    std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
    let app = Application::open(
        Config {
            workspace,
            state_dir: root.join("state"),
            script: Some(script),
            backend: "none".into(),
            delegation_enabled: false,
            mode: spore_policy::Mode::Act,
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    let (client, served) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(served);
    let task = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, write) = tokio::io::split(client);
    let mut running = Running {
        write,
        lines: BufReader::new(read).lines(),
        task,
        session: String::new(),
    };
    let (init, _) = running
        .send(
            "init",
            "initialize",
            json!({"version": spore_protocol::VERSION}),
        )
        .await;
    assert!(init.get("error").is_none(), "{init}");
    running.session = init["result"]["state"]["session"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(!running.session.is_empty(), "{init}");
    running
}

async fn prompt(running: &mut Running, text: &str) -> Vec<Value> {
    let (accepted, mut events) = running.send("prompt", "prompt", json!({"text":text})).await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    events.extend(until_finished(&mut running.lines).await);
    events
}

/// A finished turn may update counters but must not start another turn.
async fn assert_quiet(running: &mut Running) {
    let quiet = tokio::time::timeout(std::time::Duration::from_millis(500), async {
        loop {
            let frame = next(&mut running.lines).await;
            if frame["params"]["event"] != "jobs_state" {
                return frame;
            }
        }
    })
    .await;
    assert!(quiet.is_err(), "an extra frame arrived: {quiet:?}");
}

#[tokio::test]
async fn e1_a_job_that_finishes_inside_its_turn_starts_no_new_turn() {
    let root = tempfile::tempdir().unwrap();
    let mut running = server(
        root.path(),
        vec![
            tool_step(
                "start",
                "jobs",
                json!({"action":"start","id":"build","command":"true","timeout_ms":5000}),
            ),
            text_step("the build passed"),
        ],
    )
    .await;
    let events = prompt(&mut running, "run the build").await;
    assert_eq!(count(&events, "turn_started"), 1, "{events:?}");
    assert_eq!(count(&events, "turn_finished"), 1, "{events:?}");
    assert_quiet(&mut running).await;
    let session = running.session.clone();
    let (listed, _) = running
        .send("jobs", "jobs", json!({"session":session}))
        .await;
    assert_eq!(
        listed["result"]["jobs"][0]["status"], "succeeded",
        "{listed}"
    );
    running.stop();
}

#[tokio::test]
async fn e2_a_job_cancelled_by_the_user_starts_no_new_turn() {
    let root = tempfile::tempdir().unwrap();
    let mut running = server(
        root.path(),
        vec![
            tool_step(
                "start",
                "jobs",
                json!({"action":"start","id":"slow","command":"sleep 30","timeout_ms":60000}),
            ),
            text_step("the run stopped"),
        ],
    )
    .await;
    let (accepted, _) = running
        .send("prompt", "prompt", json!({"text":"run the long check"}))
        .await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    let session = running.session.clone();
    let mut cancelled = false;
    for n in 0..60 {
        let listed = running
            .send(&format!("list{n}"), "jobs", json!({"session":session}))
            .await;
        let job = &listed.0["result"]["jobs"][0];
        if job["status"] == "running" {
            let (cancel, _) = running
                .send(
                    "cancel",
                    "job_cancel",
                    json!({"session":session,"id":"slow"}),
                )
                .await;
            assert!(cancel.get("error").is_none(), "{cancel}");
            cancelled = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(cancelled, "the job never started");
    let events = until_finished(&mut running.lines).await;
    assert_eq!(
        count(&events, "turn_started"),
        0,
        "a cancelled job started another turn: {events:?}"
    );
    assert_quiet(&mut running).await;
    let (listed, _) = running
        .send("final", "jobs", json!({"session":session}))
        .await;
    assert_eq!(
        listed["result"]["jobs"][0]["status"], "cancelled",
        "{listed}"
    );
    running.stop();
}

#[tokio::test]
async fn e4_a_finished_turn_with_a_live_service_closes_at_once() {
    let root = tempfile::tempdir().unwrap();
    let mut running = server(
        root.path(),
        vec![
            tool_step(
                "start",
                "service",
                json!({"action":"start","id":"db","command":"sleep 30"}),
            ),
            text_step("the service is up"),
        ],
    )
    .await;
    let events = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        prompt(&mut running, "start the database"),
    )
    .await
    .expect("a live service must not hold the finished turn");
    assert_eq!(count(&events, "turn_started"), 1, "{events:?}");
    assert_eq!(count(&events, "turn_finished"), 1, "{events:?}");
    running.stop();
}

/// A turn that starts processes which ignore SIGTERM and then stays busy. All
/// but the last are services. The last is a job, which holds the turn.
async fn stubborn(root: &std::path::Path, ids: &[&str]) -> Running {
    let command = "trap '' TERM; sleep 30";
    let mut steps: Vec<Step> = ids
        .iter()
        .enumerate()
        .map(|(n, id)| {
            let mut arguments = json!({"action":"start","id":id,"command":command});
            let last = n + 1 == ids.len();
            if last {
                arguments["timeout_ms"] = json!(60000);
            }
            tool_step(id, if last { "jobs" } else { "service" }, arguments)
        })
        .collect();
    steps.push(text_step("the next answer"));
    let mut running = server(root, steps).await;
    let (accepted, _) = running
        .send("prompt", "prompt", json!({"text":"run the checks"}))
        .await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    wait_for_statuses(&mut running, "up", &vec!["running"; ids.len()]).await;
    // Give each shell time to install its trap.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    running
}

/// Poll the job list and return the events read meanwhile.
async fn wait_for_statuses(running: &mut Running, label: &str, expected: &[&str]) -> Vec<Value> {
    let session = running.session.clone();
    let mut events = Vec::new();
    for n in 0..200 {
        let (listed, seen) = running
            .send(&format!("{label}{n}"), "jobs", json!({"session":session}))
            .await;
        events.extend(seen);
        let statuses: Vec<&str> = listed["result"]["jobs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|job| job["status"].as_str())
            .collect();
        if statuses == expected {
            return events;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the jobs did not reach {expected:?}: {events:?}");
}

async fn cancel_fast(running: &mut Running) -> Vec<Value> {
    let started = std::time::Instant::now();
    let (cancel, events) = running.send("cancel", "cancel", Value::Null).await;
    assert!(cancel.get("error").is_none(), "{cancel}");
    // The stop grace period is five seconds.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    events
}

#[tokio::test]
async fn cancel_replies_before_stubborn_jobs_end_and_all_of_them_end_cancelled() {
    let root = tempfile::tempdir().unwrap();
    let mut running = stubborn(root.path(), &["a-service", "one"]).await;
    let mut events = cancel_fast(&mut running).await;
    if count(&events, "turn_finished") == 0 {
        events.extend(until_finished(&mut running.lines).await);
    }
    // A new prompt is accepted while the old processes still run.
    let (accepted, seen) = running
        .send("again", "prompt", json!({"text":"continue"}))
        .await;
    assert_eq!(accepted["result"]["accepted"], true, "{accepted}");
    let mut after = seen;
    after.extend(until_finished(&mut running.lines).await);
    after.extend(wait_for_statuses(&mut running, "down", &["cancelled", "cancelled"]).await);
    // Only the new prompt starts a turn. The old jobs start none.
    assert_eq!(count(&after, "turn_started"), 1, "{after:?}");
    assert_quiet(&mut running).await;
    running.stop();
}

#[cfg(unix)]
#[tokio::test]
async fn a_job_record_that_cannot_be_saved_after_cancel_reaches_the_client() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let mut running = stubborn(root.path(), &["one"]).await;
    let directory = root.path().join("state/jobs").join(&running.session);
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500)).unwrap();
    let mut events = cancel_fast(&mut running).await;
    while count(&events, "job_storage_error") == 0 {
        events.push(next(&mut running.lines).await);
    }
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    running.stop();
}
