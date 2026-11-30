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
        let env = selected
            .create(ExecutionProfile {
                workspace: root.path().into(),
                ..Default::default()
            })
            .await
            .unwrap();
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
