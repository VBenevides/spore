use spore_policy::*;
#[cfg(all(target_os = "linux", feature = "sandbox-tests"))]
use tokio_util::sync::CancellationToken;
#[test]
fn runtimes_and_image_identifiers_fail_closed() {
    assert!(container::Runtime::new("other", "image").is_err());
    for image in ["", "-option", "image;command", "image name", "image\nother"] {
        assert!(container::Runtime::new("docker", image).is_err());
    }
    assert!(container::Runtime::new("podman", "registry.example/image:tag").is_ok());
}
#[cfg(all(target_os = "linux", feature = "sandbox-tests"))]
#[tokio::test]
async fn docker_confines_worker_paths_and_cleans_up_cancelled_work() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join(".env"), "sensitive fixture").unwrap();
    let backend = bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into())
        .with_container(container::Runtime::new("docker", "python:3.14-slim").unwrap());
    let environment = backend
        .create(ExecutionProfile {
            workspace: work.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(environment.isolation().backend, "docker");
    let result = environment
        .execute(
            Operation::Shell {
                command: "printf fixture > file; cat .env; test ! -S /var/run/docker.sock".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!result.stdout.contains("sensitive fixture"));
    assert_eq!(
        std::fs::read_to_string(work.join("file")).unwrap(),
        "fixture"
    );
    let outside = root.path().join("forbidden");
    let result = environment
        .execute(
            Operation::Shell {
                command: format!("printf no > '{}'", outside.display()),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_ne!(result.exit_code, 0);
    assert!(!outside.exists());
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let started = work.join("job-started");
    let watcher = tokio::spawn(async move {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !started.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        stop.cancel();
    });
    assert!(
        environment
            .execute(
                Operation::Shell {
                    command: "printf started > job-started; sleep 30".into(),
                    timeout_ms: 30000
                },
                cancel
            )
            .await
            .is_err()
    );
    watcher.await.unwrap();
    environment.shutdown().await.unwrap();
    let check = std::process::Command::new("/usr/bin/docker")
        .args([
            "--host",
            "unix:///var/run/docker.sock",
            "container",
            "ls",
            "--all",
            "--filter",
            &format!("name=spore-{}-", std::process::id()),
            "--format",
            "{{.Names}}",
        ])
        .output()
        .unwrap();
    assert!(check.status.success());
    assert!(
        check.stdout.is_empty(),
        "worker container remained after cancellation"
    );
}
