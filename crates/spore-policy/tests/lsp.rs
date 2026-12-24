use spore_policy::*;
use tokio_util::sync::CancellationToken;

fn operation(action: LspAction, mode: &str) -> Operation {
    request(action, mode, "", "")
}

fn request(action: LspAction, mode: &str, query: &str, new_name: &str) -> Operation {
    Operation::Lsp {
        path: "source.rs".into(),
        program: "/usr/bin/python3".into(),
        arguments: vec!["fixture.py".into(), mode.into()],
        language: "rust".into(),
        action,
        line: 0,
        character: 0,
        query: query.into(),
        new_name: new_name.into(),
    }
}

async fn direct(root: &std::path::Path) -> std::sync::Arc<dyn ExecutionEnvironment> {
    select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.into(),
            ..Default::default()
        })
        .await
        .unwrap()
}

fn source() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("fixture.py"),
        include_str!("../../../tests/fixtures/lsp_server.py"),
    )
    .unwrap();
    std::fs::write(root.path().join("source.rs"), "fn café() {}\n").unwrap();
    root
}

#[tokio::test]
async fn all_actions_sync_current_disk_and_close_the_server() {
    let root = source();
    let env = direct(root.path()).await;
    for action in [
        LspAction::Definition,
        LspAction::References,
        LspAction::Hover,
        LspAction::Symbols,
        LspAction::Diagnostics,
    ] {
        let output = env
            .execute(operation(action, "normal"), CancellationToken::new())
            .await
            .unwrap();
        let result: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
        assert_eq!(result["position_encoding"], "utf-16");
        match action {
            LspAction::Definition | LspAction::References => {
                assert!(
                    result["result"][0]["uri"]
                        .as_str()
                        .is_some_and(|uri| uri.starts_with("file://"))
                );
                assert!(result["result"][0]["range"].is_object());
            }
            LspAction::Hover => {
                assert_eq!(result["result"]["contents"]["value"], "fn café() {}\n");
            }
            LspAction::Symbols => {
                assert_eq!(result["result"][0]["name"], "symbol");
            }
            LspAction::Diagnostics => {
                assert!(result["result"]["items"].is_array());
            }
            _ => panic!("unexpected action in legacy action loop"),
        }
    }
    std::fs::write(root.path().join("source.rs"), "// changed\n").unwrap();
    let output = env
        .execute(
            operation(LspAction::Hover, "normal"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.stdout.contains("changed"));
    let output = env
        .execute(
            operation(LspAction::Diagnostics, "push"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
    assert!(result["result"].as_array().unwrap().is_empty());
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn malformed_frames_crashes_timeouts_and_cancellation_are_visible() {
    let root = source();
    let env = direct(root.path()).await;
    for mode in ["malformed", "oversized", "crash", "timeout"] {
        assert!(
            env.execute(operation(LspAction::Hover, mode), CancellationToken::new())
                .await
                .is_err(),
            "{mode}"
        );
    }
    let error = env
        .execute(
            operation(LspAction::Hover, "crash"),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("fixture startup failed"));
    assert!(std::error::Error::source(&error).is_some());
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let cancelled = async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        token.cancel();
    };
    let (result, _) = tokio::join!(
        env.execute(operation(LspAction::Hover, "timeout"), cancel),
        cancelled
    );
    assert!(matches!(result, Err(ExecutionError::Cancelled)));
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn server_count_and_positions_are_bounded() {
    let root = source();
    let env = direct(root.path()).await;
    let cancel = CancellationToken::new();
    let first = env.clone();
    let token = cancel.clone();
    let job = tokio::spawn(async move {
        first
            .execute(operation(LspAction::Hover, "timeout"), token)
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let error = env
        .execute(
            operation(LspAction::Hover, "normal"),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("busy"));
    cancel.cancel();
    assert!(job.await.unwrap().is_err());
    std::fs::write(root.path().join("source.rs"), "😀\n").unwrap();
    let mut request = operation(LspAction::Hover, "normal");
    if let Operation::Lsp { character, .. } = &mut request {
        *character = 1;
    }
    assert!(
        env.execute(request, CancellationToken::new())
            .await
            .is_err()
    );
    env.shutdown().await.unwrap();
}

fn advanced_source() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("fixture.py"),
        include_str!("fixtures/lsp_advanced.py"),
    )
    .unwrap();
    std::fs::write(root.path().join("source.rs"), "fn main() {}\n").unwrap();
    std::fs::write(root.path().join("nested.rs"), "fn nested() {}\n").unwrap();
    root
}

fn body(output: &str) -> serde_json::Value {
    serde_json::from_str(output).unwrap()
}

#[tokio::test]
async fn advanced_actions_use_the_expected_method_and_parse_bounded_results() {
    let root = advanced_source();
    let env = direct(root.path()).await;
    let cases = [
        (
            LspAction::Implementation,
            "textDocument/implementation",
            "",
            "",
        ),
        (
            LspAction::TypeDefinition,
            "textDocument/typeDefinition",
            "",
            "",
        ),
        (
            LspAction::SignatureHelp,
            "textDocument/signatureHelp",
            "",
            "",
        ),
        (LspAction::Symbols, "textDocument/documentSymbol", "", ""),
        (LspAction::WorkspaceSymbols, "workspace/symbol", "main", ""),
        (LspAction::Formatting, "textDocument/formatting", "", ""),
        (LspAction::Rename, "textDocument/rename", "", "renamed"),
    ];
    for (action, expected_method, query, new_name) in cases {
        let output = env
            .execute(
                request(action, "normal", query, new_name),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let value = body(&output.stdout);
        assert_eq!(value["position_encoding"], "utf-16");
        assert!(value["action"].is_string(), "{expected_method}");
        match action {
            LspAction::Implementation | LspAction::TypeDefinition => {
                assert_eq!(value["result"].as_array().unwrap().len(), 1);
            }
            LspAction::SignatureHelp => {
                assert_eq!(value["result"]["signatures"].as_array().unwrap().len(), 1);
                assert!(!output.stdout.contains("\\u001b"));
                assert!(!output.stdout.contains("\\u0007"));
                assert!(
                    value["result"]["signatures"][0]["documentation"]["value"]
                        .as_str()
                        .unwrap()
                        .contains("control")
                );
            }
            LspAction::Symbols => {
                assert_eq!(value["action"], "document_symbols");
                assert_eq!(value["result"][0]["name"], "symbol0");
                assert_eq!(value["result"][0]["children"][0]["name"], "nested");
            }
            LspAction::WorkspaceSymbols => {
                assert_eq!(value["action"], "workspace_symbols");
                assert_eq!(value["query"], "main");
                assert_eq!(value["result"].as_array().unwrap().len(), 2);
                assert!(value.get("truncated").is_none());
            }
            LspAction::Formatting => {
                assert_eq!(value["result"].as_array().unwrap().len(), 2);
                assert_eq!(
                    std::fs::read_to_string(root.path().join("source.rs")).unwrap(),
                    "fn main() {}\n"
                );
            }
            LspAction::Rename => {
                assert_eq!(value["preview"], true);
                assert_eq!(value["result"]["preview"], true);
                assert_eq!(value["result"]["file_count"], 2);
                assert_eq!(value["result"]["edit_count"], 2);
                assert!(value["result"]["changes"]["source.rs"].is_array());
                assert!(value["result"]["changes"]["nested.rs"].is_array());
                assert!(!output.stdout.contains(root.path().to_str().unwrap()));
                assert_eq!(
                    std::fs::read_to_string(root.path().join("source.rs")).unwrap(),
                    "fn main() {}\n"
                );
            }
            _ => panic!("unexpected advanced action"),
        }
    }
    let methods = std::fs::read_to_string(root.path().join("lsp-requests.log")).unwrap();
    let methods = methods.lines().collect::<Vec<_>>();
    assert_eq!(methods, cases.iter().map(|case| case.1).collect::<Vec<_>>());
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn workspace_symbols_queries_and_results_are_bounded() {
    let root = advanced_source();
    let env = direct(root.path()).await;
    let output = env
        .execute(
            request(LspAction::WorkspaceSymbols, "normal", "many", ""),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let value = body(&output.stdout);
    assert_eq!(value["result"].as_array().unwrap().len(), 200);
    assert_eq!(value["truncated"], true);
    assert!(output.stdout.len() < 48_000);
    for query in ["", " padded", "line\nbreak", "bell\u{7}"] {
        assert!(
            env.execute(
                request(LspAction::WorkspaceSymbols, "normal", query, ""),
                CancellationToken::new(),
            )
            .await
            .is_err(),
            "{query:?}"
        );
    }
    let long = "x".repeat(257);
    assert!(
        env.execute(
            request(LspAction::WorkspaceSymbols, "normal", &long, ""),
            CancellationToken::new(),
        )
        .await
        .is_err()
    );
    assert!(
        env.execute(
            request(LspAction::WorkspaceSymbols, "normal", "main", "unused"),
            CancellationToken::new(),
        )
        .await
        .is_err()
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn formatting_returns_edits_without_writing_and_rejects_oversized_output() {
    let root = advanced_source();
    let env = direct(root.path()).await;
    let output = env
        .execute(
            request(LspAction::Formatting, "normal", "", ""),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let value = body(&output.stdout);
    assert_eq!(value["result"][0]["newText"], "formatted\n");
    assert_eq!(
        std::fs::read_to_string(root.path().join("source.rs")).unwrap(),
        "fn main() {}\n"
    );
    std::fs::write(root.path().join("source.rs"), "// MANY_FORMAT\n").unwrap();
    assert!(
        env.execute(
            request(LspAction::Formatting, "normal", "", ""),
            CancellationToken::new(),
        )
        .await
        .is_err()
    );
    std::fs::write(root.path().join("source.rs"), "// MANY_SYMBOLS\n").unwrap();
    assert!(
        env.execute(
            request(LspAction::Symbols, "normal", "", ""),
            CancellationToken::new(),
        )
        .await
        .is_err()
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn rename_preview_accepts_only_bounded_in_workspace_edits() {
    let root = advanced_source();
    let env = direct(root.path()).await;
    let output = env
        .execute(
            request(LspAction::Rename, "normal", "", "renamed"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let value = body(&output.stdout);
    assert_eq!(value["result"]["preview"], true);
    assert_eq!(value["result"]["file_count"], 2);
    assert_eq!(value["result"]["edit_count"], 2);
    assert!(value["result"]["changes"]["source.rs"].is_array());
    assert!(!output.stdout.contains(root.path().to_str().unwrap()));
    assert_eq!(
        std::fs::read_to_string(root.path().join("source.rs")).unwrap(),
        "fn main() {}\n"
    );

    let output = env
        .execute(
            request(LspAction::Rename, "normal", "", "doc_changes"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let value = body(&output.stdout);
    assert_eq!(value["result"]["file_count"], 2);
    assert!(value["result"]["changes"]["nested.rs"].is_array());

    let output = env
        .execute(
            request(LspAction::Rename, "normal", "", "empty"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let value = body(&output.stdout);
    assert_eq!(value["result"]["file_count"], 0);
    assert_eq!(value["result"]["edit_count"], 0);

    let long_name = "x".repeat(257);
    for new_name in [
        "",
        " padded",
        "line\nbreak",
        "bell\u{7}",
        long_name.as_str(),
    ] {
        assert!(
            env.execute(
                request(LspAction::Rename, "normal", "", new_name),
                CancellationToken::new(),
            )
            .await
            .is_err(),
            "{new_name:?}"
        );
    }
    for new_name in [
        "traversal",
        "absolute",
        "many_files",
        "many_edits",
        "both",
        "bad_shape",
        "resource",
    ] {
        assert!(
            env.execute(
                request(LspAction::Rename, "normal", "", new_name),
                CancellationToken::new(),
            )
            .await
            .is_err(),
            "{new_name}"
        );
    }
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("outside.rs"), "secret\n").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("outside.rs"),
            root.path().join("link.rs"),
        )
        .unwrap();
        assert!(
            env.execute(
                request(LspAction::Rename, "normal", "", "symlink"),
                CancellationToken::new(),
            )
            .await
            .is_err()
        );
    }
    assert!(
        env.execute(
            request(LspAction::WorkspaceSymbols, "normal", "main", "renamed"),
            CancellationToken::new(),
        )
        .await
        .is_err()
    );
    // A rejected preview still releases the server slot and leaves disk untouched.
    env.execute(
        request(LspAction::Rename, "normal", "", "renamed"),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("source.rs")).unwrap(),
        "fn main() {}\n"
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelled_rename_cleans_up_and_allows_a_following_request() {
    let root = advanced_source();
    let env = direct(root.path()).await;
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    // Cancel only once the server has logged the rename, so the request is
    // genuinely in flight. A fixed sleep can expire during server startup, and
    // then the cancelled request never reaches the server.
    let log = root.path().join("lsp-requests.log");
    let cancelled = async move {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while tokio::time::Instant::now() < deadline {
            if std::fs::read_to_string(&log).is_ok_and(|text| text.contains("textDocument/rename"))
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        token.cancel();
    };
    let (result, _) = tokio::join!(
        env.execute(
            request(LspAction::Rename, "request_timeout", "", "renamed"),
            cancel
        ),
        cancelled
    );
    assert!(matches!(result, Err(ExecutionError::Cancelled)));
    let output = env
        .execute(
            request(LspAction::Rename, "normal", "", "renamed"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(body(&output.stdout)["result"]["preview"], true);
    let methods = std::fs::read_to_string(root.path().join("lsp-requests.log")).unwrap();
    assert_eq!(
        methods.lines().collect::<Vec<_>>(),
        ["textDocument/rename", "textDocument/rename"]
    );
    env.shutdown().await.unwrap();
}

#[cfg(all(unix, feature = "sandbox-tests"))]
#[tokio::test]
async fn lsp_uses_bubblewrap_paths_and_isolation() {
    let root = source();
    let backend = bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let env = backend
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            operation(LspAction::Hover, "normal"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        output.stdout.contains("fn café() {}"),
        "stdout: {}",
        output.stdout
    );
    let mut request = operation(LspAction::Hover, "normal");
    if let Operation::Lsp { path, .. } = &mut request {
        *path = "/etc/shadow".into();
    }
    assert!(
        env.execute(request, CancellationToken::new())
            .await
            .is_err()
    );
    env.shutdown().await.unwrap();
}

async fn hover_in(
    root: &std::path::Path,
    mode: &str,
) -> (
    Result<ExecutionOutput, ExecutionError>,
    std::sync::Arc<dyn ExecutionEnvironment>,
) {
    let env = direct(root).await;
    let result = env
        .execute(operation(LspAction::Hover, mode), CancellationToken::new())
        .await;
    (result, env)
}

const EXCERPT_LIMIT: usize = 16_385;

#[tokio::test]
async fn stderr_of_exactly_16_kib_is_kept_whole() {
    let root = advanced_source();
    let (result, env) = hover_in(root.path(), "chatty:16384").await;
    assert_eq!(result.unwrap().stderr.len(), 16_384);
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn stderr_one_byte_over_the_limit_is_bounded_and_the_response_arrives() {
    let root = advanced_source();
    let (result, env) = hover_in(root.path(), "chatty:16385").await;
    let output = result.unwrap();
    assert!(output.stderr.len() <= EXCERPT_LIMIT);
    assert!(output.stderr.len() >= 16_384);
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn ten_mib_of_stderr_does_not_break_the_server_and_the_excerpt_stays_bounded() {
    let root = advanced_source();
    let (result, env) = hover_in(root.path(), "chatty:10485760").await;
    let output = result.unwrap();
    assert!(output.stderr.len() <= EXCERPT_LIMIT);
    let written = std::fs::read_to_string(root.path().join("stderr-written.log")).unwrap();
    assert_eq!(written, "10485760", "the server must write all of its log");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn stderr_written_during_shutdown_does_not_fail_the_request() {
    let root = advanced_source();
    let (result, env) = hover_in(root.path(), "chatty_shutdown").await;
    let output = result.unwrap();
    assert!(output.stderr.len() <= EXCERPT_LIMIT);
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn stderr_that_is_not_utf8_becomes_lossy_text() {
    let root = advanced_source();
    let (result, env) = hover_in(root.path(), "bad_utf8").await;
    assert!(result.unwrap().stderr.contains('\u{fffd}'));
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn silent_stderr_gives_an_empty_excerpt() {
    let root = advanced_source();
    let (result, env) = hover_in(root.path(), "normal").await;
    assert_eq!(result.unwrap().stderr, "");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelling_while_the_server_logs_heavily_cleans_up() {
    let root = advanced_source();
    let env = direct(root.path()).await;
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let cancelled = async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        token.cancel();
    };
    let started = std::time::Instant::now();
    let (result, _) = tokio::join!(
        env.execute(operation(LspAction::Hover, "chatty_forever"), cancel),
        cancelled
    );
    assert!(matches!(result, Err(ExecutionError::Cancelled)));
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    let next = env
        .execute(
            operation(LspAction::Hover, "normal"),
            CancellationToken::new(),
        )
        .await;
    assert!(next.is_ok());
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_crash_after_logging_reports_the_excerpt() {
    let root = advanced_source();
    let (result, env) = hover_in(root.path(), "crash_logged").await;
    let error = result.unwrap_err();
    assert!(error.to_string().contains("fixture final words"), "{error}");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn stderr_that_never_closes_is_abandoned_within_the_cleanup_bound() {
    let root = advanced_source();
    let started = std::time::Instant::now();
    let (result, env) = hover_in(root.path(), "stderr_holder").await;
    assert!(result.is_ok());
    // The server stays reusable until the environment closes it.
    env.shutdown().await.unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
}

#[tokio::test]
async fn ten_edits_reuse_one_server_and_keep_external_changes_fresh() {
    let root = source();
    let env = direct(root.path()).await;
    for index in 0..10 {
        let text = format!("fn value_{index}() -> i32 {{ {index} }}\n");
        std::fs::write(root.path().join("source.rs"), &text).unwrap();
        let output = env
            .execute(
                operation(LspAction::Hover, "starts"),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
        assert_eq!(value["result"]["contents"]["value"], text);
    }
    let starts = std::fs::read_to_string(root.path().join("lsp-starts.log")).unwrap();
    assert_eq!(starts.lines().count(), 1);
    // A change made outside any tool is sent before the next request.
    std::fs::write(root.path().join("source.rs"), "// external edit\n").unwrap();
    let output = env
        .execute(
            operation(LspAction::Hover, "starts"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(value["result"]["contents"]["value"], "// external edit\n");
    let starts = std::fs::read_to_string(root.path().join("lsp-starts.log")).unwrap();
    assert_eq!(starts.lines().count(), 1);
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_crashed_server_restarts_once_with_a_warning() {
    let root = source();
    let env = direct(root.path()).await;
    let error = env
        .execute(
            operation(LspAction::Hover, "crash_once"),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("fixture crash once"), "{error}");
    let output = env
        .execute(
            operation(LspAction::Hover, "crash_once"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(value["result"]["contents"]["value"], "fn café() {}\n");
    assert!(output.stderr.contains("warning"), "{}", output.stderr);
    assert!(output.stderr.contains("restarted"), "{}", output.stderr);
    let starts = std::fs::read_to_string(root.path().join("lsp-starts.log")).unwrap();
    assert_eq!(starts.lines().count(), 2);
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_closes_the_reused_server() {
    let root = source();
    let env = direct(root.path()).await;
    env.execute(operation(LspAction::Hover, "pid"), CancellationToken::new())
        .await
        .unwrap();
    let pid = std::fs::read_to_string(root.path().join("lsp-pid.log"))
        .unwrap()
        .trim()
        .parse::<u32>()
        .unwrap();
    #[cfg(target_os = "linux")]
    assert!(std::path::Path::new("/proc").join(pid.to_string()).exists());
    env.shutdown().await.unwrap();
    #[cfg(target_os = "linux")]
    assert!(!std::path::Path::new("/proc").join(pid.to_string()).exists());
    let _ = pid;
}
