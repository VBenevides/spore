use serde_json::json;
use spore_agent::AgentEvent;
use spore_harness::{application::Application, config::Config};
use spore_models::{Reply, ToolCall, scripted::Step};
use spore_policy::{Mode, approval_policy};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn policy_changes_attach_and_remove_the_approval_gate() {
    for (policy, allow) in [
        (approval_policy::Mode::Strict, false),
        (approval_policy::Mode::Strict, true),
        (approval_policy::Mode::Lax, false),
        (approval_policy::Mode::Lax, true),
        (approval_policy::Mode::Off, true),
    ] {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let script = root.path().join("script.json");
        let steps = vec![
            Step {
                reply: Reply {
                    tool_calls: vec![ToolCall {
                        id: "one".into(),
                        name: "write".into(),
                        arguments: json!({"path": ".npmrc", "content": "dummy"}),
                    }],
                    ..Default::default()
                },
                ..Default::default()
            },
            Step {
                reply: Reply {
                    text: "done".into(),
                    ..Default::default()
                },
                ..Default::default()
            },
        ];
        std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
        let mut app = Application::open(
            Config {
                workspace: work.clone(),
                state_dir: root.path().join("state"),
                backend: "none".into(),
                delegation_enabled: false,
                script: Some(script),
                mode: Mode::Act,
                approval_policy: Some(approval_policy::Mode::Off),
                tool_approvals: false,
                ..Default::default()
            },
            std::env::current_exe().unwrap(),
            None,
        )
        .await
        .unwrap();
        app.set_approval_policy(approval_policy::Mode::Strict)
            .unwrap();
        app.set_approval_policy(policy).unwrap();
        let approvals = app.approvals();
        let (tx, mut rx) = mpsc::channel(128);
        let task = tokio::spawn(async move {
            app.prompt("write the dummy file", tx, CancellationToken::new())
                .await
        });
        let mut asked = false;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while let Some(event) = rx.recv().await {
                if let AgentEvent::ApprovalRequested { request } = event {
                    asked = true;
                    assert!(!work.join(".npmrc").exists());
                    approvals
                        .answer(
                            request["session"].as_str().unwrap(),
                            request["id"].as_str().unwrap(),
                            request["digest"].as_str().unwrap(),
                            allow,
                        )
                        .unwrap();
                }
            }
        })
        .await
        .unwrap();
        let result = task.await.unwrap();
        assert_eq!(result.is_ok(), allow);
        assert_eq!(work.join(".npmrc").exists(), allow);
        assert_eq!(asked, policy != approval_policy::Mode::Off);
    }
}
