//! SBX-05: the timeout range of a job and the text of a launch failure.
use spore_policy::{ExecutionBackend, ExecutionError, ExecutionProfile, Operation};
use tokio_util::sync::CancellationToken;

async fn sandbox() -> std::sync::Arc<dyn spore_policy::ExecutionEnvironment> {
    let workspace = tempfile::tempdir().unwrap();
    let backend =
        spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    match backend
        .create(ExecutionProfile {
            workspace: workspace.keep(),
            ..Default::default()
        })
        .await
    {
        Ok(environment) => environment,
        Err(error) => panic!("Bubblewrap must work for this test: {error:?}"),
    }
}

fn job(timeout_ms: u64) -> Operation {
    Operation::ManagedShell {
        command: "echo ran".into(),
        timeout_ms,
        live: None,
    }
}

#[tokio::test]
async fn e1_a_job_of_one_hour_is_accepted_through_bubblewrap() {
    let environment = sandbox().await;
    // These values failed before the fix. The outer process added a margin to
    // the timeout and then refused a value above 3596000.
    for timeout in [1, 3_596_000, 3_596_001, 3_600_000, 3_600_001, 86_400_000] {
        let output = environment
            .execute(job(timeout), CancellationToken::new())
            .await
            .unwrap_or_else(|error| panic!("timeout {timeout}: {error}"));
        assert_eq!(output.stdout.trim(), "ran", "timeout {timeout}");
    }
}

#[tokio::test]
async fn e2_e3_a_value_outside_the_range_names_the_real_maximum() {
    let environment = sandbox().await;
    for timeout in [86_400_001] {
        let error = environment
            .execute(job(timeout), CancellationToken::new())
            .await
            .expect_err("outside the range");
        let text = error.to_string();
        assert!(text.contains("1..86400000"), "{timeout}: {text}");
        assert!(
            !text.contains("3600000"),
            "the text names the job range, not the shell range: {text}"
        );
    }
}

#[tokio::test]
async fn e4_a_zero_timeout_runs_without_a_deadline() {
    let environment = sandbox().await;
    // Zero is a service: it has no deadline and runs until a stop.
    let output = environment
        .execute(job(0), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(output.stdout.trim(), "ran");
}

#[tokio::test]
async fn a_synchronous_shell_accepts_pi_deadlines_through_bubblewrap() {
    let environment = sandbox().await;
    let accepted = environment
        .execute(
            Operation::Shell {
                command: "echo ran".into(),
                timeout_ms: spore_policy::MAX_SHELL_TIMEOUT_MS,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(accepted.stdout.trim(), "ran");
    let error = environment
        .execute(
            Operation::Shell {
                command: "echo ran".into(),
                timeout_ms: spore_policy::MAX_SHELL_TIMEOUT_MS + 1,
            },
            CancellationToken::new(),
        )
        .await
        .expect_err("a shell may not pass the Pi timer maximum");
    assert!(error.to_string().contains("1..2147483647"), "{error}");
    let output = environment
        .execute(
            Operation::Shell {
                command: "echo no-deadline".into(),
                timeout_ms: 0,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.stdout.trim(), "no-deadline");
}

async fn direct(
    workspace: std::path::PathBuf,
) -> std::sync::Arc<dyn spore_policy::ExecutionEnvironment> {
    spore_policy::select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace,
            ..Default::default()
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn e4_a_missing_working_directory_is_named() {
    let root = tempfile::tempdir().unwrap();
    let gone = root.path().join("gone-directory");
    std::fs::create_dir(&gone).unwrap();
    let environment = direct(gone.clone()).await;
    std::fs::remove_dir(&gone).unwrap();
    let error = environment
        .execute(
            Operation::Shell {
                command: "true".into(),
                timeout_ms: 5000,
            },
            CancellationToken::new(),
        )
        .await
        .expect_err("the directory is gone");
    let text = error.to_string();
    assert!(text.contains("command did not start"), "{text}");
    assert!(text.contains("working directory"), "{text}");
    assert!(text.contains("gone-directory"), "{text}");
    assert!(
        !text.contains("os error"),
        "the bare OS text is replaced: {text}"
    );
    assert!(matches!(error, ExecutionError::Failed(_)), "{error:?}");
}
