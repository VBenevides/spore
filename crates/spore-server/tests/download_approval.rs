use serde_json::json;
use spore_agent::AgentEvent;
use spore_harness::{application::Application, config::Config};
use spore_models::{Reply, ToolCall, scripted::Step};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn off_blocks_download_without_requesting_approval_or_execution() {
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
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Some(event) = rx.recv().await {
            assert!(
                !matches!(event, AgentEvent::ApprovalRequested { .. }),
                "off must not wait for approval"
            );
        }
    })
    .await
    .unwrap();
    assert!(!work.join("download-ran").exists());
    tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .ok();
    assert!(!work.join("download-ran").exists());
}

#[tokio::test]
async fn off_runs_a_loopback_download_without_approval() {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nloopback",
                )
                .await;
        }
    });
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let script = root.path().join("script.json");
    let steps = vec![Step {
        reply: Reply {
            tool_calls: vec![ToolCall {
                id: "local".into(),
                name: "bash".into(),
                arguments: json!({"command": format!("curl -s -m 3 http://127.0.0.1:{port}/")}),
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
    let task = tokio::spawn(async move { app.prompt("local", tx, task_cancel).await });
    let mut output = String::new();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(event) = rx.recv().await {
            assert!(
                !matches!(event, AgentEvent::ApprovalRequested { .. }),
                "the loopback download must not ask for approval"
            );
            if let AgentEvent::ToolFinished { output: text, .. } = event {
                output = text;
            }
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .ok();
    server.abort();
    assert!(output.contains("loopback"), "{output}");
}
