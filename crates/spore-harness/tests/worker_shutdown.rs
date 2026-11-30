use spore_harness::workers::Workers;
use spore_policy::{ExecutionProfile, session::Runtime};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn shutdown_cancels_an_active_worker_before_its_deadline() {
    let root = tempfile::tempdir().unwrap();
    let environment = spore_policy::select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            allow_unsandboxed: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let workers = Arc::new(Workers::new(environment));
    let task = {
        let workers = workers.clone();
        tokio::spawn(async move {
            workers
                .run(
                    "main",
                    Runtime::Python,
                    "import time\ntime.sleep(30)",
                    60_000,
                    CancellationToken::new(),
                )
                .await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if workers.status("main").await["live"] == true {
                break;
            }
            tokio::task::yield_now().await;
        }
        workers.shutdown().await;
        assert!(task.await.unwrap().is_err());
    })
    .await
    .expect("shutdown must cancel the request instead of waiting 30 seconds");
    assert_eq!(workers.status("main").await["live"], false);
}
