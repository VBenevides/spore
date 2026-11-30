use serde_json::json;
use spore_harness::{application::Application, config::Config};
use spore_policy::{Mode, approval_policy};
use spore_protocol::EventKind;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

async fn open(root: &std::path::Path) -> Application {
    open_with_policy(root, approval_policy::Mode::Off).await
}

async fn open_with_policy(root: &std::path::Path, policy: approval_policy::Mode) -> Application {
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    Application::open(
        Config {
            workspace: work,
            state_dir: root.join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            approval_policy: Some(policy),
            shell_environment: [("GOPATH".into(), "/fixture/go".into())].into(),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn exec_uses_the_active_environment_without_a_model_or_history_message() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let snapshot = app.snapshot();
    let records_before = app.display_records().len();
    let (tx, mut rx) = mpsc::channel(32);
    let output = app
        .exec(
            "pwd; printf '%s\\n' \"$GOPATH\"; printf 'fixture-error\\n' >&2",
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.contains("exit_code: 0"), "{output}");
    assert!(output.contains("stdout:"), "{output}");
    assert!(
        output.contains(root.path().join("work").to_str().unwrap()),
        "{output}"
    );
    assert!(output.contains("/fixture/go"), "{output}");
    assert!(output.contains("stderr:\nfixture-error"), "{output}");
    assert_eq!(app.snapshot()["session"], snapshot["session"]);
    assert_eq!(app.display_records().len(), records_before);
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(matches!(
        events.as_slice(),
        [
            EventKind::ExecStarted { .. },
            EventKind::ExecFinished {
                is_error: false,
                ..
            }
        ]
    ));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn exec_reports_nonzero_exit_and_both_streams() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let (tx, mut rx) = mpsc::channel(32);
    app.exec(
        "printf 'fixture-out\\n'; printf 'fixture-err\\n' >&2; exit 7",
        tx,
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    let mut found = false;
    while let Ok(event) = rx.try_recv() {
        if let EventKind::ExecFinished {
            output, is_error, ..
        } = event
        {
            assert!(is_error);
            for text in [
                "exit_code: 7",
                "stdout:\nfixture-out",
                "stderr:\nfixture-err",
            ] {
                assert!(output.contains(text), "{output}");
            }
            found = true;
        }
    }
    assert!(found);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn exec_respects_ask_mode_and_cancellation() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    app.set_mode_checked(Mode::Ask).unwrap();
    let (tx, _rx) = mpsc::channel(32);
    let error = app
        .exec("printf bad > effect", tx, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("ASK mode"), "{error}");
    assert!(!root.path().join("work/effect").exists());
    app.set_mode_checked(Mode::Act).unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let (tx, _rx) = mpsc::channel(32);
    assert!(app.exec("printf bad > effect", tx, cancel).await.is_err());
    assert!(!root.path().join("work/effect").exists());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn exec_uses_the_existing_approval_gate_and_honors_denial() {
    let root = tempfile::tempdir().unwrap();
    let app = open_with_policy(root.path(), approval_policy::Mode::Strict).await;
    let approvals = app.approvals().clone();
    let (tx, mut rx) = mpsc::channel(32);
    let task = tokio::spawn(async move {
        let result = app
            .exec(
                "sh -c 'printf denied > effect'",
                tx,
                CancellationToken::new(),
            )
            .await;
        (app, result)
    });
    let request = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match rx.recv().await.unwrap() {
                EventKind::ToolApprovalRequested { request } => break request,
                EventKind::ExecFinished { .. } => panic!("exec finished without approval"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    approvals
        .answer_remember(&request.session, &request.id, &request.digest, false, false)
        .unwrap();
    let (mut app, result) = task.await.unwrap();
    assert!(result.is_err());
    assert!(!root.path().join("work/effect").exists());
    assert!(
        !app.display_records()
            .iter()
            .any(|r| r["type"] == json!("exec_intent"))
    );
    app.shutdown().await.unwrap();
}
