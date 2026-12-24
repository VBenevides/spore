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
    assert!(!output.stdout.contains("stdout-500\n"));
    assert!(output.stdout.contains("stdout-3000\n"));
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
async fn large_file_requests_and_shell_captures_cross_the_worker_boundary() {
    let workspace = tempfile::tempdir().unwrap();
    let env = environment(workspace.path()).await;
    let content = format!("{}\nneedle\n", "padding\n".repeat(400_000));
    assert!(content.len() > 2 * 1024 * 1024);
    env.execute(
        Operation::Write {
            path: "large.md".into(),
            content: content.clone(),
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("large.md")).unwrap(),
        content
    );
    let read = env
        .execute(
            Operation::Read {
                path: "large.md".into(),
                offset: 400_002,
                limit: 1,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(read.stdout.ends_with("400002: needle\n"));
    let version = read
        .stdout
        .lines()
        .next()
        .unwrap()
        .strip_prefix("Version: ")
        .unwrap();
    env.execute(
        Operation::VerifiedEdit {
            path: "large.md".into(),
            old_text: "needle".into(),
            new_text: "x".repeat(2 * 1024 * 1024 + 1),
            expected_sha256: version.into(),
            read_start: 400_002,
            read_end: 400_002,
            read_ranges: vec![],
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(
        std::fs::metadata(workspace.path().join("large.md"))
            .unwrap()
            .len()
            > content.len() as u64
    );
    let output = env.execute(Operation::Shell {
        command: "head -c 9437184 /dev/zero | tr '\\000' x; printf '\\nfinished\\n'; printf once > marker".into(), timeout_ms: 0,
    }, CancellationToken::new()).await.unwrap();
    assert_eq!(output.exit_code, 0);
    assert!(output.stdout.ends_with("finished\n"));
    assert!(output.truncated);
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("marker")).unwrap(),
        "once"
    );
    let capture = capture_path(&output.stderr);
    let (host, visible) = env.capture_directory().unwrap();
    let host_capture = host.join(Path::new(&capture).strip_prefix(visible).unwrap());
    assert!(
        std::fs::metadata(host_capture.join("stdout"))
            .unwrap()
            .len()
            > 8 * 1024 * 1024
    );
}

#[tokio::test]
async fn tool_capture_uses_private_output_mount_and_cleans_up() {
    use serde_json::json;
    use spore_tools::builtins;
    let workspace = tempfile::tempdir().unwrap();
    let env = environment(workspace.path()).await;
    let tools = builtins();
    let shell = tools
        .iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let read_tool = tools
        .iter()
        .find(|tool| tool.definition().name == "read")
        .unwrap();
    let write_tool = tools
        .iter()
        .find(|tool| tool.definition().name == "write")
        .unwrap();
    let text = shell
        .execute(
            json!({"command":"seq 1 1000"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(text.contains("Private raw capture: "), "{text}");
    let reference = text
        .split("Private raw capture: ")
        .nth(1)
        .unwrap()
        .split(". Retained")
        .next()
        .unwrap();
    assert!(reference.starts_with("/output/spore-reduced-"), "{reference}");
    let (host, visible) = env.capture_directory().unwrap();
    assert!(!text.contains(host.to_str().unwrap()), "host path leaked");
    let host_capture = host.join(Path::new(reference).strip_prefix(visible).unwrap());
    assert!(host_capture.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&host_capture)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(host_capture.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
    let recovered = read_tool
        .execute(
            json!({"path":reference}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(recovered.contains("1000"), "{recovered}");
    let denied = write_tool
        .execute(
            json!({"path":reference,"content":"overwrite"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(denied.contains("private output captures"), "{denied}");
    let second = environment(workspace.path()).await;
    assert!(
        read_tool
            .execute(
                json!({"path":reference}),
                second.as_ref(),
                CancellationToken::new(),
            )
            .await
            .is_err()
    );
    drop(second);
    env.shutdown().await.unwrap();
    let root = host.to_path_buf();
    drop(env);
    assert!(!root.exists(), "tool capture storage is removed with the environment");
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
