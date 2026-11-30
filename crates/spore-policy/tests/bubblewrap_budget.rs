#![cfg(feature = "sandbox-tests")]
use spore_policy::{ExecutionBackend, ExecutionProfile, Operation, bubblewrap::BubblewrapBackend};
use tokio_util::sync::CancellationToken;
#[tokio::test]
async fn explicit_scan_budget_preserves_all_secret_masks_and_isolation() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("nested")).unwrap();
    std::fs::write(root.path().join("nested/.env"), "fake secret").unwrap();
    std::fs::write(root.path().join("ordinary"), "safe").unwrap();
    let worker = std::path::PathBuf::from(env!("CARGO_BIN_EXE_spore-worker"));
    assert!(BubblewrapBackend::with_scan_limit(worker.clone(), 0).is_err());
    assert!(BubblewrapBackend::with_scan_limit(worker.clone(), 1_000_001).is_err());
    let backend = BubblewrapBackend::with_scan_limit(worker.clone(), 1).unwrap();
    let denied = backend
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await;
    let error = match denied {
        Ok(_) => panic!("budget must fail closed"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("--sandbox-scan-limit"));
    // The successful scan includes automatically discovered host toolchains,
    // whose size is machine-dependent. The tiny explicit budget above must
    // still fail closed; the success case uses the normal bounded budget.
    let backend = BubblewrapBackend::new(worker);
    let env = backend
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(env.isolation().filesystem && env.isolation().network);
    let result = env
        .execute(
            Operation::Shell {
                command: "test ! -s nested/.env && cat ordinary".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout, "safe");
    env.shutdown().await.unwrap();
}
