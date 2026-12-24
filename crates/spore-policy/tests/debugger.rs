use serde_json::{Value, json};
use spore_policy::{ExecutionError, ExecutionProfile, Operation, select_backend};
use tokio_util::sync::CancellationToken;

fn fixture() -> (tempfile::TempDir, ExecutionProfile) {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("adapter.py"),
        include_str!("../../../tests/fixtures/dap_adapter.py"),
    )
    .unwrap();
    let profile = ExecutionProfile {
        workspace: root.path().into(),
        ..Default::default()
    };
    (root, profile)
}

fn operation(program: String, requests: Vec<Value>, timeout_ms: u64) -> Operation {
    Operation::Debug {
        program,
        arguments: vec!["adapter.py".into()],
        requests,
        timeout_ms,
    }
}

async fn run(profile: &ExecutionProfile, operation: Operation) -> Result<Value, ExecutionError> {
    let environment = select_backend("none")
        .unwrap()
        .create(profile.clone())
        .await
        .unwrap();
    let output = environment
        .execute(operation, CancellationToken::new())
        .await?;
    Ok(serde_json::from_str(&output.stdout).unwrap())
}

#[tokio::test]
async fn a_scripted_session_returns_responses_and_bounded_events() {
    let (root, profile) = fixture();
    let result = run(
        &profile,
        operation(
            "/usr/bin/python3".into(),
            vec![
                json!({"command":"initialize","arguments":{}}),
                json!({"command":"threads"}),
                json!({"command":"stackTrace","arguments":{"threadId":1}}),
            ],
            5_000,
        ),
    )
    .await
    .unwrap();
    let responses = result["responses"].as_array().unwrap();
    assert_eq!(responses.len(), 3);
    assert_eq!(responses[1]["body"]["threads"][0]["name"], "main");
    assert_eq!(responses[2]["body"]["stackFrames"][0]["line"], 3);
    let events = result["events"].as_array().unwrap();
    assert!(!events.is_empty());
    assert_eq!(events[0]["event"], "initialized");
    assert!(root.path().join("adapter.py").is_file());
}

#[tokio::test]
async fn malformed_frames_and_garbage_messages_fail_closed() {
    let (_root, profile) = fixture();
    let malformed = Operation::Debug {
        program: "/usr/bin/python3".into(),
        arguments: vec!["adapter.py".into(), "malformed".into()],
        requests: vec![json!({"command":"initialize"})],
        timeout_ms: 1_000,
    };
    let error = run(&profile, malformed).await.unwrap_err();
    assert!(
        error.to_string().contains("deadline") || error.to_string().contains("frame"),
        "{error}"
    );

    // A mode that answers with an unsupported message type is refused.
    let garbage = Operation::Debug {
        program: "/usr/bin/python3".into(),
        arguments: vec!["adapter.py".into(), "garbage".into()],
        requests: vec![json!({"command":"initialize"})],
        timeout_ms: 5_000,
    };
    let error = run(&profile, garbage).await.unwrap_err();
    assert!(error.to_string().contains("unsupported message"));
}

#[tokio::test]
async fn invalid_programs_requests_and_bounds_are_refused_before_spawn() {
    let (_root, profile) = fixture();
    let cases = [
        operation(
            "relative/adapter.py".into(),
            vec![json!({"command":"initialize"})],
            5_000,
        ),
        operation("/usr/bin/python3".into(), vec![], 5_000),
        operation(
            "/usr/bin/python3".into(),
            vec![json!({"arguments":{}}); 1],
            5_000,
        ),
        operation(
            "/usr/bin/python3".into(),
            vec![json!({"command":"initialize"})],
            0,
        ),
        operation(
            "/usr/bin/python3".into(),
            vec![json!({"command":"initialize"})],
            spore_policy::debugger::MAX_TIMEOUT_MS + 1,
        ),
        Operation::Debug {
            program: "/usr/bin/python3".into(),
            arguments: vec!["x".repeat(spore_policy::debugger::MAX_ARGUMENT_CHARS + 1)],
            requests: vec![json!({"command":"initialize"})],
            timeout_ms: 1_000,
        },
        Operation::Debug {
            program: "/usr/bin/python3".into(),
            arguments: vec![],
            requests: vec![
                json!({"command":"initialize"});
                spore_policy::debugger::MAX_REQUESTS + 1
            ],
            timeout_ms: 1_000,
        },
        operation(
            "../../etc/passwd".into(),
            vec![json!({"command":"initialize"})],
            1_000,
        ),
    ];
    for case in cases {
        assert!(run(&profile, case).await.is_err(), "case must be refused");
    }
}

#[tokio::test]
async fn an_unsuccessful_response_is_returned_and_cancellation_stops_the_session() {
    let (_root, profile) = fixture();
    let result = run(
        &profile,
        operation(
            "/usr/bin/python3".into(),
            vec![json!({"command":"error"})],
            5_000,
        ),
    )
    .await
    .unwrap();
    assert_eq!(result["responses"][0]["success"], false);
    assert_eq!(result["responses"][0]["message"], "fixture failure");

    let cancel = CancellationToken::new();
    cancel.cancel();
    let environment = select_backend("none")
        .unwrap()
        .create(profile.clone())
        .await
        .unwrap();
    let error = environment
        .execute(
            operation(
                "/usr/bin/python3".into(),
                vec![json!({"command":"initialize"})],
                5_000,
            ),
            cancel,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ExecutionError::Cancelled));
}

// F-033: failed, cancelled, and dropped debugger calls leave no adapter or descendant.
const LEAKY: &str = r#"
import os, subprocess, sys, time
child = subprocess.Popen(["/bin/sleep", "60"], stdin=subprocess.DEVNULL)
with open("pids", "w") as out:
    out.write(f"{os.getpid()} {child.pid}")
if "close" in sys.argv:
    os.close(0)
time.sleep(60)
"#;

fn leaky() -> (tempfile::TempDir, ExecutionProfile) {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("leaky.py"), LEAKY).unwrap();
    let profile = ExecutionProfile {
        workspace: root.path().into(),
        ..Default::default()
    };
    (root, profile)
}

fn leaky_operation(extra: &str, requests: Vec<Value>) -> Operation {
    Operation::Debug {
        program: "/usr/bin/python3".into(),
        arguments: vec!["leaky.py".into(), extra.into()],
        requests,
        timeout_ms: 10_000,
    }
}

fn alive(pid: i32) -> bool {
    // A zombie has exited and only waits for its parent, so it counts as gone.
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| !stat.contains(") Z "))
}

async fn assert_gone(root: &std::path::Path) {
    let text = std::fs::read_to_string(root.join("pids")).expect("adapter started");
    let pids: Vec<i32> = text
        .split_whitespace()
        .map(|p| p.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 2);
    for _ in 0..50 {
        if pids.iter().all(|pid| !alive(*pid)) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("adapter or descendant still running: {pids:?}");
}

fn big_request() -> Value {
    json!({"command":"initialize","arguments":{"blob":"x".repeat(1_100_000)}})
}

#[tokio::test]
async fn oversized_first_and_later_frames_fail_before_any_adapter_starts() {
    for requests in [
        vec![big_request()],
        vec![json!({"command":"initialize"}), big_request()],
    ] {
        let (root, profile) = leaky();
        let error = run(&profile, leaky_operation("", requests))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("too large"), "{error}");
        assert!(!root.path().join("pids").exists(), "no adapter was spawned");
    }
}

#[tokio::test]
async fn a_closed_stdin_triggers_cleanup_of_the_adapter_and_its_descendants() {
    let (root, profile) = leaky();
    let requests = (0..8)
        .map(|_| json!({"command":"initialize","arguments":{"blob":"x".repeat(900_000)}}))
        .collect();
    let error = run(&profile, leaky_operation("close", requests))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("input"), "{error}");
    assert_gone(root.path()).await;
}

#[tokio::test]
async fn dropping_the_call_midflight_stops_the_adapter_and_descendants() {
    let (root, profile) = leaky();
    let environment = select_backend("none")
        .unwrap()
        .create(profile)
        .await
        .unwrap();
    let task = tokio::spawn(async move {
        environment
            .execute(
                leaky_operation("", vec![json!({"command":"initialize"})]),
                CancellationToken::new(),
            )
            .await
    });
    for _ in 0..50 {
        if root.path().join("pids").exists()
            && !std::fs::read_to_string(root.path().join("pids"))
                .unwrap()
                .is_empty()
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    task.abort();
    let _ = task.await;
    assert_gone(root.path()).await;
}

#[tokio::test]
async fn cancellation_and_timeout_stop_descendants_and_a_control_run_still_works() {
    let (root, profile) = leaky();
    let environment = select_backend("none")
        .unwrap()
        .create(profile.clone())
        .await
        .unwrap();
    let mut short = leaky_operation("", vec![json!({"command":"initialize"})]);
    if let Operation::Debug { timeout_ms, .. } = &mut short {
        *timeout_ms = 500;
    }
    let error = environment
        .execute(short, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("deadline"), "{error}");
    assert_gone(root.path()).await;
    // An unrelated process group is not affected, and a normal session still succeeds.
    let mut bystander = std::process::Command::new("/bin/sleep")
        .arg("5")
        .spawn()
        .unwrap();
    let (_fixture_root, fixture_profile) = fixture();
    let result = run(
        &fixture_profile,
        operation(
            "/usr/bin/python3".into(),
            vec![json!({"command":"threads"})],
            5_000,
        ),
    )
    .await
    .unwrap();
    assert_eq!(result["responses"].as_array().unwrap().len(), 1);
    assert!(
        bystander.try_wait().unwrap().is_none(),
        "bystander survives"
    );
    let _ = bystander.kill();
    let _ = bystander.wait();
}
