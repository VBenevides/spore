use spore_policy::*;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn explicitly_shared_environment_reaches_a_sandboxed_shell_without_visible_home() {
    let root = tempfile::tempdir().unwrap();
    let backend = bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let environment = backend
        .create(ExecutionProfile {
            workspace: root.path().into(),
            shared_environment: [("SONAR_TOKEN".into(), "test-token".into())].into(),
            ..Default::default()
        })
        .await
        .expect("Bubblewrap and user namespaces must work for this gate");
    let output = environment
        .execute(
            Operation::Shell {
                command: "printf '%s' \"$SONAR_TOKEN\"".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.stdout, "test-token");
    environment.shutdown().await.unwrap();
}

#[tokio::test]
async fn bubblewrap_confines_file_tools_and_shell_commands() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(".env"), "secret").unwrap();
    std::fs::write(outside.path().join("secret"), "outside-secret").unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret"), root.path().join("escape")).unwrap();
    let backend = bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let env = backend
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .expect(
            "Bubblewrap must be installed and user namespaces must work for this security gate",
        );
    assert!(env.isolation().filesystem);
    assert!(env.isolation().network);
    let output = env
        .execute(
            Operation::Shell {
                command: format!(
                    "test ! -r {}/secret && test ! -r escape && test ! -s .env && printf safe",
                    outside.path().display()
                ),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.stdout, "safe");
    env.execute(
        Operation::Write {
            path: "created".into(),
            content: "ok".into(),
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("created")).unwrap(),
        "ok"
    );
    assert!(
        env.execute(
            Operation::Read {
                path: outside.path().join("secret").display().to_string(),
                offset: 1,
                limit: 1
            },
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    assert!(
        env.execute(
            Operation::Write {
                path: "escape".into(),
                content: "bad".into()
            },
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(outside.path().join("secret")).unwrap(),
        "outside-secret"
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn discovered_toolchains_run_read_only_with_private_caches() {
    let root = tempfile::tempdir().unwrap();
    let backend = bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let env = backend
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut tested = 0;
    for (tool, argument) in [
        ("python3", "--version"),
        ("go", "version"),
        ("cargo", "--version"),
        ("node", "--version"),
        ("tsc", "--version"),
        ("ouro", "version"),
    ] {
        if !std::env::split_paths(&path).any(|directory| directory.join(tool).is_file()) {
            continue;
        }
        let output = env
            .execute(
                Operation::Shell {
                    command: format!(
                        "{tool} {argument} && test ! -w \"$(readlink -f \"$(command -v {tool})\")\""
                    ),
                    timeout_ms: 15000,
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(output.exit_code, 0, "{tool}: {output:?}");
        tested += 1;
    }
    assert!(
        tested > 0,
        "the sandbox gate needs at least one installed toolchain"
    );
    let output = env
        .execute(
            Operation::Shell {
                command: "test \"$HOME\" = /output/home && test -z \"${OPENAI_API_KEY+x}\" && test \"$CARGO_HOME\" = /output/toolchains/cargo && touch \"$CARGO_HOME/private-cache\"".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.exit_code, 0, "{output:?}");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn reference_mounts_are_read_only_and_network_is_separate() {
    let root = tempfile::tempdir().unwrap();
    let refs = tempfile::tempdir().unwrap();
    std::fs::write(refs.path().join("code"), "reference").unwrap();
    let backend = bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let env = backend
        .create(ExecutionProfile {
            workspace: root.path().into(),
            read_only_roots: vec![refs.path().into()],
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::Shell {
                command: "cat /references/0/code; echo bad > /references/0/code".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_ne!(output.exit_code, 0);
    assert!(output.stdout.contains("reference"));
    let host_namespace = std::fs::read_link("/proc/self/ns/net").unwrap();
    let output = env
        .execute(
            Operation::Shell {
                command: "readlink /proc/self/ns/net".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_ne!(output.stdout.trim(), host_namespace.to_str().unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let output = env.execute(Operation::Shell {
        command: format!("python3 -c 'import socket; socket.create_connection((\"127.0.0.1\", {port}), timeout=0.2)'"), timeout_ms: 1000,
    }, CancellationToken::new()).await.unwrap();
    assert_ne!(output.exit_code, 0);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(refs.path().join("code")).unwrap(),
        "reference"
    );
}

#[tokio::test]
async fn absolute_workspace_paths_work_like_relative_paths() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("note.txt"), "alpha").unwrap();
    std::fs::write(outside.path().join("secret"), "outside-secret").unwrap();
    let backend = bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let env = backend
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .expect("Bubblewrap must be installed for this gate");
    let absolute = root.path().join("note.txt").display().to_string();
    let read = env
        .execute(
            Operation::Read {
                path: absolute.clone(),
                offset: 1,
                limit: 10,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(read.stdout.contains("alpha"));
    let shell = env
        .execute(
            Operation::Shell {
                command: format!(
                    "cat {absolute} && printf x > {}/made && test ! -r {}/secret",
                    root.path().display(),
                    outside.path().display()
                ),
                timeout_ms: 2000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(shell.stdout.contains("alpha"));
    assert_eq!(
        std::fs::read_to_string(root.path().join("made")).unwrap(),
        "x"
    );
    env.shutdown().await.unwrap();
}
