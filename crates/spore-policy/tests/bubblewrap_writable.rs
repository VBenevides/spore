//! PERM-05: an extra writable root is mounted, and its hooks stay read-only.
use spore_policy::deny_paths::DenyPaths;
use spore_policy::{ExecutionBackend, ExecutionProfile, Operation};
use tokio_util::sync::CancellationToken;

async fn shell(
    environment: &dyn spore_policy::ExecutionEnvironment,
    command: &str,
) -> spore_policy::ExecutionOutput {
    environment
        .execute(
            Operation::Shell {
                command: command.into(),
                timeout_ms: 5000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn e8_a_writable_root_accepts_a_project_write_and_refuses_its_hooks() {
    let workspace = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(other.path().join(".git/hooks")).unwrap();
    std::fs::write(other.path().join(".git/hooks/pre-commit"), "#!/bin/sh\n").unwrap();
    std::fs::write(other.path().join(".git/config"), "[core]\n").unwrap();
    let backend =
        spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let environment = match backend
        .create(ExecutionProfile {
            workspace: workspace.path().into(),
            writable_roots: vec![other.path().into()],
            deny_paths: DenyPaths::empty(),
            ..Default::default()
        })
        .await
    {
        Ok(environment) => environment,
        Err(error) => panic!("Bubblewrap must work for this security gate: {error:?}"),
    };
    let root = other.path().display();
    let output = shell(
        environment.as_ref(),
        &format!("printf project > {root}/src.txt && cat {root}/src.txt"),
    )
    .await;
    assert_eq!(output.stdout.trim(), "project", "{output:?}");
    for path in [".git/hooks/pre-commit", ".git/config"] {
        let output = shell(
            environment.as_ref(),
            &format!("printf x > {root}/{path} 2>/dev/null || echo readonly"),
        )
        .await;
        assert_eq!(output.stdout.trim(), "readonly", "{path}: {output:?}");
    }
    // The hook keeps its content, so the refusal did not truncate it.
    assert_eq!(
        std::fs::read_to_string(other.path().join(".git/hooks/pre-commit")).unwrap(),
        "#!/bin/sh\n"
    );
}
