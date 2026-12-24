//! SBX-07 regression: a code session keeps its environment alive.
//!
//! The default `ExecutionBackend::code_session` creates one environment and
//! starts the session inside it. A sandbox environment removes its output tree
//! when it drops, and the running session reads that tree, so the environment
//! must outlive the session.
use spore_policy::{
    ExecutionBackend, ExecutionEnvironment, ExecutionError, ExecutionOutput, ExecutionProfile,
    Isolation, Operation, session,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio_util::sync::CancellationToken;

/// Counts how many environments were dropped.
static DROPPED: AtomicUsize = AtomicUsize::new(0);

struct CountedEnvironment;

impl Drop for CountedEnvironment {
    fn drop(&mut self) {
        DROPPED.fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl ExecutionEnvironment for CountedEnvironment {
    fn isolation(&self) -> Isolation {
        Isolation {
            backend: "counted".into(),
            filesystem: false,
            network: false,
        }
    }
    async fn execute(
        &self,
        _operation: Operation,
        _cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        Err(ExecutionError::Denied("not used".into()))
    }
    async fn code_session(
        &self,
        _runtime: session::Runtime,
    ) -> Result<Box<dyn session::CodeSession>, ExecutionError> {
        Ok(Box::new(QuietSession))
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        Ok(())
    }
}

struct QuietSession;

#[async_trait::async_trait]
impl session::CodeSession for QuietSession {
    fn runtime(&self) -> &'static str {
        "sh"
    }
    async fn run(
        &self,
        _code: &str,
        _timeout_ms: u64,
        _cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        Ok(ExecutionOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 0,
            truncated: false,
        })
    }
    async fn shutdown(&self) {}
}

struct CountedBackend;

#[async_trait::async_trait]
impl ExecutionBackend for CountedBackend {
    fn name(&self) -> &'static str {
        "counted"
    }
    async fn create(
        &self,
        _profile: ExecutionProfile,
    ) -> Result<Arc<dyn ExecutionEnvironment>, ExecutionError> {
        Ok(Arc::new(CountedEnvironment))
    }
}

#[tokio::test]
async fn a_code_session_keeps_its_environment_alive() {
    DROPPED.store(0, Ordering::SeqCst);
    let session = CountedBackend
        .code_session(&ExecutionProfile::default(), session::Runtime::Sh)
        .await
        .unwrap();
    // The session reads the directories of its environment, so a live session
    // must keep the environment.
    assert_eq!(
        DROPPED.load(Ordering::SeqCst),
        0,
        "the environment of a live session must stay alive"
    );
    assert_eq!(session.runtime(), "sh");
    session.shutdown().await;
    drop(session);
    assert_eq!(
        DROPPED.load(Ordering::SeqCst),
        1,
        "the environment goes when the session goes"
    );
}
