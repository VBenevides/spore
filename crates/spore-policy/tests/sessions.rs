#[cfg(all(target_os = "linux", feature = "sandbox-tests"))]
use spore_policy::ExecutionBackend;
use spore_policy::{
    ExecutionProfile, session,
    session::{CodeSession, MAX_CODE_BYTES, MAX_OUTPUT_BYTES, Runtime},
};
use tokio_util::sync::CancellationToken;

fn profile(root: &std::path::Path) -> ExecutionProfile {
    ExecutionProfile {
        workspace: root.into(),
        allow_unsandboxed: true,
        ..Default::default()
    }
}

async fn python(root: &std::path::Path) -> Box<dyn CodeSession> {
    spore_policy::select_backend("none")
        .unwrap()
        .code_session(&profile(root), Runtime::Python)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_session_keeps_runtime_state_between_requests() {
    let root = tempfile::tempdir().unwrap();
    let session = python(root.path()).await;
    assert_eq!(session.runtime(), "python");
    let first = session
        .run("counter = 41", 10_000, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(first.exit_code, 0);
    let second = session
        .run(
            "counter += 1\nprint(counter)",
            10_000,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(second.stdout.trim(), "42");
    session.shutdown().await;
}

#[tokio::test]
async fn a_reset_session_starts_with_clean_state() {
    let root = tempfile::tempdir().unwrap();
    let first = python(root.path()).await;
    first
        .run("leaked = 7", 10_000, CancellationToken::new())
        .await
        .unwrap();
    first.shutdown().await;
    let second = python(root.path()).await;
    let output = second
        .run("print(leaked)", 10_000, CancellationToken::new())
        .await
        .unwrap();
    assert!(
        output.stderr.contains("NameError") || output.stderr.contains("Traceback"),
        "{}",
        output.stderr
    );
    second.shutdown().await;
}

#[tokio::test]
async fn an_exit_and_a_deadline_end_the_session_visibly() {
    let root = tempfile::tempdir().unwrap();
    let exited = python(root.path()).await;
    let error = exited
        .run("import sys\nsys.exit(3)", 10_000, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("exited"), "{error}");
    assert!(
        exited
            .run("print(1)", 10_000, CancellationToken::new())
            .await
            .is_err(),
        "a stopped worker must refuse more code"
    );

    let slow = python(root.path()).await;
    let error = slow
        .run("import time\ntime.sleep(30)", 200, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("deadline"), "{error}");
    slow.shutdown().await;

    let cancelled = python(root.path()).await;
    let token = CancellationToken::new();
    token.cancel();
    assert!(
        cancelled.run("print(1)", 10_000, token).await.is_err(),
        "a cancelled request must not run"
    );
    cancelled.shutdown().await;
}

#[tokio::test]
async fn requests_outside_the_bounds_are_refused_before_the_runtime_sees_them() {
    let root = tempfile::tempdir().unwrap();
    let session = python(root.path()).await;
    assert!(
        session
            .run("   ", 1_000, CancellationToken::new())
            .await
            .is_err()
    );
    assert!(
        session
            .run(
                &"x".repeat(MAX_CODE_BYTES + 1),
                1_000,
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(
        session
            .run("print(1)", 0, CancellationToken::new())
            .await
            .is_err()
    );
    let flood = session
        .run(
            &format!("print('a' * {})", MAX_OUTPUT_BYTES + 1024),
            10_000,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(flood.truncated);
    assert!(flood.stdout.len() <= MAX_OUTPUT_BYTES);
    session.shutdown().await;
}

#[test]
fn only_the_reviewed_runtimes_are_accepted() {
    for name in ["sh", "python"] {
        assert_eq!(Runtime::parse(name).unwrap().name(), name);
    }
    for name in ["", "bash", "node", "perl", "python3.13", "sh -c"] {
        assert!(Runtime::parse(name).is_err(), "{name}");
    }
    assert!(session::validate_timeout(0).is_err());
    assert!(session::validate_timeout(session::MAX_TIMEOUT_MS).is_ok());
    assert!(session::validate_timeout(session::MAX_TIMEOUT_MS + 1).is_err());
    assert!(session::validate_code("a\r\nb").is_err());
}

#[cfg(all(target_os = "linux", feature = "sandbox-tests"))]
#[tokio::test]
async fn a_sandboxed_session_keeps_state_and_cannot_leave_the_workspace() {
    let root = tempfile::tempdir().unwrap();
    let backend =
        spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into());
    let session = backend
        .code_session(&profile(root.path()), Runtime::Python)
        .await
        .unwrap();
    session
        .run("value = 5", 20_000, CancellationToken::new())
        .await
        .unwrap();
    let output = session
        .run(
            "print(value)\nopen('/workspace/inner.txt', 'w').write('x')\nprint(open('/etc/hostname').read())",
            20_000,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.stdout.contains('5'));
    assert!(root.path().join("inner.txt").exists());
    assert!(
        output.stderr.contains("Error"),
        "the sandbox must refuse a host path: {}",
        output.stderr
    );
    let escape = session
        .run(
            "open('/workspace/../escape.txt', 'w').write('x')",
            20_000,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        !escape.stderr.contains("Traceback") || escape.stderr.contains("Error"),
        "a write outside the workspace must fail: {}",
        escape.stderr
    );
    assert!(!root.path().parent().unwrap().join("escape.txt").exists());
    session.shutdown().await;
}

#[tokio::test]
async fn the_none_backend_refuses_a_worker_without_an_explicit_override() {
    let root = tempfile::tempdir().unwrap();
    let strict = ExecutionProfile {
        workspace: root.path().into(),
        ..Default::default()
    };
    let refused = spore_policy::select_backend("none")
        .unwrap()
        .code_session(&strict, Runtime::Sh)
        .await;
    let error = match refused {
        Ok(_) => panic!("the none backend must refuse a worker"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("need a sandbox"), "{error}");
}
