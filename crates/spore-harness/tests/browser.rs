use serde_json::json;
use sha2::{Digest, Sha256};
use spore_agent::Tool;
use spore_harness::{browser::Browser, config::Config, project_trust::Approval};
use tokio_util::sync::CancellationToken;

fn harness(root: &std::path::Path, mode: &str) -> (Browser, Config) {
    let adapter = root.join("browser.py");
    std::fs::write(
        &adapter,
        include_str!("../../../tests/fixtures/browser_adapter.py"),
    )
    .unwrap();
    let configuration = json!({
        "browser": {
            "fixture": {
                "program": "/usr/bin/python3",
                "arguments": [adapter.display().to_string(), mode]
            }
        }
    });
    let bytes = serde_json::to_vec(&configuration).unwrap();
    std::fs::write(root.join("commands.json"), &bytes).unwrap();
    let config = Config {
        workspace: root.into(),
        project_trust: vec![Approval {
            project_root: root.canonicalize().unwrap(),
            configuration: "commands.json".into(),
            sha256: format!("{:x}", Sha256::digest(&bytes)),
        }],
        ..Default::default()
    };
    (Browser::new(config.clone()), config)
}

async fn call(tool: &Browser, config: &Config, value: serde_json::Value) -> Result<String, String> {
    let backend = spore_policy::select_backend("none").unwrap();
    let environment = backend
        .create(spore_policy::ExecutionProfile {
            workspace: config.workspace.clone(),
            allow_unsandboxed: true,
            ..Default::default()
        })
        .await
        .unwrap();
    tool.execute(value, environment.as_ref(), CancellationToken::new())
        .await
        .map_err(|error| error.to_string())
}

#[tokio::test]
async fn an_approved_adapter_answers_a_reviewed_session() {
    let root = tempfile::tempdir().unwrap();
    let (tool, config) = harness(root.path(), "default");
    let output = call(
        &tool,
        &config,
        json!({"configuration":"commands.json","adapter":"fixture","commands":[
            {"command":"navigate","url":"https://example.test/"},
            {"command":"read"},
            {"command":"screenshot","path":"shot.png"}
        ]}),
    )
    .await
    .unwrap();
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    let value = &value["answer"];
    assert_eq!(value["results"].as_array().unwrap().len(), 3);
    assert!(root.path().join("shot.png").is_file());
}

#[tokio::test]
async fn an_unapproved_adapter_and_an_unreviewed_command_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let (tool, mut config) = harness(root.path(), "default");
    for value in [
        json!({"adapter":"missing","commands":[{"command":"read"}]}),
        json!({"configuration":"commands.json","adapter":"fixture","commands":[{"command":"upload","path":"secret"}]}),
        json!({"configuration":"commands.json","adapter":"fixture","commands":[]}),
        json!({"configuration":"commands.json","adapter":"fixture","commands":[{"command":"read"}],"timeout_ms":0}),
        json!({"configuration":"commands.json","adapter":"fixture","commands":[{"command":"read"}],"headers":{"x":"y"}}),
        json!({"adapter":"../escape","commands":[{"command":"read"}]}),
    ] {
        assert!(
            call(&tool, &config, value.clone()).await.is_err(),
            "{value}"
        );
    }
    config.project_trust.clear();
    let untrusted = Browser::new(config.clone());
    assert!(
        call(
            &untrusted,
            &config,
            json!({"configuration":"commands.json","adapter":"fixture","commands":[{"command":"read"}]})
        )
        .await
        .is_err(),
        "an untrusted configuration must be refused"
    );
}

#[tokio::test]
async fn a_failing_adapter_is_reported_to_the_model() {
    let root = tempfile::tempdir().unwrap();
    let (tool, config) = harness(root.path(), "malformed");
    let error = call(
        &tool,
        &config,
        json!({"configuration":"commands.json","adapter":"fixture","commands":[{"command":"read"}]}),
    )
    .await
    .unwrap_err();
    assert!(error.contains("not valid JSON"), "{error}");
}
