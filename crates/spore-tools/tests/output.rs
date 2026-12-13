use serde_json::json;
use spore_policy::{ExecutionOutput, fake::FakeEnvironment};
use spore_tools::builtins;
use tokio_util::sync::CancellationToken;

#[test]
fn bash_schema_has_an_optional_pi_timer_and_points_long_commands_to_jobs() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let definition = tool.definition();
    assert_eq!(
        definition.parameters["properties"]["timeout_ms"]["maximum"],
        json!(spore_policy::MAX_SHELL_TIMEOUT_MS)
    );
    assert!(
        definition.parameters["properties"]["timeout_ms"]
            .get("default")
            .is_none()
    );
    assert!(definition.description.contains("ripgrep"));
    assert!(definition.description.contains("when available"));
    assert!(definition.description.contains("jobs"));
    assert!(tool.prompt_snippet().unwrap().contains("jobs"));
    assert!(definition.description.contains("background"));
}

#[tokio::test]
async fn shell_validation_names_the_failed_field() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let environment = FakeEnvironment::with_outputs(vec![]);
    let timeout = tool
        .execute(
            json!({"command":"true","timeout_ms":spore_policy::MAX_SHELL_TIMEOUT_MS + 1}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(timeout.contains("between 1 and 2147483647"), "{timeout}");
    let empty = tool
        .execute(
            json!({"command":""}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(empty.contains("must not be empty"), "{empty}");
    let polling = tool
        .execute(
            json!({"command":"sleep 115; test -f .ouro/runs/x/.complete"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        polling.ends_with(
            "Long-running work must use jobs start + jobs wait; sleep-polling is not allowed."
        ),
        "{polling}"
    );
}

#[tokio::test]
async fn known_inspection_forms_are_lowered_without_a_shell() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let environment = FakeEnvironment::with_outputs(vec![
        ExecutionOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 0,
            truncated: false
        };
        2
    ]);
    tool.execute(
        json!({"command":"pwd"}),
        &environment,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(matches!(
        environment.operations()[0],
        spore_policy::Operation::Inspect { .. }
    ));
    tool.execute(
        json!({"command":"pwd; true"}),
        &environment,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(matches!(
        environment.operations()[1],
        spore_policy::Operation::Shell { .. }
    ));
}

#[tokio::test]
async fn output_reduction_respects_explicit_false_and_complex_commands_stay_raw() {
    let original = (0..100)
        .map(|index| format!("test suite::case_{index} ... ok\n"))
        .collect::<String>();
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    for (command, enabled, reduced) in [
        ("cargo test", false, false),
        ("cargo test | cat", true, false),
        ("cargo test; cargo build", true, false),
        ("cargo test && cargo build", true, false),
        ("cargo test\ncargo build", true, false),
        ("cargo test --workspace --locked --offline", true, true),
        (
            "cargo test -p spore-tools --test output filter -- --nocapture",
            true,
            true,
        ),
        ("cargo test", true, true),
    ] {
        let env = FakeEnvironment::with_outputs(vec![ExecutionOutput {
            stdout: original.clone(),
            stderr: String::new(),
            exit_code: 0,
            truncated: false,
        }]);
        let text = tool
            .execute(
                json!({"command":command,"reduce_output":enabled}),
                &env,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(text.contains("Private raw capture:"), reduced, "{command}");
        if reduced {
            let reference = text
                .split("Private raw capture: ")
                .nth(1)
                .unwrap()
                .split(". Retained")
                .next()
                .unwrap();
            let raw: serde_json::Value =
                serde_json::from_slice(&std::fs::read(reference).unwrap()).unwrap();
            assert_eq!(raw["stdout"], original);
            std::fs::remove_dir_all(std::path::Path::new(reference).parent().unwrap()).unwrap();
            assert!(std::fs::read(reference).is_err());
        } else {
            assert!(text.contains(&original));
        }
    }
}

#[tokio::test]
async fn single_cargo_build_commands_reduce_progress_and_keep_diagnostics() {
    let original = (0..100)
        .map(|index| format!("   Compiling crate_{index} v0.1.0\n"))
        .collect::<String>()
        + "warning: keep this diagnostic\n  --> src/lib.rs:1:1\n    Finished `dev` profile target(s) in 1.0s\n";
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    for command in [
        "cargo build --workspace --locked --offline",
        "cargo check -p spore-tools",
        "cargo clippy --workspace --all-targets -- -D warnings",
    ] {
        let env = FakeEnvironment::with_outputs(vec![ExecutionOutput {
            stdout: original.clone(),
            stderr: "warning: keep stderr".into(),
            exit_code: 0,
            truncated: false,
        }]);
        let text = tool
            .execute(
                json!({"command":command,"reduce_output":true}),
                &env,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(text.contains("Private raw capture:"), "{command}");
        assert!(!text.contains("crate_99"), "{command}");
        assert!(text.contains("warning: keep this diagnostic"), "{command}");
        assert!(text.contains("warning: keep stderr"), "{command}");
        assert!(text.contains("Finished"), "{command}");
        assert!(text.contains("exit_code: 0"), "{command}");
        let reference = text
            .split("Private raw capture: ")
            .nth(1)
            .unwrap()
            .split(". Retained")
            .next()
            .unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(reference).unwrap()).unwrap();
        assert_eq!(raw["stdout"], original);
        assert_eq!(raw["stderr"], "warning: keep stderr");
        std::fs::remove_dir_all(std::path::Path::new(reference).parent().unwrap()).unwrap();
    }
}

#[tokio::test]
async fn recovery_location_survives_the_agent_result_budget() {
    let env = FakeEnvironment::with_outputs(vec![ExecutionOutput {
        stdout: "x".repeat(65536),
        stderr: "Full output: /output/private-log".into(),
        exit_code: 0,
        truncated: true,
    }]);
    let tool = builtins()
        .into_iter()
        .find(|t| t.definition().name == "bash")
        .unwrap();
    let text = tool
        .execute(json!({"command":"fixture"}), &env, CancellationToken::new())
        .await
        .unwrap();
    assert!(text.len() <= 65536);
    assert!(text.contains("/output/private-log"));
}

#[tokio::test]
async fn shell_status_separates_no_match_and_sigpipe_from_real_failures() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    for (command, exit_code, expected, ok) in [
        ("cd /app && grep needle file", 1, "status: no_match", true),
        (
            "cd /app && grep needle file | head",
            141,
            "status: sigpipe",
            true,
        ),
        ("cd /app && pytest -q", 1, "status: failed", false),
        ("cd /app && true; false", 1, "status: failed", false),
    ] {
        let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code,
            truncated: false,
        }]);
        let result = tool
            .execute(
                json!({"command":command}),
                &environment,
                CancellationToken::new(),
            )
            .await;
        match (ok, result) {
            (true, Ok(text)) => assert!(text.contains(expected), "{command}: {text}"),
            (false, Err(error)) => {
                let text = error.to_string();
                assert!(text.contains(expected), "{command}: {text}");
            }
            (true, Err(error)) => panic!("{command} should succeed: {error}"),
            (false, Ok(text)) => panic!("{command} should fail: {text}"),
        }
    }
}

#[tokio::test]
async fn no_match_and_sigpipe_include_actionable_notes() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let environment = FakeEnvironment::with_outputs(vec![
        ExecutionOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 1,
            truncated: false,
        },
        ExecutionOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 141,
            truncated: false,
        },
        ExecutionOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 1,
            truncated: false,
        },
    ]);
    let no_match = tool
        .execute(
            json!({"command":"grep missing file"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(no_match.contains("exit status 1 is a normal search result"));
    let sigpipe = tool
        .execute(
            json!({"command":"grep x file | head"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(sigpipe.contains("pipeline reader exited early"));
    let compound = tool
        .execute(
            json!({"command":"true; false"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(compound.contains("compound shell"));
}

#[tokio::test]
async fn a_failed_pipeline_names_the_failing_output_and_the_stage_rule() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
        stdout: "test result: FAILED. 79 passed; 1 failed\n".into(),
        stderr: String::new(),
        exit_code: 101,
        truncated: false,
    }]);
    let error = tool
        .execute(
            json!({"command":"cargo test | grep FAILED | head -6"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("failure: exit 101 · test result: FAILED"),
        "{error}"
    );
    assert!(error.contains("rightmost failing stage"), "{error}");
    assert!(!error.contains("final or short-circuited"), "{error}");
}

#[tokio::test]
async fn a_failed_command_shows_the_error_line_before_the_output() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
        stdout: String::new(),
        stderr: "bash: cd: /nope: No such file or directory\n".into(),
        exit_code: 1,
        truncated: false,
    }]);
    let error = tool
        .execute(
            json!({"command":"cd /nope; ls"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("failure: exit 1 · bash: cd: /nope: No such file or directory"),
        "{error}"
    );
    assert!(error.contains("compound shell"), "{error}");
}

#[tokio::test]
async fn long_bash_output_keeps_the_tail_and_marks_the_omission() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
        stdout: format!("{}THE_END", "x".repeat(60_000)),
        stderr: String::new(),
        exit_code: 0,
        truncated: false,
    }]);
    let text = tool
        .execute(
            json!({"command":"fixture"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(text.contains("THE_END"), "{text:.200}");
    assert!(text.contains("truncated: true"), "{text:.200}");
    assert!(text.ends_with("THE_END"));
    assert!(text.len() <= 50 * 1024 + 1024);
}

#[tokio::test]
async fn recognized_test_commands_reduce_by_default() {
    let original = (0..100)
        .map(|index| format!("test suite::case_{index} ... ok\n"))
        .collect::<String>();
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
        stdout: original.clone(),
        stderr: String::new(),
        exit_code: 0,
        truncated: false,
    }]);
    let text = tool
        .execute(
            json!({"command":"cargo test --workspace"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(text.contains("Private raw capture:"), "{text}");
    let reference = text
        .split("Private raw capture: ")
        .nth(1)
        .unwrap()
        .split(". Retained")
        .next()
        .unwrap();
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(reference).unwrap()).unwrap();
    assert_eq!(raw["stdout"], original);
    std::fs::remove_dir_all(std::path::Path::new(reference).parent().unwrap()).unwrap();
}

const VERSION: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn output(stdout: &str, exit_code: i32, truncated: bool) -> ExecutionOutput {
    ExecutionOutput {
        stdout: stdout.into(),
        stderr: String::new(),
        exit_code,
        truncated,
    }
}

#[tokio::test]
async fn complete_shell_file_reads_record_a_receipt() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    for (command, range) in [("sed -n '1,5p' file", "1-5"), ("cat file", "1-3")] {
        // Readability probe, the command itself, then the receipt read.
        let environment = FakeEnvironment::with_outputs(vec![
            output("", 0, false),
            output("", 0, false),
            output(
                &format!("Version: {VERSION}\nRead-Range: {range}\n"),
                0,
                false,
            ),
        ]);
        let text = tool
            .execute(
                json!({"command":command}),
                &environment,
                CancellationToken::new(),
            )
            .await
            .expect("a complete simple read runs");
        assert!(
            text.contains(&format!(
                "recorded edit receipt for \"file\" Read-Range: {range}"
            )),
            "{command}: {text}"
        );
        assert!(
            !text.contains("shell file reads do not create edit receipts"),
            "{command}: {text}"
        );
        environment.assert_finished().unwrap();
    }
}

#[tokio::test]
async fn truncated_shell_file_reads_keep_success_output_and_exact_read_calls() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    for (command, expected) in [
        (
            "cat file",
            vec![json!({"path":"file","offset":1,"limit":2000})],
        ),
        (
            "cd /app && sed -n '700,750p' lib/ansible/module_utils/basic.py && echo '---' && sed -n '2005,2050p' lib/ansible/module_utils/basic.py",
            vec![
                json!({"path":"/app/lib/ansible/module_utils/basic.py","offset":700,"limit":51}),
                json!({"path":"/app/lib/ansible/module_utils/basic.py","offset":2005,"limit":46}),
            ],
        ),
    ] {
        for (stdout, stderr, truncated) in [
            (
                "VISIBLE-SHELL-OUTPUT".into(),
                "Full output: /private/raw-capture (private directory)".into(),
                true,
            ),
            (
                format!("{}VISIBLE-SHELL-OUTPUT", "x".repeat(51_201)),
                "Full output: /private/raw-capture (private directory)".into(),
                false,
            ),
            (
                "VISIBLE-SHELL-OUTPUT".into(),
                format!(
                    "{}\nFull output: /private/raw-capture (private directory)",
                    "x".repeat(51_201)
                ),
                false,
            ),
        ] {
            let mut outputs = vec![output("", 0, false); expected.len()];
            outputs.push(shell_output(&stdout, &stderr, 0, truncated));
            let environment = FakeEnvironment::with_outputs(outputs);
            let text = tool
                .execute(
                    json!({"command":command}),
                    &environment,
                    CancellationToken::new(),
                )
                .await
                .expect("a successful truncated read remains successful");
            for expected in [
                "status: ok",
                "exit_code: 0",
                "truncated: true",
                "VISIBLE-SHELL-OUTPUT",
                "Full output: /private/raw-capture",
                "no edit receipts were recorded",
                "preserve offset and limit",
            ] {
                assert!(text.contains(expected), "missing {expected}: {text}");
            }
            assert!(!text.contains("execution denied"));
            assert!(!text.contains("note: recorded edit receipt"));
            let arguments: Vec<serde_json::Value> = text
                .lines()
                .filter(|line| line.starts_with("  {"))
                .map(|line| serde_json::from_str(line.trim()).expect("valid read arguments"))
                .collect();
            assert_eq!(arguments, expected);
            assert_eq!(
                environment.operations().len(),
                expected.len() + 1,
                "truncated output must not trigger receipt reads"
            );
            environment.assert_finished().unwrap();
        }
    }
}

#[tokio::test]
async fn failed_shell_file_reads_remain_errors_without_recording_receipts() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    for truncated in [false, true] {
        let environment = FakeEnvironment::with_outputs(vec![
            output("", 0, false),
            shell_output("partial output", "read failed", 2, truncated),
        ]);
        let error = tool
            .execute(
                json!({"command":"cat file"}),
                &environment,
                CancellationToken::new(),
            )
            .await
            .expect_err("nonzero exits must remain tool errors")
            .to_string();
        assert!(error.contains("status: failed"), "{error}");
        assert!(error.contains("exit_code: 2"), "{error}");
        assert!(error.contains("partial output"), "{error}");
        assert!(error.contains("read failed"), "{error}");
        assert!(!error.contains("recorded edit receipt"), "{error}");
        assert_eq!(environment.operations().len(), 2);
        environment.assert_finished().unwrap();
    }
}

#[tokio::test]
async fn other_shell_commands_keep_their_prior_behavior() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    for (command, hint) in [
        ("head -n 20 file", true),
        ("pytest | tail -20", false),
        ("grep needle file", false),
    ] {
        let environment = FakeEnvironment::with_outputs(vec![output("", 0, false)]);
        let text = tool
            .execute(
                json!({"command":command}),
                &environment,
                CancellationToken::new(),
            )
            .await
            .expect("pipeline, search, and hint-only reads run");
        assert_eq!(
            text.contains("shell file reads do not create edit receipts"),
            hint,
            "{command}: {text}"
        );
        assert!(!text.contains("recorded edit receipt"), "{command}: {text}");
    }
}

fn shell_output(stdout: &str, stderr: &str, exit_code: i32, truncated: bool) -> ExecutionOutput {
    ExecutionOutput {
        stdout: stdout.into(),
        stderr: stderr.into(),
        exit_code,
        truncated,
    }
}

async fn render_shell_output(output: ExecutionOutput) -> String {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let environment = FakeEnvironment::with_outputs(vec![output]);
    tool.execute(
        json!({"command":"fixture"}),
        &environment,
        CancellationToken::new(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn empty_streams_omit_truncated_and_section_headers() {
    let text = render_shell_output(shell_output("", "", 0, false)).await;
    assert!(text.contains("exit_code: 0"), "{text}");
    assert!(!text.contains("truncated:"), "{text}");
    assert!(!text.contains("stderr:"), "{text}");
    assert!(!text.contains("stdout:"), "{text}");
}

#[tokio::test]
async fn truncated_is_rendered_only_when_true() {
    let text = render_shell_output(shell_output("", "", 0, true)).await;
    assert!(text.contains("truncated: true"), "{text}");
}

#[tokio::test]
async fn stderr_only_output_omits_the_stdout_header() {
    let text = render_shell_output(shell_output("", "warning: keep stderr", 0, false)).await;
    assert!(text.contains("stderr:\nwarning: keep stderr"), "{text}");
    assert!(!text.contains("stdout:"), "{text}");
}

#[tokio::test]
async fn stdout_only_output_omits_the_stderr_header() {
    let text = render_shell_output(shell_output("visible stdout", "", 0, false)).await;
    assert!(text.contains("stdout:\nvisible stdout"), "{text}");
    assert!(!text.contains("stderr:"), "{text}");
}

#[tokio::test]
async fn both_streams_are_separated_even_without_a_trailing_stderr_newline() {
    let text = render_shell_output(shell_output("stdout body", "stderr body", 0, false)).await;
    assert!(
        text.contains("stderr:\nstderr body\nstdout:\nstdout body"),
        "{text}"
    );
}

#[tokio::test]
async fn successful_checks_note_that_optional_work_can_be_a_follow_up() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let environment = FakeEnvironment::with_outputs(vec![output("1 passed", 0, false)]);
    let text = tool
        .execute(
            json!({"command":"cargo test -q"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(text.contains("note: check passed."), "{text}");

    let environment = FakeEnvironment::with_outputs(vec![output("1 failed", 1, false)]);
    let text = tool
        .execute(
            json!({"command":"cargo test -q"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .expect_err("a failed check is an error")
        .to_string();
    assert!(!text.contains("note: check passed."), "{text}");
}

/// SBX-05 E3: zero and a negative number get a message that names the range.
#[tokio::test]
async fn sbx05_the_shell_names_its_range_for_zero_and_negative_timeouts() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let environment = FakeEnvironment::with_outputs(vec![]);
    for value in [json!(0), json!(-1), json!(i64::MIN)] {
        let text = tool
            .execute(
                json!({"command":"true","timeout_ms":value}),
                &environment,
                CancellationToken::new(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(text.contains("between 1 and 2147483647"), "{value}: {text}");
    }
}
