//! PERM-09: the download folder is readable, not writable, and not executable.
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
async fn the_download_folder_is_readable_read_only_and_not_executable() {
    let workspace = tempfile::tempdir().unwrap();
    let folder = workspace.path().join(".agent-work/downloads");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("payload.txt"), "downloaded").unwrap();
    let script = folder.join("run.sh");
    std::fs::write(&script, "#!/bin/sh\nprintf EXECUTED\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let backend =
        spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let environment = match backend
        .create(ExecutionProfile {
            workspace: workspace.path().into(),
            download_dir: Some(folder.clone()),
            deny_paths: DenyPaths::empty(),
            ..Default::default()
        })
        .await
    {
        Ok(environment) => environment,
        Err(error) => panic!("Bubblewrap must work for this security gate: {error:?}"),
    };
    // The folder is readable inside the sandbox.
    let output = shell(
        environment.as_ref(),
        "cat .agent-work/downloads/payload.txt",
    )
    .await;
    assert_eq!(output.stdout.trim(), "downloaded");
    // It is not writable.
    let output = shell(
        environment.as_ref(),
        "printf x > .agent-work/downloads/new.txt 2>/dev/null || echo readonly",
    )
    .await;
    assert_eq!(output.stdout.trim(), "readonly", "{output:?}");
    // A direct execution fails, because the mount carries noexec.
    let output = shell(
        environment.as_ref(),
        ".agent-work/downloads/run.sh 2>/dev/null || echo not-executable",
    )
    .await;
    assert_eq!(output.stdout.trim(), "not-executable", "{output:?}");
    // LIMIT: an interpreter still reads the file. The guard asks for this in
    // lax and strict, and denies it in off. The mount cannot stop it alone.
    let output = shell(environment.as_ref(), "sh .agent-work/downloads/run.sh").await;
    assert_eq!(output.stdout.trim(), "EXECUTED", "{output:?}");
}
