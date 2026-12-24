//! Exercise capture storage and file-tool permissions without nested namespaces.
use spore_policy::{ExecutionEnvironment, ExecutionProfile, Operation};
use std::{path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

async fn environment(workspace: &Path, captures: &Path) -> Arc<dyn ExecutionEnvironment> {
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

fn capture_path(text: &str) -> &str {
    text.split("Full output: ")
        .nth(1)
        .unwrap()
        .split(" (private")
        .next()
        .unwrap()
        .split('\n')
        .next()
        .unwrap()
}

async fn read(env: &dyn ExecutionEnvironment, path: &str, offset: usize) -> String {
    env.execute(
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
async fn retained_streams_use_the_session_root_and_remain_readable_but_not_writable() {
    let workspace = tempfile::tempdir().unwrap();
    let captures = tempfile::tempdir().unwrap();
    let env = environment(workspace.path(), captures.path()).await;
    let output = env.execute(Operation::Shell {
        command: "for i in $(seq 1 3000); do printf 'out-%s\\n' \"$i\"; printf 'err-%s\\n' \"$i\" >&2; done; exit 7".into(),
        timeout_ms: 5000,
    }, CancellationToken::new()).await.unwrap();
    assert!(output.truncated);
    assert_eq!(output.exit_code, 7);
    let path = capture_path(&output.stderr);
    assert_eq!(Path::new(path).parent().unwrap(), captures.path());
    for (stream, marker) in [("stdout", "out-1500"), ("stderr", "err-1500")] {
        let file = format!("{path}/{stream}");
        assert!(read(env.as_ref(), &file, 1500).await.contains(marker));
        assert!(
            env.execute(
                Operation::Write {
                    path: file,
                    content: "overwrite".into()
                },
                CancellationToken::new()
            )
            .await
            .is_err()
        );
    }
    let other_captures = tempfile::tempdir().unwrap();
    let other = environment(workspace.path(), other_captures.path()).await;
    assert!(
        other
            .execute(
                Operation::Read {
                    path: format!("{path}/stdout"),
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
async fn timeout_keeps_both_streams_in_the_session_root_without_replay() {
    let workspace = tempfile::tempdir().unwrap();
    let captures = tempfile::tempdir().unwrap();
    let env = environment(workspace.path(), captures.path()).await;
    let error = env.execute(Operation::Shell {
        command: "printf 'once\\n' >> counter; printf 'before-timeout\\n'; printf 'diagnostic\\n' >&2; sleep 10".into(),
        timeout_ms: 200,
    }, CancellationToken::new()).await.unwrap_err().to_string();
    assert!(error.contains("command deadline exceeded"), "{error}");
    let path = capture_path(&error);
    assert_eq!(Path::new(path).parent().unwrap(), captures.path());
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
