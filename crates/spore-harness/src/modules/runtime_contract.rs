use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::{FeatureModule, Tool};
use spore_models::ToolDefinition;
use spore_policy::{ExecutionEnvironment, ExecutionError};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(super) struct RuntimeContract;
#[async_trait]
impl FeatureModule for RuntimeContract {
    fn name(&self) -> &'static str {
        "runtime_contract"
    }
    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(ContractTool)]
    }
    async fn activate(&self) -> Result<(), ExecutionError> {
        Ok(())
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        Ok(())
    }
}
struct ContractTool;
#[async_trait]
impl Tool for ContractTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition { name:"runtime_contract".into(), description:"Return static module contract metadata. This does not inspect the host or grant execution permission.".into(), parameters:json!({"type":"object","properties":{},"additionalProperties":false}) }
    }
    fn read_only(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        arguments: Value,
        _environment: &dyn ExecutionEnvironment,
        cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        if cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        if arguments
            .as_object()
            .is_none_or(|arguments| !arguments.is_empty())
        {
            return Err(ExecutionError::Denied(
                "runtime_contract accepts only an empty object".into(),
            ));
        }
        Ok(json!({"module":"runtime_contract","contract_version":1,"capabilities":["tools"],"authority":"host policy only"}).to_string())
    }
}
