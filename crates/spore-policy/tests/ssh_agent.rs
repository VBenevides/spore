#![cfg(unix)]

use spore_policy::{ExecutionBackend, ExecutionProfile, Operation, ssh_agent};
use std::{
    os::unix::{fs::symlink, net::UnixListener},
    path::PathBuf,
};
use tokio_util::sync::CancellationToken;

#[test]
fn validates_only_explicit_owned_sockets_outside_shared_roots() {
    let workspace = tempfile::tempdir().unwrap();
    let agent = tempfile::tempdir().unwrap();
    let socket = agent.path().join("agent.sock");
    let _listener = UnixListener::bind(&socket).unwrap();
    let mut profile = ExecutionProfile {
        workspace: workspace.path().into(),
        ..Default::default()
    };
    assert_eq!(ssh_agent::validate(&profile).unwrap(), None);
    profile.ssh_agent = Some(socket.clone());
    assert_eq!(
        ssh_agent::validate(&profile).unwrap(),
        Some(socket.canonicalize().unwrap())
    );
    let alias = agent.path().join("alias.sock");
    symlink(&socket, &alias).unwrap();
    profile.ssh_agent = Some(alias);
    assert_eq!(
        ssh_agent::validate(&profile).unwrap(),
        Some(socket.canonicalize().unwrap())
    );

    let file = agent.path().join("regular");
    std::fs::write(&file, "not a socket").unwrap();
    for invalid in [
        PathBuf::new(),
        PathBuf::from("relative.sock"),
        agent.path().join("missing"),
        file,
        agent.path().into(),
    ] {
        profile.ssh_agent = Some(invalid.clone());
        assert!(
            ssh_agent::validate(&profile).is_err(),
            "accepted {invalid:?}"
        );
    }
    profile.ssh_agent = Some(socket);
    profile.workspace = agent.path().into();
    assert!(ssh_agent::validate(&profile).is_err());
    profile.workspace = workspace.path().into();
    profile.read_only_roots = vec![agent.path().into()];
    assert!(ssh_agent::validate(&profile).is_err());
    profile.read_only_roots.clear();
    profile.writable_roots = vec![agent.path().into()];
    assert!(ssh_agent::validate(&profile).is_err());
    // Resolve roots as well as the socket, so symlinks cannot hide overlap.
    let alias = workspace.path().join("agent-root");
    symlink(agent.path(), &alias).unwrap();
    profile.writable_roots = vec![alias];
    assert!(ssh_agent::validate(&profile).is_err());
}

#[test]
fn rejects_socket_owned_by_another_user() {
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("SKIP ownership mutation: requires root to chown the fake socket");
        return;
    }
    let workspace = tempfile::tempdir().unwrap();
    let agent = tempfile::tempdir().unwrap();
    let socket = agent.path().join("agent.sock");
    let _listener = UnixListener::bind(&socket).unwrap();
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(socket.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::chown(name.as_ptr(), 65534, u32::MAX) }, 0);
    let profile = ExecutionProfile {
        workspace: workspace.path().into(),
        ssh_agent: Some(socket),
        ..Default::default()
    };
    assert!(
        ssh_agent::validate(&profile)
            .unwrap_err()
            .to_string()
            .contains("owned")
    );
}

#[tokio::test]
async fn missing_socket_fails_at_environment_creation() {
    let workspace = tempfile::tempdir().unwrap();
    let backend = spore_policy::bubblewrap::BubblewrapBackend::new("/not/a/worker".into());
    let result = backend
        .create(ExecutionProfile {
            workspace: workspace.path().into(),
            ssh_agent: Some(PathBuf::new()),
            ..Default::default()
        })
        .await;
    assert!(
        matches!(result, Err(spore_policy::ExecutionError::Denied(message)) if message.contains("SSH agent"))
    );
}

#[tokio::test]
async fn containers_explicitly_refuse_forwarding_before_starting_engine() {
    for engine in ["docker", "podman"] {
        let workspace = tempfile::tempdir().unwrap();
        let agent = tempfile::tempdir().unwrap();
        let socket = agent.path().join("agent.sock");
        let _listener = UnixListener::bind(&socket).unwrap();
        let runtime = spore_policy::container::Runtime::new(engine, "local-image").unwrap();
        let backend = spore_policy::bubblewrap::BubblewrapBackend::new("/not/a/worker".into())
            .with_container(runtime);
        let result = backend
            .create(ExecutionProfile {
                workspace: workspace.path().into(),
                ssh_agent: Some(socket),
                ..Default::default()
            })
            .await;
        assert!(
            matches!(result, Err(spore_policy::ExecutionError::Denied(message)) if message.contains("unsupported by Docker/Podman"))
        );
    }
}

#[tokio::test]
async fn bubblewrap_exposes_fixed_socket_without_ssh_files_or_env_override() {
    let probe = std::process::Command::new("bwrap")
        .args([
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
            "--ro-bind",
            "/",
            "/",
            "/bin/true",
        ])
        .output();
    match probe {
        Ok(output) if output.status.success() => {}
        other => {
            eprintln!("SKIP Bubblewrap SSH-agent integration: namespaces unavailable: {other:?}");
            return;
        }
    }
    let workspace = tempfile::tempdir().unwrap();
    std::fs::create_dir(workspace.path().join(".ssh")).unwrap();
    std::fs::write(workspace.path().join(".ssh/id_ed25519"), "fake private key").unwrap();
    let agent = tempfile::tempdir().unwrap();
    let socket = agent.path().join("agent.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let listener = tokio::net::UnixListener::from_std(listener).unwrap();
    let fake_agent = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            let (mut connection, _) = listener.accept().await.unwrap();
            let mut request = [0; 5];
            connection.read_exact(&mut request).await.unwrap();
            assert_eq!(request, [0, 0, 0, 1, 11], "SSH_AGENTC_REQUEST_IDENTITIES");
            connection
                .write_all(&[0, 0, 0, 5, 12, 0, 0, 0, 0])
                .await
                .unwrap();
        })
        .await
        .unwrap();
    });
    std::fs::create_dir(agent.path().join(".ssh")).unwrap();
    std::fs::write(
        agent.path().join(".ssh/known_hosts"),
        "# omitted private comment\ngithub.com ssh-ed25519 YWJjZA==\n",
    )
    .unwrap();
    let backend =
        spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    for enabled in [false, true] {
        let environment = backend
            .create(ExecutionProfile {
                workspace: workspace.path().into(),
                ssh_agent: enabled.then(|| socket.clone()),
                deny_home: Some(agent.path().into()),
                shared_environment: [("SSH_AUTH_SOCK".into(), "/injected.sock".into())].into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let command = if enabled {
            "test \"$SSH_AUTH_SOCK\" = /run/spore-ssh-agent.sock && test -S \"$SSH_AUTH_SOCK\" && test ! -e /workspace/.ssh/id_ed25519 && grep -q '^github.com ssh-ed25519 YWJjZA==$' /etc/ssh/ssh_known_hosts && ! grep -q 'private comment' /etc/ssh/ssh_known_hosts && ! touch /etc/ssh/ssh_known_hosts && { ssh-add -l; test \"$?\" = 1; }"
        } else {
            "test -z \"${SSH_AUTH_SOCK:-}\" && test ! -e /run/spore-ssh-agent.sock && test ! -e /workspace/.ssh/id_ed25519 && test ! -e /etc/ssh/ssh_known_hosts"
        };
        let result = environment
            .execute(
                Operation::Shell {
                    command: command.into(),
                    timeout_ms: 5000,
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.exit_code, 0, "enabled={enabled}: {result:?}");
        environment.shutdown().await.unwrap();
    }
    fake_agent.await.unwrap();
}
