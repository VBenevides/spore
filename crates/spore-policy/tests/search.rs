use serde_json::Value;
use spore_policy::*;
use tokio_util::sync::CancellationToken;

fn request(kind: SearchKind, query: &str, limit: usize, exclude: Vec<String>) -> Operation {
    Operation::Search {
        path: ".".into(),
        query: query.into(),
        kind,
        limit,
        exclude,
        regex: false,
        case_insensitive: false,
    }
}

fn regex_request(query: &str, case_insensitive: bool) -> Operation {
    Operation::Search {
        path: ".".into(),
        query: query.into(),
        kind: SearchKind::Text,
        limit: 100,
        exclude: Vec::new(),
        regex: true,
        case_insensitive,
    }
}

fn matching_lines(output: &str) -> Vec<u64> {
    let result: Value = serde_json::from_str(output).unwrap();
    result["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|matched| matched["line"].as_u64().unwrap())
        .collect()
}

async fn environment(root: &std::path::Path) -> std::sync::Arc<dyn ExecutionEnvironment> {
    select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.into(),
            ..Default::default()
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn modes_exclusions_and_result_limits_are_explicit() {
    let root = tempfile::tempdir().unwrap();
    for directory in [
        "src",
        "generated",
        "target",
        "node_modules",
        ".git",
        ".agent-work",
    ] {
        std::fs::create_dir(root.path().join(directory)).unwrap();
        std::fs::write(
            root.path().join(directory).join("example.rs"),
            "fn café() {}\n// café\n",
        )
        .unwrap();
    }
    let env = environment(root.path()).await;
    let output = env
        .execute(
            request(
                SearchKind::Declarations,
                "café",
                100,
                vec!["generated".into()],
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(result["backend"], "builtin");
    assert_eq!(result["matching"], "declaration_prefix_heuristic");
    assert_eq!(result["matches"].as_array().unwrap().len(), 1);
    assert_eq!(result["matches"][0]["path"], "src/example.rs");
    assert_eq!(result["matches"][0]["line"], 1);
    assert!(!output.truncated);
    let output = env
        .execute(
            request(SearchKind::Text, "café", 1, vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(result["matches"].as_array().unwrap().len(), 1);
    assert_eq!(result["stop_reason"], "result_limit");
    assert!(output.truncated);
    let output = env
        .execute(
            request(SearchKind::Files, "example", 100, vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(result["matches"].as_array().unwrap().len(), 2);
    assert!(result["matches"][0].get("line").is_none());
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_arguments_cancellation_and_shutdown_are_denied() {
    let root = tempfile::tempdir().unwrap();
    let env = environment(root.path()).await;
    for operation in [
        request(SearchKind::Text, "", 10, vec![]),
        request(SearchKind::Text, "x", 0, vec![]),
        request(SearchKind::Text, "x", 201, vec![]),
        request(SearchKind::Text, "x", 10, vec!["../escape".into()]),
        Operation::Search {
            path: "missing".into(),
            query: "x".into(),
            kind: SearchKind::Text,
            limit: 10,
            exclude: vec![],
            regex: false,
            case_insensitive: false,
        },
    ] {
        assert!(
            env.execute(operation, CancellationToken::new())
                .await
                .is_err()
        );
    }
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        env.execute(request(SearchKind::Text, "x", 10, vec![]), cancel)
            .await,
        Err(ExecutionError::Cancelled)
    ));
    env.shutdown().await.unwrap();
    assert!(
        env.execute(
            request(SearchKind::Files, "", 10, vec![]),
            CancellationToken::new()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn binary_large_files_and_long_output_are_bounded() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("binary"), b"needle\0").unwrap();
    std::fs::write(root.path().join("large"), vec![b'x'; 1_048_577]).unwrap();
    std::fs::write(root.path().join("utf8"), [0xff]).unwrap();
    std::fs::write(root.path().join("long"), "needle".repeat(10_000)).unwrap();
    let env = environment(root.path()).await;
    let output = env
        .execute(
            request(SearchKind::Text, "absent", 100, vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(result["skipped_files"], 3);
    assert!(result["matches"].as_array().unwrap().is_empty());
    let output = env
        .execute(
            request(SearchKind::Text, "needle", 100, vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(result["stop_reason"], "output_limit");
    assert!(output.stdout.len() < 41_000);
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn large_directory_scan_stops_at_the_entry_budget() {
    let root = tempfile::tempdir().unwrap();
    for index in 0..20_001 {
        std::fs::write(root.path().join(index.to_string()), "x").unwrap();
    }
    let env = environment(root.path()).await;
    let output = env
        .execute(
            request(SearchKind::Files, "", 200, vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert!(output.truncated);
    assert!(["entry_limit", "time_limit"].contains(&result["stop_reason"].as_str().unwrap()));
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn byte_and_depth_budgets_stop_work() {
    let root = tempfile::tempdir().unwrap();
    for index in 0..17 {
        std::fs::write(root.path().join(index.to_string()), vec![b'x'; 1_048_576]).unwrap();
    }
    let env = environment(root.path()).await;
    let output = env
        .execute(
            request(SearchKind::Text, "absent", 100, vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(result["stop_reason"], "byte_limit");
    env.shutdown().await.unwrap();

    let root = tempfile::tempdir().unwrap();
    let mut nested = root.path().to_path_buf();
    for _ in 0..65 {
        nested.push("child");
    }
    std::fs::create_dir_all(nested).unwrap();
    let env = environment(root.path()).await;
    let output = env
        .execute(
            request(SearchKind::Files, "", 100, vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(result["stop_reason"], "depth_limit");
    env.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_and_special_files_are_not_followed() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret"), "needle").unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join("escape")).unwrap();
    let fifo = std::ffi::CString::new(root.path().join("fifo").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let env = environment(root.path()).await;
    let output = env
        .execute(
            request(SearchKind::Text, "needle", 100, vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert!(result["matches"].as_array().unwrap().is_empty());
    assert_eq!(result["skipped_files"], 2);
    assert!(!output.stdout.contains(root.path().to_str().unwrap()));
    let output = env
        .execute(regex_request("needle", false), CancellationToken::new())
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert!(result["matches"].as_array().unwrap().is_empty());
    assert_eq!(result["skipped_files"], 2);
    assert!(!output.stdout.contains(root.path().to_str().unwrap()));
    let operation = Operation::Search {
        path: "escape".into(),
        query: "needle".into(),
        kind: SearchKind::Text,
        limit: 100,
        exclude: vec![],
        regex: false,
        case_insensitive: false,
    };
    assert!(
        env.execute(operation, CancellationToken::new())
            .await
            .is_err()
    );
    env.shutdown().await.unwrap();
}

#[cfg(all(unix, feature = "sandbox-tests"))]
#[tokio::test]
async fn bubblewrap_search_keeps_masks_and_reference_translation() {
    let root = tempfile::tempdir().unwrap();
    let reference = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("code.rs"), "fn needle() {}\n").unwrap();
    std::fs::write(root.path().join(".env"), "needle secret").unwrap();
    std::fs::write(reference.path().join("reference.rs"), "needle reference").unwrap();
    let backend = bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let env = backend
        .create(ExecutionProfile {
            workspace: root.path().into(),
            read_only_roots: vec![reference.path().into()],
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            request(SearchKind::Text, "needle", 100, vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(result["matches"].as_array().unwrap().len(), 1);
    assert!(!output.stdout.contains("secret"));
    let operation = Operation::Search {
        path: reference.path().display().to_string(),
        query: "needle".into(),
        kind: SearchKind::Text,
        limit: 100,
        exclude: vec![],
        regex: false,
        case_insensitive: false,
    };
    let output = env
        .execute(operation, CancellationToken::new())
        .await
        .unwrap();
    assert!(output.stdout.contains("reference.rs"));
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn literal_search_keeps_metacharacters_literal() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("text"), "a.*b\naxxb\n").unwrap();
    let env = environment(root.path()).await;
    let output = env
        .execute(
            request(SearchKind::Text, "a.*b", 100, vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(matching_lines(&output.stdout), vec![1]);
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(result["matching"], "literal_substring");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn regex_anchors_and_case_insensitivity_apply_per_line() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("text.rs"),
        "alpha one\nBeta two\nALPHA three\nomega alpha\n",
    )
    .unwrap();
    let env = environment(root.path()).await;
    let output = env
        .execute(regex_request("^alpha", false), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(matching_lines(&output.stdout), vec![1]);
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(result["matching"], "regex_line");
    let output = env
        .execute(regex_request("^alpha", true), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(matching_lines(&output.stdout), vec![1, 3]);
    let output = env
        .execute(regex_request("alpha$", false), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(matching_lines(&output.stdout), vec![4]);
    let operation = Operation::Search {
        path: ".".into(),
        query: r"\.rs$".into(),
        kind: SearchKind::Files,
        limit: 100,
        exclude: vec![],
        regex: true,
        case_insensitive: false,
    };
    let output = env
        .execute(operation, CancellationToken::new())
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(result["matching"], "regex_path");
    assert_eq!(result["matches"][0]["path"], "text.rs");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_and_oversized_regexes_fail_without_echoing_the_pattern() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("text"), "needle\n").unwrap();
    let env = environment(root.path()).await;
    let error = env
        .execute(
            regex_request("secret_token(", false),
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("invalid search regex"));
    assert!(!error.contains("secret_token"));
    for pattern in [
        "a".repeat(1025),
        "a{1000000}".into(),
        "(a?){1000000}".into(),
    ] {
        assert!(
            env.execute(regex_request(&pattern, false), CancellationToken::new())
                .await
                .is_err()
        );
    }
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn regex_preview_and_output_are_bounded() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("long"),
        format!("{}needle{}\n", "x".repeat(5_000), "y".repeat(5_000)),
    )
    .unwrap();
    let mut wide = String::new();
    for _ in 0..200 {
        wide.push_str(&format!("{} needle\n", "z".repeat(500)));
    }
    std::fs::write(root.path().join("wide"), wide).unwrap();
    let env = environment(root.path()).await;
    let output = env
        .execute(regex_request("needle", false), CancellationToken::new())
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(result["stop_reason"], "output_limit");
    assert!(output.stdout.len() < 41_000);
    let long = result["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|matched| matched["path"] == "long")
        .unwrap();
    let preview = long["text"].as_str().unwrap();
    assert!(preview.contains("needle"));
    assert!(preview.len() < 600);
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn gitignore_ignore_files_negation_and_nested_rules_are_honored() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join(".git/info")).unwrap();
    std::fs::create_dir_all(root.path().join("sub")).unwrap();
    std::fs::create_dir_all(root.path().join("target")).unwrap();
    std::fs::write(root.path().join(".gitignore"), "ignored.txt\n*.log\n").unwrap();
    std::fs::write(root.path().join(".ignore"), "ignore-tool.txt\n").unwrap();
    std::fs::write(root.path().join(".git/info/exclude"), "info-excluded.txt\n").unwrap();
    std::fs::write(
        root.path().join("sub/.gitignore"),
        "*.log\n!keep.log\nlocal.txt\n",
    )
    .unwrap();
    for path in [
        "ignored.txt",
        "ignore-tool.txt",
        "info-excluded.txt",
        "keep.log",
        "visible.txt",
        ".hidden.txt",
        "sub/drop.log",
        "sub/keep.log",
        "sub/local.txt",
        "sub/visible.txt",
        "target/secret.txt",
    ] {
        std::fs::write(root.path().join(path), "needle\n").unwrap();
    }
    let env = environment(root.path()).await;
    let output = env
        .execute(
            request(SearchKind::Text, "needle", 100, vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    let paths = result["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|matched| matched["path"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        paths,
        vec![
            ".hidden.txt",
            "sub/keep.log",
            "sub/visible.txt",
            "visible.txt"
        ]
    );
    assert_eq!(result["stop_reason"], Value::Null);
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn gitignore_is_honored_without_a_git_directory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(".gitignore"), "ignored.txt\n").unwrap();
    std::fs::write(root.path().join("ignored.txt"), "needle\n").unwrap();
    std::fs::write(root.path().join("visible.txt"), "needle\n").unwrap();
    let env = environment(root.path()).await;
    let output = env
        .execute(
            request(SearchKind::Text, "needle", 100, vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(result["matches"].as_array().unwrap().len(), 1);
    assert_eq!(result["matches"][0]["path"], "visible.txt");
    env.shutdown().await.unwrap();
}
