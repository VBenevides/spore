use serde_json::{Value, json};
use spore_policy::{ExecutionError, ExecutionProfile, Operation, select_backend};
use tokio_util::sync::CancellationToken;

fn fixture() -> (tempfile::TempDir, ExecutionProfile, String) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("browser.py");
    std::fs::write(
        &path,
        include_str!("../../../tests/fixtures/browser_adapter.py"),
    )
    .unwrap();
    std::fs::write(root.path().join("page.html"), "<h1>fixture</h1>").unwrap();
    let profile = ExecutionProfile {
        workspace: root.path().into(),
        allow_unsandboxed: true,
        ..Default::default()
    };
    let program = "/usr/bin/python3".to_string();
    (root, profile, program)
}

fn operation(program: &str, adapter: &str, commands: Vec<Value>, timeout_ms: u64) -> Operation {
    operation_with_timeout(program, adapter, commands, timeout_ms)
}

fn operation_with_timeout(
    program: &str,
    adapter: &str,
    commands: Vec<Value>,
    timeout_ms: u64,
) -> Operation {
    Operation::Browser {
        program: program.into(),
        arguments: vec![adapter.into()],
        commands,
        timeout_ms,
    }
}

fn operation_with_mode(
    program: &str,
    adapter: &str,
    mode: &str,
    commands: Vec<Value>,
) -> Operation {
    Operation::Browser {
        program: program.into(),
        arguments: vec![adapter.into(), mode.into()],
        commands,
        timeout_ms: 800,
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
async fn a_scripted_session_answers_every_reviewed_command() {
    let (root, profile, program) = fixture();
    let adapter = root.path().join("browser.py");
    let output = run(
        &profile,
        operation(
            &program,
            &adapter.display().to_string(),
            vec![
                json!({"command":"navigate","url":"https://example.test/"}),
                json!({"command":"read"}),
                json!({"command":"click","selector":"#go"}),
                json!({"command":"type","selector":"#name","text":"spore"}),
                json!({"command":"evaluate","text":"1 + 1"}),
                json!({"command":"wait","milliseconds":1}),
                json!({"command":"screenshot","path":"shot.png"}),
                json!({"command":"close"}),
            ],
            20_000,
        ),
    )
    .await
    .unwrap();
    let results = output["results"].as_array().unwrap();
    assert_eq!(results.len(), 8);
    assert!(results.iter().all(|result| result["ok"] == true));
    assert_eq!(results[1]["result"]["text"], "https://example.test/");
    assert!(root.path().join("shot.png").is_file());
}

#[tokio::test]
async fn a_broken_adapter_and_a_deadline_end_the_session() {
    let (root, profile, program) = fixture();
    let adapter = root.path().join("browser.py").display().to_string();
    let malformed = run(
        &profile,
        operation_with_mode(
            &program,
            &adapter,
            "malformed",
            vec![json!({"command":"read"})],
        ),
    )
    .await;
    assert!(
        malformed
            .unwrap_err()
            .to_string()
            .contains("not valid JSON"),
        "a non-JSON line must fail"
    );

    let deadline = run(
        &profile,
        operation_with_mode(
            &program,
            &adapter,
            "silent",
            vec![json!({"command":"read"}), json!({"command":"read"})],
        ),
    )
    .await;
    assert!(
        deadline
            .unwrap_err()
            .to_string()
            .contains("deadline exceeded"),
        "a silent adapter must reach the deadline"
    );

    let exited = run(
        &profile,
        operation_with_mode(
            &program,
            &adapter,
            "exit",
            vec![json!({"command":"read"}), json!({"command":"read"})],
        ),
    )
    .await;
    assert!(
        exited
            .unwrap_err()
            .to_string()
            .contains("closed the connection"),
        "an adapter that exits must be reported"
    );
}

#[tokio::test]
async fn unsupported_commands_urls_and_programs_are_refused() {
    let (root, profile, program) = fixture();
    let adapter = root.path().join("browser.py").display().to_string();
    for commands in [
        vec![json!({"command":"upload","path":"secret"})],
        vec![json!({"command":"download"})],
        vec![json!({"command":"navigate","url":"ftp://example.test/"})],
        vec![json!({"command":"navigate","url":"https://user:secret@example.test/"})],
        vec![json!({"command":"navigate","url":"file:///etc/passwd"})],
        vec![json!({"command":"navigate","url":"file:///workspace/../etc/passwd"})],
        vec![json!({"command":"click","selector":""})],
        vec![json!({"command":"type","selector":"#a","text":"x".repeat(4097)})],
        vec![],
        vec![json!({"command":"read"}); 17],
    ] {
        assert!(
            run(
                &profile,
                operation(&program, &adapter, commands.clone(), 5_000)
            )
            .await
            .is_err(),
            "{commands:?}"
        );
    }
    assert!(
        run(
            &profile,
            operation("/bin/sh", "-c", vec![json!({"command":"read"})], 5_000)
        )
        .await
        .is_err(),
        "a shell must not be accepted as the adapter"
    );
    assert!(
        run(
            &profile,
            operation(&program, &adapter, vec![json!({"command":"read"})], 0)
        )
        .await
        .is_err()
    );
    assert!(
        run(
            &profile,
            operation(
                "/usr/bin/true",
                "adapter.py",
                vec![json!({"command":"read"})],
                5_000
            )
        )
        .await
        .is_err(),
        "an adapter that answers nothing must fail"
    );
    let _ = root;
}

#[tokio::test]
async fn a_local_page_inside_the_workspace_is_allowed() {
    let (root, profile, program) = fixture();
    let adapter = root.path().join("browser.py").display().to_string();
    let page = root.path().join("page.html").display().to_string();
    let output = run(
        &profile,
        operation(
            &program,
            &adapter,
            vec![
                json!({"command":"navigate","url":format!("file://{page}")}),
                json!({"command":"read"}),
            ],
            20_000,
        ),
    )
    .await
    .unwrap();
    assert_eq!(output["results"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_cancelled_session_leaves_no_adapter_behind() {
    let (root, profile, program) = fixture();
    let adapter = root.path().join("browser.py").display().to_string();
    let environment = select_backend("none")
        .unwrap()
        .create(profile.clone())
        .await
        .unwrap();
    let token = CancellationToken::new();
    token.cancel();
    let error = environment
        .execute(
            operation(&program, &adapter, vec![json!({"command":"read"})], 20_000),
            token,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("cancel") || error.to_string().contains("Cancel"));
    let _ = root;
}

#[tokio::test]
async fn the_none_backend_refuses_a_browser_without_an_explicit_override() {
    let (root, mut profile, program) = fixture();
    profile.allow_unsandboxed = false;
    let adapter = root.path().join("browser.py").display().to_string();
    let error = run(
        &profile,
        operation(&program, &adapter, vec![json!({"command":"read"})], 5_000),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("needs a sandbox"), "{error}");
}
