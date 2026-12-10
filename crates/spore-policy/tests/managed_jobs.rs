use spore_policy::*;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn managed_output_survives_deadlines_and_has_no_ephemeral_log_reference() {
    let workspace = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: workspace.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::ManagedShell {
                live: None,
                command: "printf before; sleep 10".into(),
                timeout_ms: 100,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.exit_code, 124);
    assert_eq!(output.stdout, "before");
    assert!(output.stderr.contains("deadline"));
    let output = env
        .execute(
            Operation::ManagedShell {
                live: None,
                command: "printf 'HEAD-MARK\\n'; head -c 200000 /dev/zero | tr '\\0' x; printf '\\nTAIL-MARK-END\\n'".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.exit_code, 0);
    assert!(output.truncated);
    assert!(
        output.stdout.starts_with("HEAD-MARK\n"),
        "{:?}",
        output.stdout
    );
    assert!(
        output.stdout.ends_with("TAIL-MARK-END\n"),
        "{:?}",
        output.stdout
    );
    assert!(
        output.stdout.contains("[output truncated: first"),
        "{:?}",
        output.stdout
    );
    assert!(
        output.stdout.len() <= 32_768 + 128,
        "visible output exceeded its budget: {}",
        output.stdout.len()
    );
    assert!(!output.stdout.contains("Full output:"));
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn managed_shell_allows_a_day_and_rejects_longer() {
    let workspace = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: workspace.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::ManagedShell {
                live: None,
                command: "true".into(),
                timeout_ms: 86_400_000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.exit_code, 0);
    let error = env
        .execute(
            Operation::ManagedShell {
                live: None,
                command: "true".into(),
                timeout_ms: 86_400_001,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, ExecutionError::Denied(ref message) if message.contains("1..86400000")),
        "{error}"
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn normal_shell_keeps_the_two_minute_ceiling() {
    let workspace = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: workspace.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::Shell {
                command: "true".into(),
                timeout_ms: MAX_COMMAND_TIMEOUT_MS,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.exit_code, 0);
    let error = env
        .execute(
            Operation::Shell {
                command: "true".into(),
                timeout_ms: MAX_COMMAND_TIMEOUT_MS + 1,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, ExecutionError::Denied(ref message) if message.contains("1..3600000")),
        "{error}"
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn managed_job_scratch_survives_into_a_later_normal_shell() {
    let workspace = tempfile::tempdir().unwrap();
    let base = tempfile::tempdir().unwrap();
    let home = base.path().join("trial-home");
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: workspace.path().into(),
            home: Some(home.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let job = env
        .execute(
            Operation::ManagedShell {
                live: None,
                command: "printf job-write > \"$HOME/job-marker\"; cat \"$HOME/job-marker\"".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(job.exit_code, 0);
    assert_eq!(job.stdout, "job-write");
    assert_eq!(
        std::fs::read_to_string(home.join("job-marker")).unwrap(),
        "job-write"
    );
    let shell = env
        .execute(
            Operation::Shell {
                command: "cat \"$HOME/job-marker\"".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(shell.exit_code, 0);
    assert_eq!(shell.stdout, "job-write");
    env.shutdown().await.unwrap();
}

#[cfg(all(unix, feature = "sandbox-tests"))]
#[tokio::test]
async fn isolated_managed_jobs_preserve_output_and_cannot_write_host_state() {
    let workspace = tempfile::tempdir().unwrap();
    let host = tempfile::tempdir().unwrap();
    let backend = bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let env = backend
        .create(ExecutionProfile {
            workspace: workspace.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::ManagedShell {
                live: None,
                command: "printf before; sleep 10".into(),
                timeout_ms: 100,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.exit_code, 124);
    assert_eq!(output.stdout, "before");
    let target = host.path().join("escaped");
    let output = env
        .execute(
            Operation::ManagedShell {
                live: None,
                command: format!("printf secret > {}", target.display()),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_ne!(output.exit_code, 0);
    assert!(!target.exists());
    env.shutdown().await.unwrap();
}

#[cfg(all(unix, feature = "sandbox-tests"))]
#[tokio::test]
async fn isolated_live_jobs_keep_host_state_read_only_and_persist_output() {
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let jobs = home.path().join(".spore/jobs/session/live");
    std::fs::create_dir_all(&jobs).unwrap();
    let protected = home.path().join(".spore/control");
    std::fs::write(&protected, "unchanged").unwrap();
    let backend = bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let env = backend
        .create(ExecutionProfile {
            workspace: workspace.path().into(),
            home: Some(home.path().into()),
            read_only_home: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let base = jobs.join("build");
    let output = env.execute(Operation::ManagedShell {
        live: Some(base.clone()),
        command: "printf before; printf diagnostic >&2; if printf changed > \"$HOME/.spore/control\" 2>/dev/null; then exit 42; fi; printf after".into(),
        timeout_ms: 2000,
    }, CancellationToken::new()).await.unwrap();
    assert_eq!(output.exit_code, 0, "{output:?}");
    assert_eq!(output.stdout, "beforeafter");
    assert_eq!(
        std::fs::read_to_string(base.with_extension("stdout")).unwrap(),
        "beforeafter"
    );
    assert!(
        std::fs::read_to_string(base.with_extension("stderr"))
            .unwrap()
            .starts_with("diagnostic")
    );
    assert_eq!(std::fs::read_to_string(protected).unwrap(), "unchanged");
    let output = env
        .execute(
            Operation::ManagedShell {
                live: Some(jobs.join("timeout")),
                command: "printf retained; sleep 10".into(),
                timeout_ms: 100,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.exit_code, 124);
    assert_eq!(
        std::fs::read_to_string(jobs.join("timeout.stdout")).unwrap(),
        "retained"
    );
    env.shutdown().await.unwrap();
}
