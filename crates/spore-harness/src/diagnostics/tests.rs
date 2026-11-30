use super::*;
use crate::project_trust::Approval;
use sha2::{Digest, Sha256};
use spore_policy::{ExecutionProfile, Mode, select_backend};

async fn setup(
    mode: &str,
    initial: &str,
) -> (
    tempfile::TempDir,
    Arc<dyn ExecutionEnvironment>,
    Vec<Arc<dyn Tool>>,
) {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("fixture.py"),
        include_str!("../../../../tests/fixtures/lsp_server.py"),
    )
    .unwrap();
    std::fs::write(root.path().join("source.rs"), initial).unwrap();
    let bytes =
        json!({"lsp":{"demo":{"program":"/usr/bin/python3","arguments":["fixture.py",mode]}}})
            .to_string();
    std::fs::write(root.path().join("commands.json"), &bytes).unwrap();
    let mut config = Config {
        workspace: root.path().into(),
        mode: Mode::Act,
        ..Default::default()
    };
    config.tools.push("lsp".into());
    config.project_trust.push(Approval {
        project_root: root.path().canonicalize().unwrap(),
        configuration: "commands.json".into(),
        sha256: format!("{:x}", Sha256::digest(bytes.as_bytes())),
    });
    config.post_edit_diagnostics.insert(
        "rs".into(),
        Server {
            configuration: "commands.json".into(),
            server: "demo".into(),
            language: "rust".into(),
        },
    );
    assert!(config.validate().is_ok());
    let tools = wrap(&config, spore_tools::builtins());
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    (root, env, tools)
}

fn report(output: &str) -> Value {
    serde_json::from_str(output.split("[diagnostics]\n").nth(1).unwrap()).unwrap()
}

#[tokio::test]
async fn successful_edits_distinguish_new_and_existing_diagnostics() {
    let (root, env, tools) = setup("normal", "// EXISTING\n").await;
    tools
        .iter()
        .find(|tool| tool.definition().name == "read")
        .unwrap()
        .execute(
            json!({"path":"source.rs"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let edit = tools
        .iter()
        .find(|tool| tool.definition().name == "edit")
        .unwrap();
    let output = edit
        .execute(
            json!({"path":"source.rs","old_text":"EXISTING","new_text":"EXISTING NEW"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result = report(&output);
    assert_eq!(result["write_succeeded"], true);
    assert_eq!(result["existing_count"], 1);
    assert_eq!(result["new"][0]["message"], "NEW");
    assert_eq!(
        std::fs::read_to_string(root.path().join("source.rs")).unwrap(),
        "// EXISTING NEW\n"
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_diagnostics_never_turn_successful_write_into_failure() {
    let (root, env, tools) = setup("fail_after", "// EXISTING\n").await;
    let write = tools
        .iter()
        .find(|tool| tool.definition().name == "write")
        .unwrap();
    let output = write
        .execute(
            json!({"path":"source.rs","content":"// NEW\n"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result = report(&output);
    assert_eq!(result["write_succeeded"], true);
    assert!(
        result["diagnostics_unavailable"]
            .as_str()
            .unwrap()
            .contains("fixture diagnostic failure")
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("source.rs")).unwrap(),
        "// NEW\n"
    );
    assert!(
        write
            .execute(
                json!({"path":"missing/source.rs","content":"x"}),
                env.as_ref(),
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn unavailable_baseline_is_not_reported_as_new_errors() {
    let (_root, env, tools) = setup("baseline_fail", "// BASELINE_FAIL\n").await;
    let write = tools
        .iter()
        .find(|tool| tool.definition().name == "write")
        .unwrap();
    let output = write
        .execute(
            json!({"path":"source.rs","content":"// NEW\n"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result = report(&output);
    assert!(result["baseline_error"].is_string());
    assert!(result["new"].as_array().unwrap().is_empty());
    assert_eq!(result["unclassified"][0]["message"], "NEW");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn unchanged_errors_cancellation_and_unmapped_files_are_safe() {
    let (root, env, tools) = setup("normal", "// EXISTING\n").await;
    let write = tools
        .iter()
        .find(|tool| tool.definition().name == "write")
        .unwrap();
    let output = write
        .execute(
            json!({"path":"source.rs","content":"// EXISTING\n"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report(&output)["existing_count"], 1);
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        write
            .execute(
                json!({"path":"source.rs","content":"// NEW\n"}),
                env.as_ref(),
                cancel
            )
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("source.rs")).unwrap(),
        "// EXISTING\n"
    );
    let output = write
        .execute(
            json!({"path":"notes.txt","content":"notes"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!output.contains("[diagnostics]"));
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancellation_after_a_successful_mutation_does_not_repeat_it() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct CancelAfterWrite(Arc<AtomicUsize>);
    #[async_trait]
    impl Tool for CancelAfterWrite {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "write".into(),
                description: String::new(),
                parameters: json!({}),
            }
        }
        fn read_only(&self) -> bool {
            false
        }
        async fn execute(
            &self,
            _: Value,
            _: &dyn ExecutionEnvironment,
            cancel: CancellationToken,
        ) -> Result<String, ExecutionError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            cancel.cancel();
            Ok("file written".into())
        }
    }
    let (_root, env, _) = setup("normal", "// EXISTING\n").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let mut config = Config {
        mode: Mode::Act,
        ..Default::default()
    };
    config.tools.push("lsp".into());
    config.post_edit_diagnostics.insert(
        "rs".into(),
        Server {
            configuration: "missing.json".into(),
            server: "demo".into(),
            language: "rust".into(),
        },
    );
    assert!(config.validate().is_ok());
    let writer = Diagnostics {
        inner: Arc::new(CancelAfterWrite(calls.clone())),
        config,
    };
    let output = writer
        .execute(
            json!({"path":"source.rs","content":"// NEW\n"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(report(&output)["write_succeeded"], true);
    assert!(report(&output)["diagnostics_unavailable"].is_string());
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn stale_responses_are_not_classified() {
    let (_root, env, tools) = setup("stale", "// EXISTING\n").await;
    let write = tools
        .iter()
        .find(|tool| tool.definition().name == "write")
        .unwrap();
    let output = write
        .execute(
            json!({"path":"source.rs","content":"// NEW\n"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        report(&output)["diagnostics_unavailable"]
            .as_str()
            .unwrap()
            .contains("stale")
    );
    env.shutdown().await.unwrap();
}
