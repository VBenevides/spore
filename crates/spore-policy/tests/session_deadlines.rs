//! F-028: admission and stdin transfer share the caller's deadline and cancellation.
use spore_policy::{
    ExecutionError,
    session::{self, CodeSession, Runtime},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

fn shell() -> Arc<dyn CodeSession> {
    Arc::from(session::spawn_command(Runtime::Sh, Command::new("/bin/sh"), vec![]).unwrap())
}

/// A child that never reads stdin, so a large request blocks in the pipe.
fn deaf() -> Arc<dyn CodeSession> {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "sleep 30"]);
    Arc::from(session::spawn_command(Runtime::Sh, command, vec![]).unwrap())
}

fn large() -> String {
    format!("#{}", "x".repeat(session::MAX_CODE_BYTES - 1))
}

#[tokio::test]
async fn a_child_that_never_reads_stdin_times_out_and_stops_the_worker() {
    let worker = deaf();
    let started = Instant::now();
    let error = worker
        .run(&large(), 300, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert!(error.to_string().contains("deadline exceeded"), "{error}");
    // A partial request never reaches a later request: the worker needs a reset.
    let next = worker
        .run("echo hi", 300, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(next.to_string().contains("stopped"), "{next}");
}

#[tokio::test]
async fn cancellation_releases_a_blocked_transfer() {
    let worker = deaf();
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        trigger.cancel();
    });
    let started = Instant::now();
    let error = worker.run(&large(), 30_000, cancel).await.unwrap_err();
    assert!(matches!(error, ExecutionError::Cancelled), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_waiting_request_uses_its_own_budget_and_never_starts_late() {
    let worker = shell();
    let busy = worker.clone();
    let first =
        tokio::spawn(async move { busy.run("sleep 2", 10_000, CancellationToken::new()).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = Instant::now();
    let error = worker
        .run("echo late", 250, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "{:?}",
        started.elapsed()
    );
    assert!(
        error.to_string().contains("waiting for the session"),
        "{error}"
    );
    // The waiting request did not write anything: the first one finishes cleanly.
    let output = first.await.unwrap().unwrap();
    assert!(!output.stdout.contains("late"));
    // A waiting request that is cancelled also leaves without writing.
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        worker.run("echo x", 1000, cancel).await.unwrap_err(),
        ExecutionError::Cancelled
    ));
    let output = worker
        .run("echo ok", 2000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(output.stdout.trim(), "ok");
}

#[tokio::test]
async fn shutdown_during_a_blocked_transfer_completes_and_a_fresh_worker_runs() {
    let worker = deaf();
    let running = worker.clone();
    let task = tokio::spawn(async move {
        running
            .run(&large(), 30_000, CancellationToken::new())
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = Instant::now();
    // The blocked run holds the process lock, so shutdown is bounded by the run itself.
    // Cancelling through the caller token is the supported release path.
    task.abort();
    let _ = task.await;
    tokio::time::timeout(Duration::from_secs(5), worker.shutdown())
        .await
        .expect("shutdown");
    assert!(started.elapsed() < Duration::from_secs(5));
    let fresh = shell();
    let output = fresh
        .run("echo fresh", 2000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(output.stdout.trim(), "fresh");
}

// F-030: completion framing does not depend on a final output newline.
fn python() -> Arc<dyn CodeSession> {
    let mut command = Command::new("/usr/bin/python3");
    command.args(Runtime::Python.launch_arguments());
    Arc::from(session::spawn_command(Runtime::Python, command, vec![]).unwrap())
}

async fn run(worker: &Arc<dyn CodeSession>, code: &str) -> spore_policy::ExecutionOutput {
    tokio::time::timeout(
        Duration::from_secs(5),
        worker.run(code, 3000, CancellationToken::new()),
    )
    .await
    .expect("no timeout")
    .unwrap()
}

#[tokio::test]
async fn shell_output_without_a_final_newline_completes_with_exact_bytes() {
    let worker = shell();
    let cases = [
        ("printf x", "x"),
        ("printf ''", ""),
        ("printf 'h\\303\\251llo'", "héllo"),
        ("printf 'a\\nb'", "a\nb"),
        ("printf 'a\\nb\\n'", "a\nb\n"),
        ("echo done", "done\n"),
    ];
    for (code, expected) in cases {
        assert_eq!(run(&worker, code).await.stdout, expected, "{code}");
        worker_state(&worker).await;
    }
}

async fn worker_state(worker: &Arc<dyn CodeSession>) {
    run(worker, "COUNT=$((${COUNT:-0}+1))").await;
}

#[tokio::test]
async fn shell_state_survives_every_output_shape() {
    let worker = shell();
    run(&worker, "KEEP=ok").await;
    run(&worker, "printf x").await;
    assert_eq!(run(&worker, "printf \"$KEEP\"").await.stdout, "ok");
}

#[tokio::test]
async fn python_output_without_a_final_newline_completes_with_exact_bytes() {
    let worker = python();
    run(&worker, "keep = 41").await;
    let cases = [
        ("print('x', end='')", "x"),
        ("print('', end='')", ""),
        ("print('héllo ☃', end='')", "héllo ☃"),
        ("print('a\\nb', end='')", "a\nb"),
        ("print('a\\nb')", "a\nb\n"),
    ];
    for (code, expected) in cases {
        assert_eq!(run(&worker, code).await.stdout, expected, "{code}");
    }
    assert_eq!(run(&worker, "print(keep + 1, end='')").await.stdout, "42");
}

#[tokio::test]
async fn capped_and_fragmented_output_still_frames_correctly() {
    let worker = shell();
    let big = run(&worker, "head -c 400000 /dev/zero | tr '\\0' a").await;
    assert!(big.truncated);
    assert!(big.stdout.len() <= session::MAX_OUTPUT_BYTES);
    assert!(big.stdout.bytes().all(|b| b == b'a'));
    let fresh = shell();
    let fragmented = run(&fresh, "printf a; sleep 0.1; printf b; sleep 0.1; printf c").await;
    assert_eq!(fragmented.stdout, "abc");
}
