use serde_json::{Value, json};
use spore_agent::AgentEvent;
use spore_harness::{application::Application, config::Config};
use spore_models::{Reply, ToolCall, scripted::Step};
use spore_policy::Mode;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
#[tokio::test]
async fn lax_attaches_the_approval_gate_without_tool_approvals() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        serde_json::to_vec(&vec![
            Step {
                reply: Reply {
                    tool_calls: vec![ToolCall {
                        id: "one".into(),
                        name: "write".into(),
                        arguments: json!({"path":".npmrc","content":"one"}),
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
        ])
        .unwrap(),
    )
    .unwrap();
    let mut app = Application::open(
        Config {
            workspace: work.clone(),
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            script: Some(script),
            mode: Mode::Act,
            tool_approvals: false,
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(app.snapshot()["approval_policy"], json!("lax"));
    let (tx, mut rx) = mpsc::channel(128);
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let task = tokio::spawn(async move { app.prompt("work", tx, task_cancel).await });
    let request = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            match rx.recv().await {
                Some(AgentEvent::ApprovalRequested { request }) => break request,
                Some(_) => {}
                None => panic!("event stream closed before approval"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(request["name"], "write");
    assert!(!work.join(".npmrc").exists());
    cancel.cancel();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), task).await;
}

#[tokio::test]
async fn off_attaches_no_approval_gate_and_runs_the_protected_write() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        serde_json::to_vec(&vec![
            Step {
                reply: Reply {
                    tool_calls: vec![ToolCall {
                        id: "one".into(),
                        name: "write".into(),
                        arguments: json!({"path":".npmrc","content":"one"}),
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
        ])
        .unwrap(),
    )
    .unwrap();
    let mut app = Application::open(
        Config {
            workspace: work.clone(),
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            script: Some(script),
            mode: Mode::Act,
            tool_approvals: false,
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
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        app.prompt("work", tx, CancellationToken::new()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result, "done");
    assert_eq!(std::fs::read_to_string(work.join(".npmrc")).unwrap(), "one");
    assert!(
        !std::iter::from_fn(|| rx.try_recv().ok())
            .any(|event| matches!(event, AgentEvent::ApprovalRequested { .. }))
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn off_still_records_the_command_profile_with_enforcing_verdicts() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        serde_json::to_vec(&vec![
            Step {
                reply: Reply {
                    tool_calls: vec![ToolCall {
                        id: "one".into(),
                        name: "bash".into(),
                        arguments: json!({"command": "pwd"}),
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
        ])
        .unwrap(),
    )
    .unwrap();
    let state_dir = root.path().join("state");
    let mut app = Application::open(
        Config {
            workspace: work,
            state_dir: state_dir.clone(),
            backend: "none".into(),
            delegation_enabled: false,
            script: Some(script),
            mode: Mode::Act,
            approval_policy: Some(spore_policy::approval_policy::Mode::Off),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    let (tx, _rx) = mpsc::channel(128);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        app.prompt("work", tx, CancellationToken::new()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result, "done");
    // The live policy allowed the command; the shared profile still shows what
    // the enforcing policies would decide.
    let entries = spore_policy::approval_profile::Profile::open(&state_dir).entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].command, "pwd");
    assert_eq!(entries[0].mode, "off");
    assert_eq!(
        entries[0].lax,
        spore_policy::approval_profile::Verdict::Pass
    );
    assert_eq!(
        entries[0].strict,
        spore_policy::approval_profile::Verdict::Pass
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn rpc_approval_requires_exact_identity_and_does_not_change_act_mode() {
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
                    arguments: json!({"path":".npmrc","content":"one"}),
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
    let config = Config {
        workspace: work.clone(),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        script: Some(script),
        mode: Mode::Act,
        tool_approvals: true,
        ..Default::default()
    };
    let app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let session = app.snapshot()["session"].as_str().unwrap().to_owned();
    let (client, server) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(server);
    let server = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    for (id, method, params) in [
        ("init", "initialize", json!({"version":1})),
        ("prompt", "prompt", json!({"text":"work"})),
    ] {
        write
            .write_all(
                format!(
                    "{}\n",
                    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    }
    let request = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let value: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            if value["params"]["event"] == "tool_approval_requested" {
                break value["params"]["data"]["request"].clone();
            }
        }
    })
    .await
    .unwrap();
    assert!(!work.join(".npmrc").exists());
    assert_eq!(request["session"], session);
    assert_eq!(request["default"], "deny");
    for (id, digest) in [
        ("wrong", "0".repeat(64)),
        ("allow", request["digest"].as_str().unwrap().into()),
        ("duplicate", request["digest"].as_str().unwrap().into()),
    ] {
        write.write_all(format!("{}\n",json!({"jsonrpc":"2.0","id":id,"method":"approve_tool","params":{"session":session,"id":request["id"],"digest":digest,"allow":true}})).as_bytes()).await.unwrap();
    }
    let mut wrong = false;
    let mut duplicate = false;
    let mut completed = false;
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !(wrong && duplicate && completed) {
            let value: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            if value["id"] == "wrong" {
                assert!(value.get("error").is_some());
                wrong = true;
            }
            if value["id"] == "duplicate" {
                assert!(value.get("error").is_some());
                duplicate = true;
            }
            if value["params"]["event"] == "turn_finished" {
                completed = true;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(std::fs::read_to_string(work.join(".npmrc")).unwrap(), "one");
    write.shutdown().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn lax_runs_a_scratch_folder_write_without_a_prompt() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(work.join(".agent-work")).unwrap();
    let script = root.path().join("script.json");
    let step = |reply: Reply| Step {
        reply,
        ..Default::default()
    };
    std::fs::write(
        &script,
        serde_json::to_vec(&vec![
            step(Reply {
                tool_calls: vec![ToolCall {
                    id: "one".into(),
                    name: "write".into(),
                    arguments: json!({"path":".agent-work/plan.md","content":"one"}),
                }],
                ..Default::default()
            }),
            step(Reply {
                text: "done".into(),
                ..Default::default()
            }),
        ])
        .unwrap(),
    )
    .unwrap();
    let mut app = Application::open(
        Config {
            workspace: work.clone(),
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            script: Some(script),
            mode: Mode::Act,
            tool_approvals: false,
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    let (tx, mut rx) = mpsc::channel(128);
    app.prompt("work", tx, CancellationToken::new())
        .await
        .unwrap();
    while let Ok(event) = rx.try_recv() {
        assert!(!matches!(event, AgentEvent::ApprovalRequested { .. }));
    }
    assert_eq!(
        std::fs::read_to_string(work.join(".agent-work/plan.md")).unwrap(),
        "one"
    );
}
