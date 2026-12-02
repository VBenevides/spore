use serde_json::json;
use spore_agent::AgentEvent;
use spore_harness::{application::Application, config::Config};
use spore_models::{Reply, ToolCall, scripted::Step};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn off_still_requests_download_approval_before_execution() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let script = root.path().join("script.json");
    let steps = vec![Step {
        reply: Reply {
            tool_calls: vec![ToolCall {
                id: "download".into(),
                name: "bash".into(),
                arguments: json!({"command":"curl --version > download-ran"}),
            }],
            ..Default::default()
        },
        ..Default::default()
    }];
    std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
    let mut app = Application::open(
        Config {
            workspace: work.clone(),
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            script: Some(script),
            mode: spore_policy::Mode::Act,
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    app.set_approval_policy(spore_policy::approval_policy::Mode::Off)
        .unwrap();
    let (tx, mut rx) = mpsc::channel(128);
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let task = tokio::spawn(async move { app.prompt("work", tx, task_cancel).await });
    let request = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Some(AgentEvent::ApprovalRequested { request }) => break request,
                Some(_) => {}
                None => panic!("closed without download approval"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(request["name"], "bash");
    assert!(!work.join("download-ran").exists());
    cancel.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .ok();
    assert!(!work.join("download-ran").exists());
}
