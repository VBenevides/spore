use spore_policy::{ExecutionEnvironment, ExecutionProfile, Operation};
use tokio_util::sync::CancellationToken;

async fn environment(
    workspace: &std::path::Path,
    captures: &std::path::Path,
) -> std::sync::Arc<dyn ExecutionEnvironment> {
    spore_policy::select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: workspace.into(),
            scratch: Some(captures.into()),
            read_only_roots: vec![captures.into()],
            ..Default::default()
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn shell_output_above_eight_mib_finishes_and_retains_complete_streams() {
    let root = tempfile::tempdir().unwrap();
    let captures = tempfile::tempdir().unwrap();
    let env = environment(root.path(), captures.path()).await;
    let output = env.execute(Operation::Shell {
        command: "head -c 9437184 /dev/zero | tr '\\000' x; printf '\\nstdout-end\\n'; head -c 9437184 /dev/zero | tr '\\000' y >&2; printf '\\nstderr-end\\n' >&2; printf once > marker".into(),
        timeout_ms: 10_000,
    }, CancellationToken::new()).await.unwrap();
    assert_eq!(output.exit_code, 0);
    assert!(output.truncated);
    assert!(output.stdout.ends_with("stdout-end\n"));
    assert!(output.stderr.contains("stderr-end"));
    assert!(output.stdout.len() <= 50 * 1024);
    let path = output
        .stderr
        .split("Full output: ")
        .nth(1)
        .unwrap()
        .split(" (private")
        .next()
        .unwrap();
    assert_eq!(
        std::fs::metadata(format!("{path}/stdout")).unwrap().len(),
        9_437_184 + 12
    );
    assert_eq!(
        std::fs::metadata(format!("{path}/stderr")).unwrap().len(),
        9_437_184 + 12
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("marker")).unwrap(),
        "once"
    );
}

#[tokio::test]
async fn shell_without_a_deadline_still_obeys_cancellation() {
    let root = tempfile::tempdir().unwrap();
    let captures = tempfile::tempdir().unwrap();
    let env = environment(root.path(), captures.path()).await;
    let cancel = CancellationToken::new();
    let future = env.execute(
        Operation::Shell {
            command: "printf started > marker; sleep 30; printf forbidden > after".into(),
            timeout_ms: 0,
        },
        cancel.clone(),
    );
    let cancellation = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(future, cancellation);
    assert!(matches!(
        result,
        Err(spore_policy::ExecutionError::Cancelled)
    ));
    assert!(!root.path().join("after").exists());
    let output = env
        .execute(
            Operation::Shell {
                command: "printf no-deadline".into(),
                timeout_ms: 0,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.stdout, "no-deadline");
}

#[tokio::test]
async fn shell_preview_keeps_the_tail_and_at_most_two_thousand_lines() {
    let root = tempfile::tempdir().unwrap();
    let captures = tempfile::tempdir().unwrap();
    let env = environment(root.path(), captures.path()).await;
    let output = env
        .execute(
            Operation::Shell {
                command: "seq 1 3000".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.truncated);
    assert!(output.stdout.ends_with("3000\n"));
    assert!(output.stdout.lines().count() <= 2000);
    assert!(!output.stdout.starts_with("1\n"));
}
