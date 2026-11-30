use spore_agent::{FeatureModule, Tool};
use spore_policy::ExecutionError;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

mod runtime_contract;

async fn cleanup(module: &dyn FeatureModule) -> Result<(), ExecutionError> {
    tokio::time::timeout(std::time::Duration::from_secs(3), module.shutdown())
        .await
        .map_err(|_| ExecutionError::Failed("module shutdown deadline exceeded".into()))?
}

#[derive(Default)]
pub struct Modules {
    available: BTreeMap<String, Arc<dyn FeatureModule>>,
    active: Vec<Arc<dyn FeatureModule>>,
}
impl Modules {
    pub fn shipped() -> Result<Self, ExecutionError> {
        let mut modules = Self::default();
        modules.register(Arc::new(runtime_contract::RuntimeContract))?;
        Ok(modules)
    }
    pub fn names(&self) -> Vec<String> {
        self.available.keys().cloned().collect()
    }
    pub fn register(&mut self, module: Arc<dyn FeatureModule>) -> Result<(), ExecutionError> {
        let name = module.name().to_owned();
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            || module.contract_version() != 1
            || module
                .capabilities()
                .iter()
                .any(|capability| *capability != "tools")
        {
            return Err(ExecutionError::Denied(
                "unsupported module identity, contract version, or capability".into(),
            ));
        }
        if self.available.contains_key(&name) {
            return Err(ExecutionError::Denied(format!("duplicate module {name}")));
        }
        self.available.insert(name, module);
        Ok(())
    }
    pub async fn activate(
        &mut self,
        names: &[String],
        base: &[Arc<dyn Tool>],
    ) -> Result<Vec<Arc<dyn Tool>>, ExecutionError> {
        if !self.active.is_empty() {
            return Err(ExecutionError::Denied(
                "modules cannot change during an active environment".into(),
            ));
        }
        let mut selected = BTreeSet::new();
        for name in names {
            if !self.available.contains_key(name) || !selected.insert(name) {
                return Err(ExecutionError::Denied(
                    "unknown or duplicate module selection".into(),
                ));
            }
        }
        let mut tools = base.to_vec();
        let mut tool_names: BTreeSet<_> = base.iter().map(|t| t.definition().name).collect();
        for name in names {
            let module = self.available[name].clone();
            let result = async {
                tokio::time::timeout(std::time::Duration::from_secs(3), module.activate())
                    .await
                    .map_err(|_| {
                        ExecutionError::Failed("module activation deadline exceeded".into())
                    })??;
                for tool in module.tools() {
                    if !tool_names.insert(tool.definition().name) {
                        return Err(ExecutionError::Denied(
                            "module tool name conflicts with an enabled tool".into(),
                        ));
                    }
                    tools.push(tool);
                }
                Ok(())
            }
            .await;
            if let Err(error) = result {
                let failed_cleanup = cleanup(module.as_ref()).await.err();
                let prior_cleanup = self.shutdown().await.err();
                return Err(ExecutionError::Failed(format!(
                    "module {name} failed: {error}; failed-module cleanup: {failed_cleanup:?}; previous-module cleanup: {prior_cleanup:?}"
                )));
            }
            self.active.push(module);
        }
        Ok(tools)
    }
    pub async fn shutdown(&mut self) -> Result<(), ExecutionError> {
        let mut failures = vec![];
        while let Some(module) = self.active.pop() {
            if let Err(error) = cleanup(module.as_ref()).await {
                failures.push(format!("{}: {error}", module.name()));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(ExecutionError::Failed(failures.join("; ")))
        }
    }
}
