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
