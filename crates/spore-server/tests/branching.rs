use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::{application::Application, config::Config, sessions::Session};
use spore_policy::Mode;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

type Lines = tokio::io::Lines<BufReader<ReadHalf<DuplexStream>>>;
type Writer = WriteHalf<DuplexStream>;

struct Fixture {
    config: Config,
    source: String,
    source_bytes: Vec<u8>,
    state: PathBuf,
    work: PathBuf,
}

fn fixture(root: &Path) -> Fixture {
    let work = root.join("work");
    let state = root.join("state");
    std::fs::create_dir(&work).unwrap();
    std::fs::create_dir(&state).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = state.join("source.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    for record in [
        json!({"type":"session","workspace":work,"page_context_version":1}),
        json!({"type":"message","message":{"role":"user","text":"old prompt"}}),
        json!({"type":"message","message":{"role":"assistant","text":"old answer"}}),
        json!({"type":"interaction_timing","prompt_id":2,"elapsed_ms":1,"status":"completed"}),
        json!({"type":"message","message":{"role":"user","text":"new prompt"}}),
        json!({"type":"message","message":{"role":"assistant","text":"new answer"}}),
        json!({"type":"interaction_timing","prompt_id":5,"elapsed_ms":2,"status":"completed"}),
        json!({"type":"page_favorite","prompt_id":5,"favorite":true}),
    ] {
        session.append(record).unwrap();
    }
    drop(session);
    let source_bytes = std::fs::read(&path).unwrap();
    let script = root.join("script.json");
    std::fs::write(&script, b"[]").unwrap();
    Fixture {
        config: Config {
            workspace: work.clone(),
            state_dir: state.clone(),
            backend: "none".into(),
            delegation_enabled: false,
            script: Some(script),
            mode: Mode::Act,
            ..Default::default()
        },
        source: "source".into(),
        source_bytes,
        state,
        work,
    }
}

async fn start(
    config: Config,
    resume: Option<&str>,
) -> (
    JoinHandle<std::io::Result<Option<String>>>,
    Lines,
    Writer,
    String,
) {
    let app = Application::open(config, std::env::current_exe().unwrap(), resume)
        .await
        .unwrap();
    let session = app.snapshot()["session"].as_str().unwrap().to_owned();
    let (client, server) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(server);
    let task = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let request = json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{"version":1}});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let response = next(&mut lines).await;
    assert!(response.get("result").is_some(), "{response}");
    (task, lines, write, session)
}

async fn next(lines: &mut Lines) -> Value {
    let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn request(
    lines: &mut Lines,
    write: &mut Writer,
    id: &str,
    method: &str,
    params: Value,
) -> (Value, Vec<Value>) {
    let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut events = vec![];
    loop {
        let value = next(lines).await;
        if value["id"] == id {
            return (value, events);
        }
        events.push(value);
    }
}

async fn shutdown(
    mut lines: Lines,
    mut write: Writer,
    task: JoinHandle<std::io::Result<Option<String>>>,
) {
    let _ = request(&mut lines, &mut write, "shutdown", "shutdown", json!(null)).await;
    drop(write);
    let _ = task.await;
}

fn record_lines(path: &Path) -> usize {
    std::fs::read(path)
        .unwrap()
        .split_inclusive(|byte| *byte == b'\n')
        .count()
}

#[tokio::test]
async fn branch_rewind_and_tree_are_bounded_and_leave_the_source_unchanged() {
    let root = tempfile::tempdir().unwrap();
    let fixture = fixture(root.path());
    let (task, mut lines, mut write, source) =
        start(fixture.config.clone(), Some(&fixture.source)).await;
    assert_eq!(source, "source");

    let (response, events) = request(
        &mut lines,
        &mut write,
        "tree",
        "session_tree",
        json!({"session":"source"}),
    )
    .await;
    assert!(
        events
            .iter()
            .all(|event| event["params"]["event"] == "jobs_state"),
        "{events:?}"
    );
    let tree = &response["result"];
    assert_eq!(tree["current"], "source");
    assert_eq!(tree["root"], "source");
    assert_eq!(tree["branches"].as_array().unwrap().len(), 1);
    assert_eq!(tree["branches"][0]["current"], true);
    assert_eq!(tree["pages"].as_array().unwrap().len(), 2);
    assert_eq!(tree["pages"][1]["favorite"], true);
    assert_eq!(tree["pages"][1]["page"], 2);
    assert_eq!(tree["max_branches"], 64);
    assert_eq!(tree["max_pages"], 128);
    let text = tree.to_string();
    assert!(!text.contains(fixture.state.to_str().unwrap()));
    assert!(!text.contains(fixture.work.to_str().unwrap()));
    assert!(
        tree["pages"][0]["preview"]
            .as_str()
            .unwrap()
            .chars()
            .count()
            <= 80
    );

    let (response, events) = request(
        &mut lines,
        &mut write,
        "branch",
        "branch_session",
        json!({"session":"source","page":1,"name":"feature work"}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    let branch = &response["result"];
    let first = branch["session"].as_str().unwrap().to_owned();
    assert_ne!(first, "source");
    assert_eq!(branch["branch"]["source"], "source");
    assert_eq!(branch["branch"]["page"], 1);
    assert_eq!(branch["branch"]["label"], "feature work");
    assert_eq!(branch["branch"]["tools_replayed"], false);
    assert_eq!(branch["page_count"], 1);
    let state_event = events
        .iter()
        .find(|event| event["params"]["event"] == "state")
        .expect("branch must emit a state snapshot");
    assert_eq!(state_event["params"]["data"]["snapshot"]["session"], first);
    assert_eq!(
        std::fs::read(fixture.state.join("source.jsonl")).unwrap(),
        fixture.source_bytes
    );
    assert_eq!(
        record_lines(
            &spore_harness::state::sessions_dir(&fixture.state).join(format!("{first}.jsonl"))
        ),
        5
    );

    let (response, _) = request(
        &mut lines,
        &mut write,
        "tree2",
        "session_tree",
        json!({"session":first}),
    )
    .await;
    let tree = &response["result"];
    assert_eq!(tree["root"], "source");
    assert_eq!(tree["branches"].as_array().unwrap().len(), 2);
    assert_eq!(tree["pages"].as_array().unwrap().len(), 1);
    let feature = tree["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|branch| branch["session"] == first)
        .unwrap();
    assert_eq!(feature["label"], "feature work");
    assert_eq!(feature["parent"], "source");

    let (response, events) = request(
        &mut lines,
        &mut write,
        "rewind",
        "rewind_session",
        json!({"session":first,"page":1}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    let second = response["result"]["session"].as_str().unwrap().to_owned();
    assert_ne!(second, first);
    assert_eq!(response["result"]["branch"]["label"], "rewind");
    assert_eq!(response["result"]["page_count"], 1);
    assert!(
        events
            .iter()
            .any(|event| event["params"]["data"]["snapshot"]["session"] == second)
    );
    assert_eq!(
        record_lines(
            &spore_harness::state::sessions_dir(&fixture.state).join(format!("{second}.jsonl"))
        ),
        5
    );

    let (response, _) = request(
        &mut lines,
        &mut write,
        "stale",
        "branch_session",
        json!({"session":"missing","page":1}),
    )
    .await;
    assert!(response.get("error").is_some());
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("stale")
    );

    let (response, _) = request(
        &mut lines,
        &mut write,
        "stale-tree",
        "session_tree",
        json!({"session":"missing"}),
    )
    .await;
    assert!(response.get("error").is_some());

    let (response, _) = request(
        &mut lines,
        &mut write,
        "bad-page",
        "rewind_session",
        json!({"session":second,"page":99}),
    )
    .await;
    assert!(response.get("error").is_some());

    let request = json!({"jsonrpc":"2.0","id":"bad-label","method":"branch_session","params":{"session":second,"page":1,"name":"bad/name"}});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let response = next(&mut lines).await;
    assert!(response.get("error").is_some());
    assert_eq!(
        std::fs::read(fixture.state.join("source.jsonl")).unwrap(),
        fixture.source_bytes
    );
    shutdown(lines, write, task).await;
}

#[tokio::test]
async fn rewind_and_branch_are_denied_while_a_login_is_pending() {
    let root = tempfile::tempdir().unwrap();
    let fixture = fixture(root.path());
    let (task, mut lines, mut write, source) =
        start(fixture.config.clone(), Some(&fixture.source)).await;
    assert_eq!(source, "source");

    let (response, events) = request(
        &mut lines,
        &mut write,
        "login",
        "login",
        json!({"provider":"codex"}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    let method = response["result"]["method"].as_str().unwrap();
    assert!(matches!(method, "oauth" | "api_key"), "{response}");
    assert!(response["result"]["url"].as_str().is_some(), "{response}");
    assert!(
        events
            .iter()
            .all(|event| event["params"]["event"] == "jobs_state"),
        "{events:?}"
    );

    let state_before = state_entries(&fixture.state);
    let (response, events) = request(
        &mut lines,
        &mut write,
        "rewind-login",
        "rewind_session",
        json!({"session":"source","page":1}),
    )
    .await;
    assert!(response.get("error").is_some(), "{response}");
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("login")
    );
    assert!(
        events
            .iter()
            .all(|event| event["params"]["event"] == "jobs_state"),
        "{events:?}"
    );
    assert_eq!(
        std::fs::read(fixture.state.join("source.jsonl")).unwrap(),
        fixture.source_bytes
    );
    assert_eq!(state_entries(&fixture.state), state_before);

    let (response, _) = request(
        &mut lines,
        &mut write,
        "branch-login",
        "branch_session",
        json!({"session":"source","page":1}),
    )
    .await;
    assert!(response.get("error").is_some(), "{response}");
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("login")
    );
    assert_eq!(state_entries(&fixture.state), state_before);

    let (response, _) = request(
        &mut lines,
        &mut write,
        "login-cancel",
        "login_cancel",
        json!(null),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");

    let (response, _) = request(
        &mut lines,
        &mut write,
        "rewind-after-cancel",
        "rewind_session",
        json!({"session":"source","page":1}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(response["result"]["branch"]["label"], "rewind");
    shutdown(lines, write, task).await;
}

fn state_entries(state: &Path) -> Vec<String> {
    let mut entries = std::fs::read_dir(state)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    entries.sort();
    entries
}

#[tokio::test]
async fn branch_and_rewind_are_denied_while_a_turn_is_active() {
    let root = tempfile::tempdir().unwrap();
    let mut fixture = fixture(root.path());
    use spore_models::{Reply, ToolCall, scripted::Step};
    let steps = vec![Step {
        reply: Reply {
            text: "working".into(),
            tool_calls: vec![ToolCall {
                id: "one".into(),
                name: "bash".into(),
                arguments: json!({"command":"while [ ! -e release ]; do sleep .01; done; printf done","timeout_ms":5000}),
            }],
            ..Default::default()
        },
        ..Default::default()
    }];
    let script = root.path().join("active-script.json");
    std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
    fixture.config.script = Some(script);
    let (task, mut lines, mut write, source) = start(fixture.config, Some(&fixture.source)).await;
    assert_eq!(source, "source");

    let (response, _) = request(
        &mut lines,
        &mut write,
        "prompt",
        "prompt",
        json!({"text":"work"}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    loop {
        let event = next(&mut lines).await;
        if event["params"]["event"] == "tool_started" {
            break;
        }
        assert_ne!(event["params"]["event"], "turn_finished", "{event}");
    }
    let (response, _) = request(
        &mut lines,
        &mut write,
        "active-branch",
        "branch_session",
        json!({"session":"source","page":1}),
    )
    .await;
    assert!(response.get("error").is_some(), "{response}");
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("active turn")
    );
    let (response, _) = request(
        &mut lines,
        &mut write,
        "active-rewind",
        "rewind_session",
        json!({"session":"source","page":1}),
    )
    .await;
    assert!(response.get("error").is_some());
    let (response, _) = request(
        &mut lines,
        &mut write,
        "active-tree",
        "session_tree",
        json!({"session":"source"}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(response["result"]["branches"][0]["status"], "active");

    std::fs::write(fixture.work.join("release"), "").unwrap();
    loop {
        let event = next(&mut lines).await;
        if event["params"]["event"] == "turn_finished" {
            break;
        }
    }
    shutdown(lines, write, task).await;
}
