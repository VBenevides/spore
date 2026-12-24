//! PERM-09: the download folder is writable, readable, and not executable.
use spore_policy::deny_paths::DenyPaths;
use spore_policy::{ExecutionBackend, ExecutionProfile, Operation};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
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

async fn environment(
    workspace: &tempfile::TempDir,
) -> std::sync::Arc<dyn spore_policy::ExecutionEnvironment> {
    let folder = workspace.path().join(".agent-work/downloads");
    std::fs::create_dir_all(&folder).unwrap();
    let backend =
        spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    match backend
        .create(ExecutionProfile {
            workspace: workspace.path().into(),
            download_dir: Some(folder),
            network: true,
            deny_paths: DenyPaths::empty(),
            ..Default::default()
        })
        .await
    {
        Ok(environment) => environment,
        Err(error) => panic!("Bubblewrap must work for this security gate: {error:?}"),
    }
}

#[tokio::test]
async fn the_download_folder_is_writable_readable_and_not_executable() {
    let workspace = tempfile::tempdir().unwrap();
    let folder = workspace.path().join(".agent-work/downloads");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("payload.txt"), "downloaded").unwrap();
    std::fs::write(folder.join("existing.txt"), "old").unwrap();
    let script = folder.join("run.sh");
    std::fs::write(&script, "#!/bin/sh\nprintf EXECUTED\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let environment = environment(&workspace).await;
    // The folder is readable inside the sandbox.
    let output = shell(
        environment.as_ref(),
        "cat .agent-work/downloads/payload.txt",
    )
    .await;
    assert_eq!(output.stdout.trim(), "downloaded");
    // A safe download can write its file into the folder.
    let output = shell(
        environment.as_ref(),
        "printf new > .agent-work/downloads/new.txt",
    )
    .await;
    assert_eq!(output.exit_code, 0, "{output:?}");
    assert_eq!(
        std::fs::read_to_string(folder.join("new.txt")).unwrap(),
        "new"
    );
    let output = shell(
        environment.as_ref(),
        "printf newer > .agent-work/downloads/existing.txt",
    )
    .await;
    assert_eq!(output.exit_code, 0, "{output:?}");
    assert_eq!(
        std::fs::read_to_string(folder.join("existing.txt")).unwrap(),
        "newer"
    );
    // A write outside the folder remains refused.
    let output = shell(
        environment.as_ref(),
        "printf x > /proc/spore-download-escape 2>/dev/null || echo denied",
    )
    .await;
    assert_eq!(output.stdout.trim(), "denied", "{output:?}");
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

async fn serve_once(
    status: &'static str,
    body: &'static str,
) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 1024];
        let _ = stream.read(&mut request).await;
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    });
    (port, server)
}

#[tokio::test]
async fn a_safe_curl_download_writes_into_the_folder() {
    let (port, server) = serve_once("200 OK", "downloaded").await;
    let workspace = tempfile::tempdir().unwrap();
    let folder = workspace.path().join(".agent-work/downloads");
    let environment = environment(&workspace).await;
    let output = shell(
        environment.as_ref(),
        &format!(
            "curl -sS --noproxy '*' -o .agent-work/downloads/k6.tgz http://127.0.0.1:{port}/k6.tgz"
        ),
    )
    .await;
    assert_eq!(output.exit_code, 0, "{output:?}");
    assert_eq!(
        std::fs::read_to_string(folder.join("k6.tgz")).unwrap(),
        "downloaded"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn a_download_server_error_fails_without_a_complete_file() {
    let (port, server) = serve_once("500 Internal Server Error", "failed").await;
    let workspace = tempfile::tempdir().unwrap();
    let folder = workspace.path().join(".agent-work/downloads");
    let environment = environment(&workspace).await;
    let output = shell(
        environment.as_ref(),
        &format!(
            "curl -fsS --noproxy '*' -o .agent-work/downloads/k6.tgz http://127.0.0.1:{port}/k6.tgz"
        ),
    )
    .await;
    assert_ne!(output.exit_code, 0, "{output:?}");
    assert!(!folder.join("k6.tgz").exists());
    server.await.unwrap();
}

#[tokio::test]
async fn a_missing_download_folder_fails_the_write() {
    let workspace = tempfile::tempdir().unwrap();
    let folder = workspace.path().join("missing/downloads");
    let backend =
        spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let environment = backend
        .create(ExecutionProfile {
            workspace: workspace.path().into(),
            download_dir: Some(folder),
            network: true,
            deny_paths: DenyPaths::empty(),
            ..Default::default()
        })
        .await
        .expect("Bubblewrap must work for this security gate");
    let output = shell(
        environment.as_ref(),
        "printf x > .agent-work/downloads/x 2>&1",
    )
    .await;
    assert_ne!(output.exit_code, 0, "{output:?}");
    assert!(!output.stderr.is_empty(), "{output:?}");
}
