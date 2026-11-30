use async_trait::async_trait;
use spore_agent::{FeatureModule, Tool};
use spore_harness::modules::Modules;
use spore_policy::ExecutionError;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
async fn shipped_module_is_explicit_policy_gated_and_has_strict_arguments() {
    use serde_json::json;
    use spore_policy::{Mode, ToolPolicy, fake::FakeEnvironment};
    use tokio_util::sync::CancellationToken;
    let mut modules = Modules::shipped().unwrap();
    assert!(modules.activate(&[], &[]).await.unwrap().is_empty());
    let tools = modules
        .activate(&["runtime_contract".into()], &[])
        .await
        .unwrap();
    assert_eq!(tools.len(), 1);
    let tool = &tools[0];
    let cancel = CancellationToken::new();
    assert!(
        ToolPolicy::new(Mode::Ask, Vec::<String>::new())
            .authorize("runtime_contract", true, &cancel)
            .is_err()
    );
    assert!(
        ToolPolicy::new(Mode::Ask, ["runtime_contract"])
            .authorize("runtime_contract", true, &cancel)
            .is_ok()
    );
    let environment = FakeEnvironment::default();
    assert!(
        tool.execute(json!({"grant":"act"}), &environment, cancel.clone())
            .await
            .is_err()
    );
    let result = tool
        .execute(json!({}), &environment, cancel.clone())
        .await
        .unwrap();
    assert!(result.contains("contract_version"));
    cancel.cancel();
    assert!(tool.execute(json!({}), &environment, cancel).await.is_err());
    modules.shutdown().await.unwrap();
}

#[tokio::test]
async fn normal_application_startup_can_select_the_shipped_module() {
    use spore_harness::{application::Application, config::Config};
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("work")).unwrap();
    let mut config = Config {
        workspace: root.path().join("work"),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        modules: vec!["runtime_contract".into()],
        ..Default::default()
    };
    config.tools.push("runtime_contract".into());
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    app.shutdown().await.unwrap();
}

struct Unsupported;
#[async_trait]
impl FeatureModule for Unsupported {
    fn name(&self) -> &'static str {
        "unsupported"
    }
    fn contract_version(&self) -> u32 {
        2
    }
    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        panic!("unsupported module must never publish tools")
    }
    async fn activate(&self) -> Result<(), ExecutionError> {
        panic!("unsupported module must never activate")
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        Ok(())
    }
}
#[test]
fn unsupported_contract_is_rejected_before_activation() {
    assert!(Modules::default().register(Arc::new(Unsupported)).is_err());
}

struct Fixture {
    calls: Arc<AtomicUsize>,
    fail: bool,
}
#[async_trait]
impl FeatureModule for Fixture {
    fn name(&self) -> &'static str {
        "fixture"
    }
    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        vec![]
    }
    async fn activate(&self) -> Result<(), ExecutionError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            Err(ExecutionError::Failed("fixture failure".into()))
        } else {
            Ok(())
        }
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}
#[tokio::test]
async fn disabled_modules_do_not_publish_tools_or_initialize() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut modules = Modules::default();
    modules
        .register(Arc::new(Fixture {
            calls: calls.clone(),
            fail: false,
        }))
        .unwrap();
    assert!(modules.activate(&[], &[]).await.unwrap().is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    modules.activate(&["fixture".into()], &[]).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(modules.activate(&[], &[]).await.is_err());
    modules.shutdown().await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}
#[tokio::test]
async fn failed_activation_is_cleaned_up() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut modules = Modules::default();
    modules
        .register(Arc::new(Fixture {
            calls: calls.clone(),
            fail: true,
        }))
        .unwrap();
    assert!(modules.activate(&["fixture".into()], &[]).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
