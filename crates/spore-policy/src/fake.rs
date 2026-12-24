//! Execution fixture. No operation is dispatched to host files or processes.
use crate::{ExecutionEnvironment, ExecutionError, ExecutionOutput, Isolation, Operation};
use async_trait::async_trait;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;

pub struct FakeEnvironment {
    operations: Mutex<Vec<Operation>>,
    outputs: Mutex<VecDeque<ExecutionOutput>>,
    capture_paths: Option<(PathBuf, PathBuf)>,
    _captures: Option<tempfile::TempDir>,
}

impl Default for FakeEnvironment {
    fn default() -> Self {
        let captures = tempfile::Builder::new()
            .prefix("spore-fake-captures-")
            .tempdir()
            .ok();
        let capture_paths = captures.as_ref().map(|directory| {
            let path = directory.path().to_path_buf();
            (path.clone(), path)
        });
        Self {
            operations: Mutex::new(vec![]),
            outputs: Mutex::new(VecDeque::new()),
            capture_paths,
            _captures: captures,
        }
    }
}

impl FakeEnvironment {
    pub fn with_outputs(outputs: Vec<ExecutionOutput>) -> Self {
        Self {
            outputs: Mutex::new(outputs.into()),
            ..Self::default()
        }
    }
    pub fn with_capture_paths(
        mut self,
        host: impl Into<PathBuf>,
        visible: impl Into<PathBuf>,
    ) -> Self {
        self.capture_paths = Some((host.into(), visible.into()));
        self._captures = None;
        self
    }
    pub fn operations(&self) -> Vec<Operation> {
        self.operations.lock().expect("fixture lock").clone()
    }
    pub fn assert_finished(&self) -> Result<(), ExecutionError> {
        if self.outputs.lock().expect("fixture lock").is_empty() {
            Ok(())
        } else {
            Err(ExecutionError::Failed("unused execution outputs".into()))
        }
    }
}
#[async_trait]
impl ExecutionEnvironment for FakeEnvironment {
    fn isolation(&self) -> Isolation {
        Isolation {
            backend: "fake".into(),
            filesystem: false,
            network: false,
        }
    }
    fn capture_directory(&self) -> Option<(&Path, &Path)> {
        self.capture_paths
            .as_ref()
            .map(|(host, visible)| (host.as_path(), visible.as_path()))
    }
    async fn execute(
        &self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        if cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        self.operations
            .lock()
            .expect("fixture lock")
            .push(operation);
        self.outputs
            .lock()
            .expect("fixture lock")
            .pop_front()
            .ok_or_else(|| ExecutionError::Failed("unexpected execution; no fixture output".into()))
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        self.assert_finished()
    }
}
