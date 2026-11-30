use serde_json::{Value, json};
use spore_policy::*;
use tokio_util::sync::CancellationToken;
fn operation(mode: &str, schema: Option<Value>) -> Operation {
    request(mode, McpAction::Tools, schema, json!({}), "", "")
}

fn request(
    mode: &str,
    action: McpAction,
    schema: Option<Value>,
    arguments: Value,
    uri: &str,
    prompt: &str,
) -> Operation {
    Operation::Mcp {
        program: "/usr/bin/python3".into(),
        arguments: vec!["fixture.py".into(), mode.into()],
        tool: schema.as_ref().map(|_| "touch".into()),
        tool_arguments: arguments,
        expected_schema: schema,
        action,
        uri: uri.into(),
        prompt: prompt.into(),
    }
}
async fn exercise(backend: &str) {
    let sandboxed = backend == "bubblewrap";
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("fixture.py"),
        include_str!("../../../tests/fixtures/mcp_server.py"),
    )
    .unwrap();
    let backend: Box<dyn ExecutionBackend> = if backend == "bubblewrap" {
        Box::new(bubblewrap::BubblewrapBackend::new(
            env!("CARGO_BIN_EXE_spore-worker").into(),
        ))
    } else {
        select_backend(backend).unwrap()
    };
    let env = backend
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(operation("request", None), CancellationToken::new())
        .await
        .unwrap();
    let catalog: Value = serde_json::from_str(&output.stdout).unwrap();
    let schema = catalog["tools"][0].clone();
    let output = env
        .execute(
            operation("normal", Some(schema.clone())),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.exit_code, 0);
    assert_eq!(
        std::fs::read_to_string(root.path().join("effects")).unwrap(),
        "one\n"
    );
    let output = env
        .execute(
            operation("error", Some(schema.clone())),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.exit_code, 1);
    assert!(output.stdout.contains("isError"));
    std::fs::write(root.path().join("changed"), "").unwrap();
    assert!(
        env.execute(
            operation("normal", Some(schema.clone())),
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    std::fs::remove_file(root.path().join("changed")).unwrap();
    for mode in ["version", "malformed", "oversized"] {
        assert!(
            env.execute(operation(mode, None), CancellationToken::new())
                .await
                .is_err(),
            "{mode}"
        );
    }
    if sandboxed {
        let host = tempfile::tempdir().unwrap();
        let forbidden = host.path().join("must-not-write");
        let mut escape = operation("escape", Some(schema.clone()));
        if let Operation::Mcp { arguments, .. } = &mut escape {
            arguments.push(forbidden.display().to_string());
        }
        let output = env.execute(escape, CancellationToken::new()).await.unwrap();
        assert!(!output.stdout.contains("escaped"));
        assert!(!forbidden.exists());
    }
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        env.execute(operation("normal", Some(schema)), cancel)
            .await
            .is_err()
    );
    env.shutdown().await.unwrap();
}
#[tokio::test]
async fn bounded_stdio_discovery_calls_and_server_requests() {
    exercise("none").await;
}
#[cfg(all(target_os = "linux", feature = "sandbox-tests"))]
#[tokio::test]
async fn mcp_runs_through_the_selected_bubblewrap_worker() {
    exercise("bubblewrap").await;
}
#[tokio::test]
async fn timeout_does_not_replay_a_completed_effect() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("fixture.py"),
        include_str!("../../../tests/fixtures/mcp_server.py"),
    )
    .unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(operation("normal", None), CancellationToken::new())
        .await
        .unwrap();
    let catalog: Value = serde_json::from_str(&output.stdout).unwrap();
    assert!(
        env.execute(
            operation("timeout", Some(catalog["tools"][0].clone())),
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("effects")).unwrap(),
        "one\n"
    );
    env.shutdown().await.unwrap();
}

async fn exercise_request(
    env: &dyn ExecutionEnvironment,
    mode: &str,
    action: McpAction,
    schema: Option<Value>,
    arguments: Value,
    uri: &str,
    prompt: &str,
) -> Result<ExecutionOutput, ExecutionError> {
    env.execute(
        request(mode, action, schema, arguments, uri, prompt),
        CancellationToken::new(),
    )
    .await
}

#[tokio::test]
async fn bounded_resources_prompts_and_blob_markers() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("fixture.py"),
        include_str!("../../../tests/fixtures/mcp_server.py"),
    )
    .unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let resources: Value = serde_json::from_str(
        &exercise_request(
            env.as_ref(),
            "normal",
            McpAction::Resources,
            None,
            json!({}),
            "",
            "",
        )
        .await
        .unwrap()
        .stdout,
    )
    .unwrap();
    assert_eq!(resources["resources"][0]["uri"], "fixture://resource/one");
    assert_eq!(resources["resources"].as_array().unwrap().len(), 2);
    let contents: Value = serde_json::from_str(
        &exercise_request(
            env.as_ref(),
            "normal",
            McpAction::ReadResource,
            None,
            json!({}),
            "fixture://resource/one",
            "",
        )
        .await
        .unwrap()
        .stdout,
    )
    .unwrap();
    assert_eq!(contents["contents"][0]["text"], "fixture resource text\n");
    let blob: Value = serde_json::from_str(
        &exercise_request(
            env.as_ref(),
            "resource-blob",
            McpAction::ReadResource,
            None,
            json!({}),
            "fixture://resource/one",
            "",
        )
        .await
        .unwrap()
        .stdout,
    )
    .unwrap();
    let marker = blob["contents"][0]["blob"].as_str().unwrap();
    assert!(marker.contains("omitted"), "{marker}");
    assert!(!marker.contains("c2VjcmV0"));
    let prompts: Value = serde_json::from_str(
        &exercise_request(
            env.as_ref(),
            "normal",
            McpAction::Prompts,
            None,
            json!({}),
            "",
            "",
        )
        .await
        .unwrap()
        .stdout,
    )
    .unwrap();
    assert_eq!(prompts["prompts"][0]["name"], "review");
    assert_eq!(prompts["prompts"][0]["arguments"][0]["required"], true);
    let prompt: Value = serde_json::from_str(
        &exercise_request(
            env.as_ref(),
            "normal",
            McpAction::GetPrompt,
            None,
            json!({"path":"README.md","focus":"tests"}),
            "",
            "review",
        )
        .await
        .unwrap()
        .stdout,
    )
    .unwrap();
    assert!(
        prompt["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("README.md")
    );
    for (mode, action, uri, prompt) in [
        ("resource-bad-uri", McpAction::Resources, "", ""),
        (
            "resource-oversized",
            McpAction::ReadResource,
            "fixture://resource/one",
            "",
        ),
        (
            "resource-invalid-json",
            McpAction::ReadResource,
            "fixture://resource/one",
            "",
        ),
        ("many-resources", McpAction::Resources, "", ""),
        ("prompt-bad-name", McpAction::Prompts, "", ""),
        ("many-prompts", McpAction::Prompts, "", ""),
        ("prompt-many-messages", McpAction::GetPrompt, "", "review"),
        (
            "prompt-oversized-message",
            McpAction::GetPrompt,
            "",
            "review",
        ),
        ("prompt-oversized-total", McpAction::GetPrompt, "", "review"),
        ("prompt-invalid-json", McpAction::GetPrompt, "", "review"),
    ] {
        assert!(
            exercise_request(env.as_ref(), mode, action, None, json!({}), uri, prompt)
                .await
                .is_err(),
            "{mode}"
        );
    }
    assert!(
        exercise_request(
            env.as_ref(),
            "normal",
            McpAction::ReadResource,
            None,
            json!({}),
            "fixture://resource/one#fragment",
            "",
        )
        .await
        .is_err()
    );
    assert!(
        exercise_request(
            env.as_ref(),
            "no-resources",
            McpAction::Resources,
            None,
            json!({}),
            "",
            "",
        )
        .await
        .is_err()
    );
    assert!(
        exercise_request(
            env.as_ref(),
            "normal",
            McpAction::Prompts,
            None,
            json!({}),
            "",
            ""
        )
        .await
        .is_ok()
    );
    env.shutdown().await.unwrap();
}
