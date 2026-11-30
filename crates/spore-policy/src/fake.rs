//! Execution fixture. No operation is dispatched to host files or processes.
use crate::{ExecutionEnvironment, ExecutionError, ExecutionOutput, Isolation, Operation};
use async_trait::async_trait;
use std::{collections::VecDeque, sync::Mutex};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub struct FakeEnvironment {
    operations: Mutex<Vec<Operation>>,
    outputs: Mutex<VecDeque<ExecutionOutput>>,
}
impl FakeEnvironment {
    pub fn with_outputs(outputs: Vec<ExecutionOutput>) -> Self {
        Self {
            operations: Mutex::new(vec![]),
            outputs: Mutex::new(outputs.into()),
        }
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
