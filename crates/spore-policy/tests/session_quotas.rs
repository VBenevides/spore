use spore_policy::{ExecutionProfile, Operation, quota::QuotaRequest, session::Runtime};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn live_workers_and_commands_share_one_admission_budget() {
    let root = tempfile::tempdir().unwrap();
    let environment = spore_policy::select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            allow_unsandboxed: true,
            quota: QuotaRequest {
                max_processes: Some(1),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    let worker = environment.code_session(Runtime::Sh).await.unwrap();
    assert!(environment.code_session(Runtime::Sh).await.is_err());
    let command = || Operation::Shell {
        command: "true".into(),
        timeout_ms: 2000,
    };
    let error = environment
        .execute(command(), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("execution quota reached"));
    worker.shutdown().await;
    environment
        .execute(command(), CancellationToken::new())
        .await
        .unwrap();
    let second = environment.code_session(Runtime::Sh).await.unwrap();
    drop(second);
    environment
        .execute(command(), CancellationToken::new())
        .await
        .unwrap();
    environment.shutdown().await.unwrap();
    assert!(environment.code_session(Runtime::Sh).await.is_err());
}
