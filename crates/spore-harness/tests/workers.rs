use serde_json::json;
use spore_agent::Tool;
use spore_harness::workers::{CodeWorker, Workers};
use spore_policy::{ExecutionProfile, session::Runtime};
use tokio_util::sync::CancellationToken;

struct Harness {
    tool: CodeWorker,
    environment: std::sync::Arc<dyn spore_policy::ExecutionEnvironment>,
}

async fn worker(root: &std::path::Path) -> Harness {
    let backend = spore_policy::select_backend("none").unwrap();
    let profile = ExecutionProfile {
        workspace: root.into(),
        allow_unsandboxed: true,
        ..Default::default()
    };
    let environment = backend.create(profile.clone()).await.unwrap();
    Harness {
        tool: CodeWorker::new(std::sync::Arc::new(Workers::new(environment.clone()))),
        environment,
    }
}

impl Harness {
    async fn call(&self, value: serde_json::Value) -> Result<String, String> {
        self.tool
            .execute(value, self.environment.as_ref(), CancellationToken::new())
            .await
            .map_err(|error| error.to_string())
    }
}

#[tokio::test]
async fn a_named_worker_keeps_state_and_a_reset_discards_it() {
    let root = tempfile::tempdir().unwrap();
    let harness = worker(root.path()).await;
    harness
        .call(json!({"action":"run","worker":"main","runtime":"python","code":"value = 7"}))
        .await
        .unwrap();
    let output = harness
        .call(json!({"action":"run","worker":"main","runtime":"python","code":"print(value)"}))
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["stdout"].as_str().unwrap().trim(), "7");
    assert_eq!(value["runtime"], "python");

    harness
        .call(json!({"action":"reset","worker":"main"}))
        .await
        .unwrap();
    let output = harness
        .call(json!({"action":"run","worker":"main","runtime":"python","code":"print(value)"}))
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert!(
        value["stderr"].as_str().unwrap().contains("NameError"),
        "{value}"
    );
}

#[tokio::test]
async fn separate_names_do_not_share_runtime_state() {
    let root = tempfile::tempdir().unwrap();
    let harness = worker(root.path()).await;
    harness
        .call(json!({"action":"run","worker":"first","code":"shared = 1"}))
        .await
        .unwrap();
    let output = harness
        .call(json!({"action":"run","worker":"second","code":"print(shared)"}))
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert!(value["stderr"].as_str().unwrap().contains("NameError"));
    let status = harness
        .call(json!({"action":"status","worker":"first"}))
        .await
        .unwrap();
    assert!(status.contains("\"live\":true"), "{status}");
    let missing = harness
        .call(json!({"action":"status","worker":"third"}))
        .await
        .unwrap();
    assert!(missing.contains("\"live\":false"), "{missing}");
}

#[tokio::test]
async fn the_tool_refuses_invalid_names_runtimes_and_requests() {
    let root = tempfile::tempdir().unwrap();
    let harness = worker(root.path()).await;
    for value in [
        json!({"action":"run","worker":"Main","code":"print(1)"}),
        json!({"action":"run","worker":"","code":"print(1)"}),
        json!({"action":"run","worker":"a".repeat(33), "code":"print(1)"}),
        json!({"action":"run","worker":"main","runtime":"node","code":"print(1)"}),
        json!({"action":"run","worker":"main","runtime":"bash","code":"print(1)"}),
        json!({"action":"run","worker":"main","code":""}),
        json!({"action":"run","worker":"main","code":"print(1)","timeout_ms":0}),
        json!({"action":"run","worker":"main","code":"print(1)","timeout_ms":3600001}),
        json!({"action":"reset","worker":"../escape"}),
        json!({"action":"continue","worker":"main"}),
        json!({"action":"run","worker":"main","code":"print(1)","shell":"bash"}),
    ] {
        assert!(harness.call(value.clone()).await.is_err(), "{value}");
    }
}

#[tokio::test]
async fn a_runtime_cannot_be_swapped_under_a_live_name() {
    let root = tempfile::tempdir().unwrap();
    let harness = worker(root.path()).await;
    harness
        .call(json!({"action":"run","worker":"main","runtime":"sh","code":"X=1"}))
        .await
        .unwrap();
    let error = harness
        .call(json!({"action":"run","worker":"main","runtime":"python","code":"print(1)"}))
        .await
        .unwrap_err();
    assert!(error.contains("already uses the sh runtime"), "{error}");
    let output = harness
        .call(json!({"action":"run","worker":"main","runtime":"sh","code":"echo $X"}))
        .await
        .unwrap();
    assert!(output.contains("\"stdout\":\"1\\n\""), "{output}");
}

#[test]
fn only_bounded_runtime_names_are_offered() {
    assert!(Runtime::parse("sh").is_ok());
    assert!(Runtime::parse("python").is_ok());
    assert!(Runtime::parse("python3").is_err());
}
