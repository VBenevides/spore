//! SBX-04 and SBX-07: the output directory of a sandbox environment.
//!
//! SBX-04 proved that the directory outlived its environment, because
//! `prepare()` called `.keep()` and nothing removed the tree. SBX-07 gives the
//! directory an owner that removes it when the last reference to the
//! environment drops. These tests now assert the fixed behavior. The old
//! assertions stay in git history at commit `4c662ab`.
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

async fn shell(environment: &dyn spore_policy::ExecutionEnvironment, command: &str) -> String {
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
        .stdout
}

#[tokio::test]
async fn e1_a_normal_shutdown_and_drop_remove_the_output_directory() {
    let scratch = tempfile::tempdir().unwrap();
    let environment = create(scratch.path()).await;
    assert_eq!(
        outputs(scratch.path()).len(),
        1,
        "one directory per environment"
    );
    let out = shell(
        environment.as_ref(),
        "printf data > /output/marker && cat /output/marker",
    )
    .await;
    assert_eq!(out.trim(), "data");
    environment.shutdown().await.unwrap();
    // The directory stays while a reference lives, so a job that still holds
    // the environment keeps its data. The last drop removes it.
    assert_eq!(outputs(scratch.path()).len(), 1);
    drop(environment);
    assert!(outputs(scratch.path()).is_empty(), "the directory is gone");
}

#[tokio::test]
async fn e2_a_dropped_environment_removes_the_output_directory() {
    let scratch = tempfile::tempdir().unwrap();
    let environment = create(scratch.path()).await;
    assert_eq!(outputs(scratch.path()).len(), 1);
    // A cancelled run never calls `shutdown`. The drop alone must clean up.
    drop(environment);
    assert!(outputs(scratch.path()).is_empty());
}

#[tokio::test]
async fn each_environment_removes_its_own_directory_and_keeps_its_neighbor() {
    let scratch = tempfile::tempdir().unwrap();
    let kept = create(scratch.path()).await;
    for _ in 0..3 {
        let environment = create(scratch.path()).await;
        environment.shutdown().await.unwrap();
        drop(environment);
        // A sandbox switch must not touch the directory of the live environment.
        assert_eq!(outputs(scratch.path()).len(), 1);
    }
    assert_eq!(shell(kept.as_ref(), "echo alive").await.trim(), "alive");
    drop(kept);
    assert!(outputs(scratch.path()).is_empty());
}

#[tokio::test]
async fn e3_a_second_reference_keeps_the_directory_until_the_last_one_drops() {
    // The job manager holds the same `Arc` as the application. `shutdown` of the
    // application drops its own reference only. A running job keeps the other,
    // so its files under `/output` must survive until that reference drops.
    let scratch = tempfile::tempdir().unwrap();
    let environment = create(scratch.path()).await;
    let job_reference = environment.clone();
    let out = shell(
        environment.as_ref(),
        "printf job > /output/job.txt && cat /output/job.txt",
    )
    .await;
    assert_eq!(out.trim(), "job");
    environment.shutdown().await.unwrap();
    drop(environment);
    let dir = outputs(scratch.path());
    assert_eq!(dir.len(), 1, "the job still owns a reference");
    assert_eq!(
        std::fs::read_to_string(dir[0].join("job.txt")).unwrap(),
        "job"
    );
    drop(job_reference);
    assert!(
        outputs(scratch.path()).is_empty(),
        "the last drop removes it"
    );
}

#[tokio::test]
async fn a_tree_with_read_only_files_and_directories_is_removed() {
    let scratch = tempfile::tempdir().unwrap();
    let environment = create(scratch.path()).await;
    // `go` writes a module cache that has no write bit, and a plain removal
    // fails on it.
    let out = shell(
        environment.as_ref(),
        "mkdir -p /output/ro/sub && printf x > /output/ro/sub/f && chmod 444 /output/ro/sub/f \
         && chmod 555 /output/ro/sub /output/ro && echo made",
    )
    .await;
    assert_eq!(out.trim(), "made");
    drop(environment);
    assert!(outputs(scratch.path()).is_empty(), "read-only tree removed");
}

#[tokio::test]
async fn a_symlink_that_points_outside_is_unlinked_and_never_followed() {
    let scratch = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("keep.txt"), "keep").unwrap();
    let environment = create(scratch.path()).await;
    let dir = outputs(scratch.path()).remove(0);
    std::os::unix::fs::symlink(outside.path(), dir.join("link")).unwrap();
    drop(environment);
    assert!(outputs(scratch.path()).is_empty());
    assert_eq!(
        std::fs::read_to_string(outside.path().join("keep.txt")).unwrap(),
        "keep",
        "the target of a link inside the tree stays"
    );
}
