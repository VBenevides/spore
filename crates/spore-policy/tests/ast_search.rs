use spore_policy::*;
use tokio_util::sync::CancellationToken;

fn request(path: &str, pattern: &str, language: &str, limit: usize) -> Operation {
    Operation::AstSearch {
        path: path.into(),
        pattern: pattern.into(),
        language: language.into(),
        limit,
    }
}

#[tokio::test]
async fn invalid_ast_arguments_and_cancelled_requests_fail_before_execution() {
    let root = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    for operation in [
        request(".", "", "rust", 10),
        request(".", "foo()", "unsupported", 10),
        request(".", "foo()", "rust", 201),
        request("missing", "foo()", "rust", 10),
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
        env.execute(request(".", "foo()", "rust", 10), cancel).await,
        Err(ExecutionError::Cancelled)
    ));
    env.shutdown().await.unwrap();
}

/// Name the reason when this host cannot start a Bubblewrap sandbox at all.
/// `None` means the failure is a real one and the test must fail.
#[cfg(feature = "sandbox-tests")]
fn sandbox_unavailable(error: &ExecutionError) -> Option<&'static str> {
    match error {
        ExecutionError::Io(io) if io.kind() == std::io::ErrorKind::NotFound => {
            Some("bwrap is not installed")
        }
        ExecutionError::Failed(text) if text.contains("Creating new namespace failed") => {
            Some("this host refuses a nested user namespace")
        }
        _ => None,
    }
}

#[cfg(feature = "sandbox-tests")]
#[test]
fn only_a_missing_or_nested_sandbox_is_skipped() {
    let missing = ExecutionError::Io(std::io::Error::from(std::io::ErrorKind::NotFound));
    assert_eq!(
        sandbox_unavailable(&missing),
        Some("bwrap is not installed")
    );
    let nested = ExecutionError::Failed(
        "sandbox worker failed: bwrap: Creating new namespace failed: nesting depth or \
         /proc/sys/user/max_*_namespaces exceeded (ENOSPC)\n"
            .into(),
    );
    assert_eq!(
        sandbox_unavailable(&nested),
        Some("this host refuses a nested user namespace")
    );
    let other = ExecutionError::Failed("sandbox worker failed: bwrap: execvp: boom".into());
    assert_eq!(sandbox_unavailable(&other), None);
    let denied = ExecutionError::Denied("Creating new namespace failed".into());
    assert_eq!(sandbox_unavailable(&denied), None);
}

#[cfg(feature = "sandbox-tests")]
#[tokio::test]
async fn parser_patterns_are_read_only_bounded_and_backend_confined() {
    for backend in ["none", "bubblewrap"] {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let source = "fn main() { foo(1); foo(2); }\n";
        std::fs::write(root.path().join("example.rs"), source).unwrap();
        std::fs::write(
            root.path().join("sgconfig.yml"),
            "customLanguages:\n  rust:\n    libraryPath: ./untrusted.so\nruleDirs: [missing]\n",
        )
        .unwrap();
        std::fs::write(outside.path().join("secret.rs"), source).unwrap();
        let selected: std::sync::Arc<dyn ExecutionBackend> = if backend == "none" {
            select_backend("none").unwrap().into()
        } else {
            std::sync::Arc::new(bubblewrap::BubblewrapBackend::new(
                env!("CARGO_BIN_EXE_spore-worker").into(),
            ))
        };
        let env = match selected
            .create(ExecutionProfile {
                workspace: root.path().into(),
                ..Default::default()
            })
            .await
        {
            Ok(env) => env,
            Err(error) => match sandbox_unavailable(&error) {
                Some(reason) if backend == "bubblewrap" => {
                    eprintln!("skipping the bubblewrap case: {reason}: {error}");
                    continue;
                }
                _ => panic!("{backend} backend failed to start: {error:?}"),
            },
        };
        let output = env
            .execute(request(".", "foo($A)", "rust", 1), CancellationToken::new())
            .await
            .unwrap();
        let result: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
        assert_eq!(result["matching"], "parser_ast");
        assert_eq!(result["range_base"], 0);
        assert_eq!(result["matches"].as_array().unwrap().len(), 1);
        assert_eq!(result["matches"][0]["text"], "foo(1)");
        assert_eq!(result["matches"][0]["path"], "example.rs");
        assert!(output.truncated);
        assert_eq!(
            std::fs::read_to_string(root.path().join("example.rs")).unwrap(),
            source
        );
        assert!(
            env.execute(
                request(outside.path().to_str().unwrap(), "foo($A)", "rust", 10),
                CancellationToken::new()
            )
            .await
            .is_err()
        );
        assert!(
            env.execute(request(".", "foo(", "rust", 10), CancellationToken::new())
                .await
                .is_err()
        );
        let output = env
            .execute(
                request(".", "absent()", "rust", 10),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let result: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
        assert!(result["matches"].as_array().unwrap().is_empty());
        std::fs::write(root.path().join("broken.rs"), "fn main() { @@@ }\n").unwrap();
        let error = env
            .execute(
                request(".", "foo($A)", "rust", 10),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("parser ERROR nodes"), "{error}");
        env.shutdown().await.unwrap();
    }
}
