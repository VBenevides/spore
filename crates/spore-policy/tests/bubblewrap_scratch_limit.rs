//! SBX-03: a command that fills the scratch of its session is stopped.
//!
//! The host checks the size every two seconds, so each test writes far past a
//! small limit and then waits for the check. The limit is the smallest legal
//! value, 64 MiB, and the writers use 600 MiB, so a coarse check still sees it.
use spore_policy::{ExecutionBackend, ExecutionError, ExecutionProfile, Operation};
use std::path::Path;
use tokio_util::sync::CancellationToken;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn backend() -> spore_policy::bubblewrap::BubblewrapBackend {
    spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into())
}

async fn create(
    host_tmp: &Path,
    state: &Path,
    id: &str,
    limit_mb: u64,
) -> std::sync::Arc<dyn spore_policy::ExecutionEnvironment> {
    // SAFETY: the tests hold `SERIAL`, so nothing else touches the environment.
    unsafe { std::env::set_var(spore_policy::private_tmp::HOST_TMP_VARIABLE, host_tmp) };
    let workspace = tempfile::tempdir().unwrap();
    let profile = ExecutionProfile {
        workspace: workspace.keep(),
        scratch: Some(state.join("shell").join(id)),
        scratch_limit_mb: limit_mb,
        ..Default::default()
    };
    match backend().create(profile).await {
        Ok(environment) => environment,
        Err(error) => panic!("Bubblewrap must work for this test: {error:?}"),
    }
}

fn shell(command: &str, timeout_ms: u64) -> Operation {
    Operation::Shell {
        command: command.into(),
        timeout_ms,
    }
}

#[tokio::test]
async fn e1_a_command_below_the_limit_succeeds() {
    let _guard = SERIAL.lock().await;
    let host = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let environment = create(host.path(), state.path(), "Aaaaaaaa", 512).await;
    let output = environment
        .execute(
            shell(
                "dd if=/dev/zero of=/tmp/small bs=1M count=8 2>/dev/null && echo done",
                20_000,
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.stdout.trim(), "done", "{output:?}");
}

#[tokio::test]
async fn e2_a_command_that_writes_past_the_limit_ends_with_a_named_error() {
    let _guard = SERIAL.lock().await;
    let host = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let environment = create(host.path(), state.path(), "Bbbbbbbb", 64).await;
    // The command would run for a minute if nothing stopped it.
    let error = environment
        .execute(
            shell(
                "dd if=/dev/zero of=/tmp/fill bs=1M count=600 2>/dev/null; sleep 60; echo late",
                60_000,
            ),
            CancellationToken::new(),
        )
        .await
        .expect_err("the limit must end the command");
    let text = error.to_string();
    assert!(text.contains("passed its limit"), "{text}");
    assert!(text.contains("sandbox_scratch_mb"), "{text}");
    assert!(
        text.contains("sandbox_Bbbbbbbb"),
        "the directory is named: {text}"
    );
    assert!(!text.contains("fill"), "no file name in the error: {text}");
    // The files stay for diagnosis, until the session ends.
    let kept = host.path().join("spore/sandbox_Bbbbbbbb/fill");
    assert!(kept.is_file(), "the data stays on disk");
}

#[tokio::test]
async fn e3_zero_means_no_limit_and_the_same_write_succeeds() {
    let _guard = SERIAL.lock().await;
    let host = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let environment = create(host.path(), state.path(), "Cccccccc", 0).await;
    let output = environment
        .execute(
            shell(
                "dd if=/dev/zero of=/tmp/fill bs=1M count=200 2>/dev/null; sleep 3; echo done",
                30_000,
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.stdout.trim(), "done", "{output:?}");
}

#[tokio::test]
async fn e8_two_operations_of_one_session_share_one_limit() {
    let _guard = SERIAL.lock().await;
    let host = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let environment = create(host.path(), state.path(), "Dddddddd", 64).await;
    // The first command writes 40 MiB and ends well inside the limit.
    environment
        .execute(
            shell(
                "dd if=/dev/zero of=/tmp/one bs=1M count=40 2>/dev/null; sleep 3; echo ok",
                20_000,
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    // The second adds 40 MiB more. Alone it is below the limit. With the first
    // it is above, so the shared total stops it.
    let error = environment
        .execute(
            shell(
                "dd if=/dev/zero of=/tmp/two bs=1M count=40 2>/dev/null; sleep 30; echo late",
                40_000,
            ),
            CancellationToken::new(),
        )
        .await
        .expect_err("the second command shares the total");
    assert!(error.to_string().contains("passed its limit"), "{error}");
}

#[tokio::test]
async fn e11_a_cancelled_operation_is_a_plain_cancel_and_stops_its_watcher() {
    let _guard = SERIAL.lock().await;
    let host = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let environment = create(host.path(), state.path(), "Eeeeeeee", 64).await;
    let cancel = CancellationToken::new();
    let stopper = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        stopper.cancel();
    });
    let started = std::time::Instant::now();
    let error = environment
        .execute(shell("sleep 30; echo late", 60_000), cancel)
        .await
        .expect_err("the caller cancelled");
    assert!(
        matches!(error, ExecutionError::Cancelled),
        "a caller cancel stays a cancel, not a disk error: {error:?}"
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    // The session still works, so no watcher is left to stop it later.
    let output = environment
        .execute(shell("echo again", 10_000), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(output.stdout.trim(), "again");
}

#[tokio::test]
async fn a_start_with_a_bad_limit_is_refused_before_any_command() {
    let _guard = SERIAL.lock().await;
    let host = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    // SAFETY: `SERIAL` is held.
    unsafe { std::env::set_var(spore_policy::private_tmp::HOST_TMP_VARIABLE, host.path()) };
    let workspace = tempfile::tempdir().unwrap();
    let error = match backend()
        .create(ExecutionProfile {
            workspace: workspace.keep(),
            scratch: Some(state.path().join("shell").join("Ffffffff")),
            scratch_limit_mb: 3,
            ..Default::default()
        })
        .await
    {
        Ok(_) => panic!("a value below the minimum must be refused"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("scratch limit"), "{error}");
}

#[tokio::test]
async fn e6_a_fast_writer_passes_the_limit_and_the_overshoot_is_measured() {
    let _guard = SERIAL.lock().await;
    let host = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let environment = create(host.path(), state.path(), "Hhhhhhhh", 64).await;
    // Write as fast as the disk allows, with no pause, then idle. The check runs
    // every two seconds, so the file can grow far past the limit first.
    let error = environment
        .execute(
            shell(
                "dd if=/dev/zero of=/tmp/burst bs=1M count=1500 2>/dev/null; sleep 60",
                60_000,
            ),
            CancellationToken::new(),
        )
        .await
        .expect_err("the limit must still end the command");
    assert!(error.to_string().contains("passed its limit"), "{error}");
    let written = std::fs::metadata(host.path().join("spore/sandbox_Hhhhhhhh/burst"))
        .unwrap()
        .len();
    let limit = 64_u64 * 1024 * 1024;
    // This records the overshoot. The limit is a bound on the delay, not on the
    // bytes, and the setting text says so. The file is below the 1500 MiB that
    // the command tried to write only when the check won the race.
    eprintln!(
        "E6 measured: limit {} MiB, file {} MiB, overshoot {} MiB",
        limit >> 20,
        written >> 20,
        written.saturating_sub(limit) >> 20
    );
    assert!(written >= limit, "the command wrote at least the limit");
}
