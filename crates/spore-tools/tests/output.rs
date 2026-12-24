use serde_json::{Value, json};
use spore_policy::{ExecutionOutput, Operation, fake::FakeEnvironment};
use spore_tools::builtins;
use tokio_util::sync::CancellationToken;

#[test]
fn bash_schema_has_a_300_second_default_and_points_long_commands_to_jobs() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let definition = tool.definition();
    assert_eq!(
        definition.parameters["properties"]["timeout_ms"]["maximum"],
        json!(spore_policy::MAX_SHELL_TIMEOUT_MS)
    );
    assert_eq!(
        definition.parameters["properties"]["timeout_ms"]["default"],
        json!(300_000)
    );
    assert!(definition.description.contains("300000 ms"));
    assert!(definition.description.contains("raw capture"));
    assert!(definition.description.contains("jobs"));
    assert!(tool.prompt_snippet().unwrap().contains("jobs"));
    assert!(definition.description.contains("Background"));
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
            "Use blocking jobs start for long-running work. Sleep-polling is not allowed."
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
async fn output_reduction_respects_explicit_false_and_complex_commands_capture_raw() {
    let original = (0..100)
        .map(|index| format!("test suite::case_{index} ... ok\n"))
        .collect::<String>();
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    for (command, enabled, reduced) in [
        ("cargo test", false, false),
        ("cd /app && cargo test", false, false),
        ("cd /app && cargo test", true, true),
        ("cd /app && cargo test && cargo build", true, false),
        ("cd /app && cargo test | cat", true, false),
        ("cargo test | cat", true, false),
        ("cargo test; cargo build", true, false),
        ("cargo test && cargo build", true, false),
        ("cargo test\ncargo build", true, false),
        ("jest test/hash.js", true, false),
        ("node script.js", true, false),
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
        assert!(text.contains("Private raw capture:"), "{command}");
        let reference = capture_path(&text);
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&reference).unwrap()).unwrap();
        assert_eq!(raw["stdout"], original, "{command}");
        assert_eq!(raw["stderr"], "", "{command}");
        assert_eq!(raw["exit_code"], 0, "{command}");
        assert_eq!(raw["truncated"], false, "{command}");
        assert_eq!(text.contains("Reduced "), reduced, "{command}");
        if reduced {
            assert!(!text.contains("case_99"), "{command}");
        } else {
            assert!(text.contains(&original), "{command}");
        }
        assert_eq!(env.operations().len(), 1, "{command}");
        assert!(
            matches!(&env.operations()[0], Operation::Shell { command: actual, .. } if actual == command),
            "{command}"
        );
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
    let reference = capture_path(&text);
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(reference).unwrap()).unwrap();
    assert_eq!(raw["stdout"], "x".repeat(65536));
    assert_eq!(raw["stderr"], "Full output: /output/private-log");
    assert_eq!(raw["truncated"], true);
}

#[tokio::test]
async fn plain_runner_captures_keep_dot_summaries_failures_and_large_stderr() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    for (command, code, stdout, stderr, expected) in [
        (
            "cd /app && npx mocha test/*.js --reporter dot",
            0,
            format!(
                "{}\n1000 passing (2s)\n2 pending\n",
                "  ․․․․․․․․․․\n".repeat(100)
            ),
            String::new(),
            "1000 passing",
        ),
        (
            "node_modules/.bin/mocha test/hash.js",
            1,
            format!(
                "AssertionError: missing field\n{}\n198 passing\n1 failing\n",
                "suite detail\n".repeat(1000)
            ),
            "backend warning\n".into(),
            "1 failing",
        ),
        (
            "go test ./...",
            0,
            "ok  example/pkg  0.004s\n".into(),
            String::new(),
            "ok  example/pkg",
        ),
        (
            "pytest -q",
            1,
            "FAILED test_x\nshort failure detail\n1 failed\n".into(),
            String::new(),
            "short failure detail",
        ),
        (
            "pytest -q",
            0,
            ".\n.\n2 passed in 0.01s\n".into(),
            String::new(),
            "2 passed in 0.01s",
        ),
        (
            "go test ./...",
            1,
            "FAIL example/pkg\n".into(),
            format!(
                "undefined: DefaultConfig\n{}\nFAIL compiler\n",
                "build detail\n".repeat(3000)
            ),
            "FAIL example/pkg",
        ),
        (
            "npx mocha test/hash.js",
            124,
            format!("{}\ndeadline exceeded\n", "waiting\n".repeat(1000)),
            String::new(),
            "deadline exceeded",
        ),
    ] {
        let env = FakeEnvironment::with_outputs(vec![ExecutionOutput {
            stdout: stdout.clone(),
            stderr: stderr.clone(),
            exit_code: code,
            truncated: false,
        }]);
        let result = tool
            .execute(json!({"command":command}), &env, CancellationToken::new())
            .await;
        let text = if code == 0 {
            result.unwrap()
        } else {
            result.unwrap_err().to_string()
        };
        assert!(text.contains(expected), "{text}");
        assert!(text.contains(&format!("exit_code: {code}")), "{text}");
        assert!(text.len() < 48 * 1024, "{}", text.len());
        let reference = text
            .split("Private raw capture: ")
            .nth(1)
            .unwrap()
            .split(". Retained")
            .next()
            .unwrap();
        let raw: Value = serde_json::from_slice(&std::fs::read(reference).unwrap()).unwrap();
        assert_eq!(raw["stdout"], stdout);
        assert_eq!(raw["stderr"], stderr);
        assert_eq!(raw["exit_code"], code);
        assert_eq!(raw["truncated"], false);
        assert_eq!(env.operations().len(), 1);
        std::fs::remove_dir_all(std::path::Path::new(reference).parent().unwrap()).unwrap();
    }
}

#[tokio::test]
async fn test_log_previews_are_small_and_recoverable_without_changing_other_output() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let stdout = (0..240)
        .map(|index| {
            if index == 120 {
                "warning: middle diagnostic must stay visible\n".to_owned()
            } else {
                format!("log {index}: {}\n", "fixture output ".repeat(3))
            }
        })
        .collect::<String>()
        + "TEST SUMMARY: 100 passed\n";
    for (command, exit_code, enabled, truncated, bounded) in [
        ("npx mocha test/hash.js", 0, true, false, true),
        ("npx mocha test/hash.js", 1, true, false, true),
        ("go test ./...", 0, true, false, true),
        ("pytest -q", 1, true, false, true),
        ("npm test", 0, true, false, true),
        ("cargo test", 0, true, false, true),
        ("git diff", 0, true, false, false),
        ("fixture", 0, true, false, false),
        ("npx mocha test/hash.js", 0, false, false, false),
        ("npx mocha test/hash.js", 0, true, true, false),
    ] {
        let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
            stdout: stdout.clone(),
            stderr: "stderr evidence\n".into(),
            exit_code,
            truncated,
        }]);
        let result = tool
            .execute(
                json!({"command":command,"reduce_output":enabled}),
                &environment,
                CancellationToken::new(),
            )
            .await;
        let text = match result {
            Ok(text) => {
                assert_eq!(exit_code, 0);
                text
            }
            Err(error) => {
                assert_eq!(exit_code, 1);
                error.to_string()
            }
        };
        assert!(text.contains(&format!("exit_code: {exit_code}")), "{text}");
        assert!(text.contains("stderr evidence"), "{text}");
        assert!(
            text.contains("middle diagnostic must stay visible"),
            "{text}"
        );
        assert!(text.contains("TEST SUMMARY: 100 passed"), "{text}");
        assert!(text.contains("Private raw capture:"), "{command}");
        let reference = capture_path(&text);
        let raw: Value = serde_json::from_slice(&std::fs::read(&reference).unwrap()).unwrap();
        assert_eq!(raw["stdout"], stdout);
        assert_eq!(raw["stderr"], "stderr evidence\n");
        assert_eq!(raw["exit_code"], exit_code);
        assert_eq!(raw["truncated"], truncated);
        if bounded {
            // Includes the tool envelope and stderr as well as the 8 KiB stdout budget.
            assert!(text.len() < 9 * 1024, "{command}: {} bytes", text.len());
            assert!(text.contains("lines omitted"), "{text}");
            assert!(text.contains("Reduced "), "{text}");
        } else {
            assert!(text.contains(&stdout), "{command}");
            assert!(!text.contains("Reduced "), "{command}");
        }
        assert_eq!(environment.operations().len(), 1);
        assert!(matches!(&environment.operations()[0],
            spore_policy::Operation::Shell { command: actual, .. } if actual == command));
    }
}

#[tokio::test]
async fn mocha_output_reduction_keeps_summaries_diagnostics_and_private_raw_evidence() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let stdout = (0..100)
        .map(|index| format!("  ✓ should preserve field {index}\n"))
        .collect::<String>()
        + "  100 passing (2s)\nwarning: inspect backend coverage\n";
    for command in [
        "mocha test/hash.js",
        "npx mocha test/hash.js --timeout 60000",
        "cd /app && npx --no-install mocha test/hash.js --timeout 60000",
    ] {
        for (exit_code, enabled) in [(0, true), (1, true), (0, false)] {
            let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
                stdout: stdout.clone(),
                stderr: "backend diagnostic\n".into(),
                exit_code,
                truncated: false,
            }]);
            let result = tool
                .execute(
                    json!({"command":command,"reduce_output":enabled}),
                    &environment,
                    CancellationToken::new(),
                )
                .await;
            let text = match result {
                Ok(text) => {
                    assert_eq!(exit_code, 0);
                    text
                }
                Err(error) => {
                    assert_eq!(exit_code, 1);
                    error.to_string()
                }
            };
            assert!(text.contains("100 passing (2s)"), "{text}");
            assert!(text.contains("warning: inspect backend coverage"), "{text}");
            assert!(text.contains("backend diagnostic"), "{text}");
            assert!(text.contains("Private raw capture:"), "{text}");
            let reference = capture_path(&text);
            let raw: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&reference).unwrap()).unwrap();
            assert_eq!(raw["stdout"], stdout);
            assert_eq!(raw["stderr"], "backend diagnostic\n");
            assert_eq!(raw["exit_code"], exit_code);
            assert_eq!(raw["truncated"], false);
            if exit_code == 0 && enabled {
                assert!(text.len() < stdout.len() / 2, "{text}");
                assert!(text.contains("Reduced "), "{text}");
            } else {
                assert!(text.contains(&stdout), "failures and opt-outs stay raw");
                assert!(!text.contains("Reduced "), "{text}");
            }
            assert!(matches!(&environment.operations()[0],
                spore_policy::Operation::Shell { command: actual, .. } if actual == command));
        }
    }
}

#[tokio::test]
async fn shell_status_separates_no_match_and_sigpipe_from_real_failures() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    for (command, exit_code, stderr, expected, ok) in [
        (
            "cd /app && grep needle file",
            1,
            "",
            "status: no_match",
            true,
        ),
        ("rg needle src", 1, "", "status: no_match", true),
        (
            "cd /app && grep -rn \"a\\|b\" src | head -30 && git log | head -5",
            1,
            "",
            "status: failed",
            false,
        ),
        (
            "cd /app && grep -rn needle src | head -30",
            1,
            "",
            "status: no_match",
            true,
        ),
        (
            "grep -rn needle src --include=*.js | tail -n 5 && grep x y",
            1,
            "",
            "status: no_match",
            true,
        ),
        ("grep needle f | sort", 1, "", "status: failed", false),
        ("grep needle f | head > out", 1, "", "status: failed", false),
        (
            "cd /app && grep needle file | head",
            141,
            "",
            "status: sigpipe",
            true,
        ),
        ("cd /app && pytest -q", 1, "", "status: failed", false),
        ("cd /app && true; false", 1, "", "status: failed", false),
        ("grep needle file && false", 1, "", "status: failed", false),
        ("grep needle file; false", 1, "", "status: failed", false),
        ("printf grep && false", 1, "", "status: failed", false),
        (
            "npx mocha test/hash.js --grep needle",
            1,
            "",
            "status: failed",
            false,
        ),
        (
            "cd /app && grep needle file",
            1,
            "cd: permission denied",
            "status: failed",
            false,
        ),
        (
            "grep needle file",
            2,
            "grep: invalid option",
            "status: failed",
            false,
        ),
        (
            "rg needle src",
            127,
            "rg: command not found",
            "status: failed",
            false,
        ),
    ] {
        let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
            stdout: String::new(),
            stderr: stderr.into(),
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

fn capture_path(text: &str) -> std::path::PathBuf {
    text.split("Private raw capture: ")
        .nth(1)
        .expect("private capture reference")
        .split(". Retained")
        .next()
        .expect("capture reference end")
        .into()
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
        // Readability probe, the command itself, then the receipt batch.
        let (start, end) = range.split_once('-').unwrap();
        let environment = FakeEnvironment::with_outputs(vec![
            output("[{}]", 0, false),
            output("", 0, false),
            output(
                &format!(r#"[{{"version":"{VERSION}","start":{start},"end":{end}}}]"#),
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
async fn multiple_shell_reads_use_one_probe_batch_and_one_receipt_batch() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let receipt = format!(
        r#"[{{"version":"{VERSION}","start":1,"end":2}},{{"version":"{VERSION}","start":3,"end":4}}]"#
    );
    let environment = FakeEnvironment::with_outputs(vec![
        output("[{},{}]", 0, false),
        output("", 0, false),
        output(&receipt, 0, false),
    ]);
    let text = tool
        .execute(
            json!({"command":"cat one && cat two"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(text.contains("recorded edit receipt for \"one\" Read-Range: 1-2"));
    assert!(text.contains("recorded edit receipt for \"two\" Read-Range: 3-4"));
    let operations = environment.operations();
    assert_eq!(operations.len(), 3, "constant operations for two reads");
    assert!(matches!(
        &operations[0],
        Operation::ReadBatch { requests }
            if requests.len() == 2
                && requests.iter().all(|request| request.offset == Some(1) && request.limit == Some(1))
    ));
    assert!(matches!(&operations[1], Operation::Shell { .. }));
    assert!(matches!(
        &operations[2],
        Operation::ReadBatch { requests }
            if requests.len() == 2
                && requests.iter().all(|request| request.offset == Some(1) && request.limit == Some(2000))
    ));
    environment.assert_finished().unwrap();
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
            let probe = format!("[{}]", vec!["{}"; expected.len()].join(","));
            let outputs = vec![
                output(&probe, 0, false),
                shell_output(&stdout, &stderr, 0, truncated),
            ];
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
                2,
                "one probe batch and one shell operation; truncated output triggers no receipt batch"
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
            output("[{}]", 0, false),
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
    assert!(text.contains("note: command exited 0."), "{text}");
    assert!(
        text.contains("Inspect runner summaries before claiming test success"),
        "{text}"
    );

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
    assert!(!text.contains("note: command exited 0."), "{text}");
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

#[tokio::test]
async fn quoted_search_status_stays_conservative() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    for (command, exit_code, stderr, expected, ok) in [
        ("grep \"needle\" file", 1, "", "status: no_match", true),
        (
            "grep -rn \"a\\|b\" src | head -30",
            1,
            "",
            "status: no_match",
            true,
        ),
        (
            "rg -n 'needle|other' src --glob '*.js' | tail -n 5",
            1,
            "",
            "status: no_match",
            true,
        ),
        (
            "cd /app && grep \"needle\" file | head -n 20",
            1,
            "",
            "status: no_match",
            true,
        ),
        (
            "grep \"needle\" file | head",
            141,
            "",
            "status: sigpipe",
            true,
        ),
        (
            "grep \"needle\" missing",
            1,
            "grep: missing: No such file or directory",
            "status: failed",
            false,
        ),
        (
            "grep --invalid \"needle\" file",
            2,
            "grep: unrecognized option",
            "status: failed",
            false,
        ),
        (
            "cd /missing && grep \"needle\" file",
            1,
            "bash: cd: /missing: No such file or directory",
            "status: failed",
            false,
        ),
        (
            "grep \"needle\" file | head > out",
            1,
            "",
            "status: failed",
            false,
        ),
        ("grep \"needle\" file | cat", 1, "", "status: failed", false),
        (
            "grep \"needle\" file && false",
            1,
            "",
            "status: failed",
            false,
        ),
        ("grep \"unterminated file", 1, "", "status: failed", false),
        ("grep $(echo needle) file", 1, "", "status: failed", false),
        (
            "npx mocha --grep \"needle\"",
            1,
            "",
            "status: failed",
            false,
        ),
        ("printf \"grep needle\"", 1, "", "status: failed", false),
        (
            "grep \"needle\" file",
            127,
            "grep: command not found",
            "status: failed",
            false,
        ),
        (
            "grep \"needle\" file",
            1,
            "grep: warning: something",
            "status: failed",
            false,
        ),
    ] {
        let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
            stdout: String::new(),
            stderr: stderr.into(),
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
