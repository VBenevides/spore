//! Recovery captures use the private output mount, not the host or shell /tmp.
use spore_policy::{ExecutionBackend, ExecutionEnvironment, ExecutionProfile, Operation};
use std::{path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

async fn environment(workspace: &Path) -> Arc<dyn ExecutionEnvironment> {
    spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into())
        .create(ExecutionProfile {
            workspace: workspace.into(),
            ..Default::default()
        })
        .await
        .expect("Bubblewrap and user namespaces must work for this security gate")
}

fn capture_path(text: &str) -> String {
    text.split("Full output: ")
        .nth(1)
        .expect("a recovery capture must be advertised")
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned()
}

async fn read(environment: &dyn ExecutionEnvironment, path: &str, offset: usize) -> String {
    environment
        .execute(
            Operation::Read {
                path: path.into(),
                offset,
                limit: 1,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .stdout
}

#[tokio::test]
async fn truncated_stdout_and_stderr_are_readable_after_the_worker_exits() {
    let workspace = tempfile::tempdir().unwrap();
    let env = environment(workspace.path()).await;
    let output = env
        .execute(
            Operation::Shell {
                command: "for i in $(seq 1 3000); do printf 'stdout-%s\\n' \"$i\"; printf 'stderr-%s\\n' \"$i\" >&2; done; exit 7".into(),
                timeout_ms: 5000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.truncated);
    assert_eq!(output.exit_code, 7);
    assert!(!output.stdout.contains("stdout-1500\n"));
    let path = capture_path(&output.stderr);
    assert!(path.starts_with("/output/spore-output-"), "{path}");
    let listing = read(env.as_ref(), &path, 1).await;
    assert!(listing.contains("stderr"), "{listing}");
    for stream in ["stdout", "stderr"] {
        let text = read(env.as_ref(), &format!("{path}/{stream}"), 1500).await;
        assert!(text.contains(&format!("1500: {stream}-1500")), "{text}");
    }
    let (host, visible) = env.capture_directory().unwrap();
    let host_capture = host.join(Path::new(&path).strip_prefix(visible).unwrap());
    assert!(host_capture.join("stdout").is_file());
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&host_capture)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    env.shutdown().await.unwrap();
    let root = host.to_path_buf();
    drop(env);
    assert!(!root.exists(), "capture storage belongs to the environment");
}

#[tokio::test]
async fn timeout_recovery_is_readable_without_repeating_the_command() {
    let workspace = tempfile::tempdir().unwrap();
    let env = environment(workspace.path()).await;
    let error = env
        .execute(
            Operation::Shell {
                command: "printf 'once\\n' >> counter; printf 'before-timeout\\n'; printf 'diagnostic\\n' >&2; sleep 10".into(),
                timeout_ms: 200,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("command deadline exceeded"), "{error}");
    let path = capture_path(&error);
    assert!(path.starts_with("/output/spore-output-"), "{path}");
    assert!(
        read(env.as_ref(), &format!("{path}/stdout"), 1)
            .await
            .contains("before-timeout")
    );
    assert!(
        read(env.as_ref(), &format!("{path}/stderr"), 1)
            .await
            .contains("diagnostic")
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("counter")).unwrap(),
        "once\n"
    );
}

#[tokio::test]
async fn captures_do_not_open_other_sessions_host_tmp_or_file_tool_writes() {
    let workspace = tempfile::tempdir().unwrap();
    let first = environment(workspace.path()).await;
    let second = environment(workspace.path()).await;
    let output = first
        .execute(
            Operation::Shell {
                command: "seq 1 10000".into(),
                timeout_ms: 5000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let path = capture_path(&output.stderr);
    let file = format!("{path}/stdout");
    for (env, forbidden) in [
        (second.as_ref(), file.as_str()),
        (first.as_ref(), "/tmp/spore-output-unrelated/stdout"),
        (
            first.as_ref(),
            "/output/../tmp/spore-output-unrelated/stdout",
        ),
    ] {
        assert!(
            env.execute(
                Operation::Read {
                    path: forbidden.into(),
                    offset: 1,
                    limit: 1
                },
                CancellationToken::new()
            )
            .await
            .is_err(),
            "{forbidden}"
        );
    }
    assert!(
        first
            .execute(
                Operation::Write {
                    path: file.clone(),
                    content: "overwrite".into()
                },
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(
        read(first.as_ref(), &file, 5000)
            .await
            .contains("5000: 5000")
    );

    // A forged symlink in the output mount cannot expose a system file.
    let (host, _) = first.capture_directory().unwrap();
    std::os::unix::fs::symlink("/etc/passwd", host.join("escape")).unwrap();
    assert!(
        first
            .execute(
                Operation::Read {
                    path: "/output/escape".into(),
                    offset: 1,
                    limit: 1
                },
                CancellationToken::new()
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn complete_output_does_not_retain_a_recovery_directory() {
    let workspace = tempfile::tempdir().unwrap();
    let env = environment(workspace.path()).await;
    let output = env
        .execute(
            Operation::Shell {
                command: "printf small".into(),
                timeout_ms: 5000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.stdout, "small");
    assert!(!output.truncated);
    assert!(!output.stderr.contains("Full output:"));
    let (host, _) = env.capture_directory().unwrap();
    assert!(!std::fs::read_dir(host).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("spore-output-")
    }));
}
