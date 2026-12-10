//! SBX-04: the output directory of a sandbox environment stays on disk.
//!
//! These tests record the current behavior and prove the cause of a disk leak
//! that was seen in `~/.spore/shell/<session>/spore-sandbox-output-*`. They do
//! not claim a fix. SBX-07 removes the directory at `shutdown`, and it must then
//! invert the three assertions that carry the marker `SBX-07 inverts this`.
use spore_policy::{ExecutionBackend, ExecutionProfile, Operation};
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

fn backend() -> spore_policy::bubblewrap::BubblewrapBackend {
    spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into())
}

fn outputs(scratch: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(scratch)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("spore-sandbox-output-"))
        })
        .collect();
    found.sort();
    found
}

async fn create(scratch: &Path) -> std::sync::Arc<dyn spore_policy::ExecutionEnvironment> {
    let workspace = tempfile::tempdir().unwrap();
    let profile = ExecutionProfile {
        workspace: workspace.keep(),
        scratch: Some(scratch.into()),
        ..Default::default()
    };
    match backend().create(profile).await {
        Ok(environment) => environment,
        Err(error) => panic!("Bubblewrap must work for this test: {error:?}"),
    }
}

#[tokio::test]
async fn e1_a_normal_shutdown_leaves_the_output_directory_on_disk() {
    let scratch = tempfile::tempdir().unwrap();
    let environment = create(scratch.path()).await;
    let during = outputs(scratch.path());
    assert_eq!(during.len(), 1, "one environment owns one directory");
    let output = environment
        .execute(
            Operation::Shell {
                command: "printf data > /output/marker && cat /output/marker".into(),
                timeout_ms: 5000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.stdout.trim(), "data", "{output:?}");
    environment.shutdown().await.unwrap();
    drop(environment);
    // SBX-07 inverts this: the directory must be gone after `shutdown`.
    let after = outputs(scratch.path());
    assert_eq!(after, during, "the directory survives a normal shutdown");
    assert_eq!(
        std::fs::read_to_string(after[0].join("marker")).unwrap(),
        "data",
        "the data written by a command survives too"
    );
}

#[tokio::test]
async fn e2_a_dropped_environment_leaves_the_output_directory_on_disk() {
    let scratch = tempfile::tempdir().unwrap();
    let environment = create(scratch.path()).await;
    let during = outputs(scratch.path());
    assert_eq!(during.len(), 1);
    // A crash or a cancelled run never calls `shutdown`. Dropping models it.
    drop(environment);
    // SBX-07 inverts this for a drop that follows a clean `shutdown`. A drop
    // with no `shutdown` is the case for the abandoned-data cleanup.
    assert_eq!(outputs(scratch.path()), during);
}

#[tokio::test]
async fn each_new_environment_adds_one_more_directory() {
    let scratch = tempfile::tempdir().unwrap();
    for expected in 1..=3 {
        let environment = create(scratch.path()).await;
        environment.shutdown().await.unwrap();
        drop(environment);
        // SBX-07 inverts this: the count must stay at zero after `shutdown`.
        assert_eq!(
            outputs(scratch.path()).len(),
            expected,
            "a sandbox switch or a reopen adds a directory that nothing removes"
        );
    }
}
