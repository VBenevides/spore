use serde_json::{Value, json};
use spore_policy::{
    ExecutionEnvironment, ExecutionError, ExecutionOutput, ExecutionProfile,
    fake::FakeEnvironment,
};
use spore_tools::builtins;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

fn capture_reference(text: &str) -> PathBuf {
    text.split("Private raw capture: ")
        .nth(1)
        .expect("private capture reference")
        .split(". Retained")
        .next()
        .expect("capture reference end")
        .into()
}

fn raw_capture(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).expect("raw capture")).expect("capture json")
}

async fn direct_environment(
    workspace: &Path,
    captures: &Path,
    host_paths: bool,
) -> Arc<dyn ExecutionEnvironment> {
    spore_policy::select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: workspace.into(),
            scratch: Some(captures.into()),
            read_only_roots: vec![captures.into()],
            host_paths,
            ..Default::default()
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn reduced_output_is_readable_through_the_same_environment() {
    let workspace = tempfile::tempdir().unwrap();
    let captures = tempfile::tempdir().unwrap();
    // Exceed the reduction line limit without triggering stream truncation.
    let original = (0..420)
        .map(|i| {
            if i == 209 {
                "line-hidden-middle\n"
            } else {
                "line\n"
            }
        })
        .collect::<String>();
    std::fs::write(workspace.path().join("fixture.txt"), &original).unwrap();
    let env = direct_environment(workspace.path(), captures.path(), false).await;
    let tools = builtins();
    let shell = tools
        .iter()
        .find(|t| t.definition().name == "bash")
        .unwrap();
    let read = tools
        .iter()
        .find(|t| t.definition().name == "read")
        .unwrap();
    let text = shell
        .execute(
            json!({"command":"rg line fixture.txt"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!text.contains("line-hidden-middle"), "{text}");
    let reference = capture_reference(&text);
    assert!(reference.starts_with(captures.path()));
    let recovered = read
        .execute(
            json!({"path":reference}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(recovered.contains("line-hidden-middle"), "{recovered}");
    let raw = raw_capture(&reference);
    assert_eq!(raw["stdout"], original);
    assert_eq!(raw["stderr"], "");
    assert_eq!(raw["exit_code"], 0);
    assert_eq!(raw["truncated"], false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&reference)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(reference.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
    let write = tools
        .iter()
        .find(|t| t.definition().name == "write")
        .unwrap();
    let denied = write
        .execute(
            json!({"path":reference,"content":"overwrite"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(denied.contains("private output captures"), "{denied}");
    // A different environment cannot read the capture even with host paths.
    let other_captures = tempfile::tempdir().unwrap();
    let other = direct_environment(workspace.path(), other_captures.path(), true).await;
    let denied = read
        .execute(
            json!({"path":reference}),
            other.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        denied.contains("private output captures belong to another environment"),
        "{denied}"
    );
    let denied = write
        .execute(
            json!({"path":reference,"content":"overwrite"}),
            other.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(denied.contains("private output captures"), "{denied}");
    assert!(std::fs::read(&reference).is_ok());
    assert_eq!(raw_capture(&reference)["stdout"], original);
}

#[tokio::test]
async fn capture_bytes_match_empty_colored_redraw_huge_and_truncated_output() {
    let shell = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let huge = format!("huge-start-{}\nhuge-end\n", "x".repeat(1_200_000));
    let cases = vec![
        (
            "true",
            ExecutionOutput {
                stdout: String::new(),
                stderr: String::new(),
                exit_code: 0,
                truncated: false,
            },
            false,
        ),
        (
            "pytest -q",
            ExecutionOutput {
                stdout: "\x1b[31mFAILED one\x1b[0m\nprogress 1\rprogress 2\r2 failed\n".into(),
                stderr: String::new(),
                exit_code: 0,
                truncated: false,
            },
            false,
        ),
        (
            "fixture",
            ExecutionOutput {
                stdout: huge.clone(),
                stderr: String::new(),
                exit_code: 0,
                truncated: false,
            },
            false,
        ),
        (
            "fixture",
            ExecutionOutput {
                stdout: "tail-marker\n".into(),
                stderr: "Full output: /output/private-log (private directory; retained until removed)"
                    .into(),
                exit_code: 7,
                truncated: true,
            },
            true,
        ),
    ];
    for (command, output, expected_error) in cases {
        let environment = FakeEnvironment::with_outputs(vec![output.clone()]);
        let result = shell
            .execute(
                json!({"command":command}),
                &environment,
                CancellationToken::new(),
            )
            .await;
        let text = match (result, expected_error) {
            (Ok(text), false) => text,
            (Err(error), true) => error.to_string(),
            (Ok(text), true) => panic!("expected failure: {text}"),
            (Err(error), false) => panic!("unexpected failure: {error}"),
        };
        assert!(text.contains("Private raw capture: "), "{text}");
        let reference = capture_reference(&text);
        let raw = raw_capture(&reference);
        assert_eq!(raw["stdout"], output.stdout, "{command}");
        assert_eq!(raw["stderr"], output.stderr, "{command}");
        assert_eq!(raw["exit_code"], output.exit_code, "{command}");
        assert_eq!(raw["truncated"], output.truncated, "{command}");
        assert_eq!(environment.operations().len(), 1, "{command}");
        match command {
            "true" => {
                assert!(text.contains("exit_code: 0"), "{text}");
                assert!(!text.contains("Reduced "), "{text}");
            }
            "pytest -q" => {
                assert!(!text.contains('\x1b'), "{text}");
                assert!(!text.contains('\r'), "{text}");
                assert!(text.contains("Reduced "), "{text}");
                assert!(text.contains("2 failed"), "{text}");
            }
            "fixture" if output.exit_code != 0 => {
                assert!(text.contains("exit_code: 7"), "{text}");
                assert!(text.contains("truncated: true"), "{text}");
                assert!(text.contains("tail-marker"), "{text}");
                assert!(text.contains("Full output: /output/private-log"), "{text}");
            }
            "fixture" => {
                assert!(text.len() < 60 * 1024, "visible output: {}", text.len());
                assert!(!text.contains("huge-start"), "start must be bounded out");
                assert!(text.contains("huge-end"), "{text}");
                assert!(!text.contains("Reduced "), "{text}");
            }
            _ => unreachable!(),
        }
    }
}

#[tokio::test]
async fn capture_failure_reports_limitation_without_changing_status() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing-capture-root");
    let shell = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    for (command, exit_code, stdout, stderr, success, status) in [
        (
            "fixture",
            0,
            "visible-out\n",
            "visible-err\n",
            true,
            "status: ok",
        ),
        (
            "rg needle file",
            1,
            "",
            "",
            true,
            "status: no_match",
        ),
        ("fixture", 7, "failed-out\n", "boom\n", false, "status: failed"),
    ] {
        let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
            stdout: stdout.into(),
            stderr: stderr.into(),
            exit_code,
            truncated: false,
        }])
        .with_capture_paths(missing.clone(), PathBuf::from("/output"));
        let result = shell
            .execute(
                json!({"command":command}),
                &environment,
                CancellationToken::new(),
            )
            .await;
        let text = match (result, success) {
            (Ok(text), true) => text,
            (Err(error), false) => error.to_string(),
            (Ok(text), false) => panic!("expected failure: {text}"),
            (Err(error), true) => panic!("unexpected failure: {error}"),
        };
        assert!(text.contains(status), "{text}");
        assert!(text.contains(&format!("exit_code: {exit_code}")), "{text}");
        if !stdout.is_empty() {
            assert!(text.contains(stdout), "{text}");
        }
        if !stderr.is_empty() {
            assert!(text.contains(stderr), "{text}");
        }
        assert!(
            text.contains("Private raw capture unavailable; output was not changed"),
            "{text}"
        );
        assert!(!text.contains("Private raw capture:"), "{text}");
        assert!(!text.contains("Reduced "), "{text}");
        assert_eq!(environment.operations().len(), 1);
        assert!(!missing.exists(), "failed capture must not create storage");
    }
}

#[tokio::test]
async fn expired_capture_reference_does_not_rerun_the_command() {
    let workspace = tempfile::tempdir().unwrap();
    let captures = tempfile::tempdir().unwrap();
    let env = direct_environment(workspace.path(), captures.path(), false).await;
    let tools = builtins();
    let shell = tools
        .iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let read = tools
        .iter()
        .find(|tool| tool.definition().name == "read")
        .unwrap();
    let text = shell
        .execute(
            json!({"command":"printf 'once\\n' >> counter; printf captured-value"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let reference = capture_reference(&text);
    assert_eq!(raw_capture(&reference)["stdout"], "captured-value");
    std::fs::remove_dir_all(reference.parent().unwrap()).unwrap();
    let error = read
        .execute(
            json!({"path":reference}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("unavailable or expired") && error.contains("not rerun"),
        "{error}"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("counter")).unwrap(),
        "once\n"
    );
}

#[tokio::test]
async fn timeout_and_cancellation_preserve_evidence_and_cleanup() {
    let workspace = tempfile::tempdir().unwrap();
    let captures = tempfile::tempdir().unwrap();
    let env = direct_environment(workspace.path(), captures.path(), false).await;
    let shell = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let error = shell
        .execute(
            json!({
                "command":"printf 'once\\n' >> counter; printf 'before-timeout\\n'; printf 'diagnostic\\n' >&2; sleep 10",
                "timeout_ms": 200
            }),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    for expected in [
        "command deadline exceeded",
        "process group terminated",
        "command was not retried",
        "Full output:",
        "before-timeout",
        "diagnostic",
    ] {
        assert!(error.contains(expected), "missing {expected}: {error}");
    }
    let full = error
        .split("Full output: ")
        .nth(1)
        .unwrap()
        .split(" (private")
        .next()
        .unwrap();
    assert!(full.starts_with(captures.path().to_str().unwrap()));
    assert!(
        std::fs::read_to_string(Path::new(full).join("stdout"))
            .unwrap()
            .contains("before-timeout")
    );
    assert!(
        std::fs::read_to_string(Path::new(full).join("stderr"))
            .unwrap()
            .contains("diagnostic")
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("counter")).unwrap(),
        "once\n"
    );
    let before = std::fs::read_dir(captures.path()).unwrap().count();
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let environment = env.clone();
    let running_shell = shell.clone();
    let running = tokio::spawn(async move {
        running_shell
            .execute(
                json!({
                    "command":"printf 'started\\n' > cancel-marker; sleep 10; printf 'forbidden\\n' > after-cancel"
                }),
                environment.as_ref(),
                token,
            )
            .await
    });
    let marker = workspace.path().join("cancel-marker");
    for _ in 0..200 {
        if marker.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(marker.exists(), "command did not start");
    cancel.cancel();
    let result = running.await.unwrap();
    assert!(
        matches!(result, Err(ExecutionError::Cancelled)),
        "{result:?}"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!workspace.path().join("after-cancel").exists());
    assert_eq!(
        std::fs::read_dir(captures.path()).unwrap().count(),
        before,
        "cancelled execution must not add a capture or leave owned processes"
    );
}
