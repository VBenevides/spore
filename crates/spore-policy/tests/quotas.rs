use spore_policy::{
    ExecutionProfile, Operation,
    quota::{MIB, QuotaRequest},
};
use tokio_util::sync::CancellationToken;

fn profile(root: &std::path::Path, quota: QuotaRequest) -> ExecutionProfile {
    ExecutionProfile {
        workspace: root.into(),
        quota,
        ..Default::default()
    }
}

#[tokio::test]
async fn aggregate_process_quota_denies_extra_operations_and_recovers() {
    let root = tempfile::tempdir().unwrap();
    let marker = root.path().join("started");
    let env = spore_policy::select_backend("none")
        .unwrap()
        .create(profile(
            root.path(),
            QuotaRequest {
                max_processes: Some(1),
                ..Default::default()
            },
        ))
        .await
        .unwrap();
    assert_eq!(env.quota().aggregate_processes, Some(1));
    let command = format!("touch {} && sleep 1", marker.display());
    let first = tokio::spawn({
        let env = env.clone();
        let command = command.clone();
        async move {
            env.execute(
                Operation::ManagedShell {
                    live: None,
                    command,
                    timeout_ms: 10_000,
                },
                CancellationToken::new(),
            )
            .await
        }
    });
    for _ in 0..200 {
        if marker.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(marker.exists(), "first operation did not start");
    let second = env
        .execute(
            Operation::Shell {
                command: "true".into(),
                timeout_ms: 5_000,
            },
            CancellationToken::new(),
        )
        .await;
    let error = second.expect_err("second concurrent operation must be denied");
    assert!(
        error.to_string().contains("execution quota reached"),
        "{error}"
    );
    first.await.unwrap().unwrap();
    env.execute(
        Operation::Shell {
            command: "true".into(),
            timeout_ms: 5_000,
        },
        CancellationToken::new(),
    )
    .await
    .expect("quota permit must be released when an operation ends");
}

#[tokio::test]
async fn limits_a_backend_cannot_enforce_are_refused_before_execution() {
    let root = tempfile::tempdir().unwrap();
    let error = spore_policy::select_backend("none")
        .unwrap()
        .create(profile(
            root.path(),
            QuotaRequest {
                memory_bytes: Some(64 * MIB),
                ..Default::default()
            },
        ))
        .await
        .err()
        .expect("unenforceable memory quota must be refused");
    assert!(error.to_string().contains("memory_bytes"), "{error}");
    let error = spore_policy::select_backend("none")
        .unwrap()
        .create(profile(
            root.path(),
            QuotaRequest {
                tmp_bytes: Some(4 * MIB),
                ..Default::default()
            },
        ))
        .await
        .err()
        .expect("unenforceable temporary-storage quota must be refused");
    assert!(error.to_string().contains("tmp_bytes"), "{error}");
    let env = spore_policy::select_backend("none")
        .unwrap()
        .create(profile(root.path(), QuotaRequest::default()))
        .await
        .unwrap();
    assert!(env.quota().request.is_empty());
    assert_eq!(env.quota().aggregate_memory_bytes, None);
}

#[test]
fn container_limit_arguments_replace_defaults_only_with_explicit_quotas() {
    let defaults = spore_policy::container::limit_arguments(QuotaRequest::default());
    assert_eq!(
        defaults,
        [
            "--pids-limit",
            "128",
            "--memory",
            "1073741824",
            "--cpus",
            "1.000"
        ]
        .iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
    );
    let explicit = spore_policy::container::limit_arguments(QuotaRequest {
        memory_bytes: Some(256 * MIB),
        cpu_millis: Some(500),
        ..Default::default()
    });
    assert_eq!(
        explicit,
        [
            "--pids-limit",
            "128",
            "--memory",
            "268435456",
            "--cpus",
            "0.500"
        ]
        .iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
    );
    let tmpfs = spore_policy::container::tmpfs_arguments(QuotaRequest {
        tmp_bytes: Some(2 * MIB),
        ..Default::default()
    });
    assert_eq!(tmpfs[1], "/tmp:rw,nosuid,nodev,size=2097152,mode=1777");
    assert_eq!(
        tmpfs[3],
        "/home/agent:rw,nosuid,nodev,size=16777216,mode=1777"
    );
}
