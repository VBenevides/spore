use async_trait::async_trait;
use spore_policy::*;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

struct Fake;
#[async_trait]
impl ExecutionBackend for Fake {
    fn name(&self) -> &'static str {
        "fake"
    }
    async fn create(
        &self,
        _: ExecutionProfile,
    ) -> Result<Arc<dyn ExecutionEnvironment>, ExecutionError> {
        Ok(Arc::new(Fake))
    }
}
#[async_trait]
impl ExecutionEnvironment for Fake {
    fn isolation(&self) -> Isolation {
        Isolation {
            backend: "fake".into(),
            filesystem: false,
            network: false,
        }
    }
    async fn execute(
        &self,
        _: Operation,
        _: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        Ok(ExecutionOutput {
            stdout: "fixture".into(),
            stderr: String::new(),
            exit_code: 0,
            truncated: false,
        })
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_backend_can_be_replaced_without_concrete_runtime_types() {
    let backend: Box<dyn ExecutionBackend> = Box::new(Fake);
    let environment = backend.create(ExecutionProfile::default()).await.unwrap();
    let result = environment
        .execute(
            Operation::Read {
                path: "fixture".into(),
                offset: 1,
                limit: 1,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.stdout, "fixture");
    environment.shutdown().await.unwrap();
}
