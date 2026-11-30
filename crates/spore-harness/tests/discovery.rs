use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::Tool;
use spore_harness::{application::Application, config::Config, discovery};
use spore_models::ToolDefinition;
use spore_policy::{ExecutionEnvironment, ExecutionError, Mode, ToolPolicy, fake::FakeEnvironment};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio_util::sync::CancellationToken;
struct Fixture(Arc<AtomicBool>);
#[async_trait]
impl Tool for Fixture {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "optional".into(),
            description: if self.0.load(Ordering::Acquire) {
                "changed"
            } else {
                "stable metadata"
            }
            .into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn read_only(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        _arguments: Value,
        _environment: &dyn ExecutionEnvironment,
        _cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        Ok("executed".into())
    }
}
fn fixture(changed: Arc<AtomicBool>) -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(Fixture(changed))]
}
struct Named(String);
#[async_trait]
impl Tool for Named {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.0.clone(),
            description: format!("{} fixture", self.0),
            parameters: json!({"type":"object"}),
        }
    }
    fn read_only(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        _arguments: Value,
        _environment: &dyn ExecutionEnvironment,
        _cancel: CancellationToken,
    ) -> Result<String, ExecutionError> {
        Ok("executed".into())
    }
}
#[tokio::test]
async fn search_load_and_execution_are_bounded_session_scoped_and_separate_from_policy() {
    let changed = Arc::new(AtomicBool::new(false));
    let tools = discovery::configure(fixture(changed.clone()), &["optional".into()]).unwrap();
    let optional = &tools[0];
    let discover = &tools[1];
    let environment = FakeEnvironment::default();
    let cancel = CancellationToken::new();
    assert!(!optional.exposed());
    assert!(
        optional
            .execute(json!({}), &environment, cancel.clone())
            .await
            .is_err()
    );
    assert!(
        discover
            .execute(json!({"query":"metadata"}), &environment, cancel.clone())
            .await
            .unwrap()
            .contains("optional")
    );
    assert!(!optional.exposed());
    assert!(
        discover
            .execute(json!({"load":"missing"}), &environment, cancel.clone())
            .await
            .is_err()
    );
    assert!(
        discover
            .execute(json!({"load":"optional"}), &environment, cancel.clone())
            .await
            .unwrap()
            .contains("parameters")
    );
    assert!(optional.exposed());
    assert!(
        ToolPolicy::new(Mode::Ask, Vec::<String>::new())
            .authorize("optional", true, &cancel)
            .is_err()
    );
    assert_eq!(
        optional
            .execute(json!({}), &environment, cancel.clone())
            .await
            .unwrap(),
        "executed"
    );
    let next = discovery::configure(fixture(changed.clone()), &["optional".into()]).unwrap();
    assert!(!next[0].exposed());
    optional.reset_session();
    assert!(!optional.exposed());
    discover
        .execute(json!({"load":"optional"}), &environment, cancel.clone())
        .await
        .unwrap();
    assert!(optional.exposed());
    changed.store(true, Ordering::Release);
    assert!(
        optional
            .execute(json!({}), &environment, cancel.clone())
            .await
            .is_err()
    );
    assert!(!optional.exposed());
    assert!(
        discover
            .execute(json!({"load":"optional"}), &environment, cancel.clone())
            .await
            .is_err()
    );
    cancel.cancel();
    assert!(
        discover
            .execute(json!({"query":""}), &environment, cancel)
            .await
            .is_err()
    );
}
#[tokio::test]
async fn deferred_config_authorizes_discovery_through_the_effective_policy() {
    let changed = Arc::new(AtomicBool::new(false));
    let config = Config {
        mode: Mode::Act,
        tools: vec!["optional".into()],
        deferred_tools: vec!["optional".into()],
        ..Default::default()
    };
    let tools = discovery::configure(fixture(changed), &config.deferred_tools).unwrap();
    assert_eq!(tools.len(), 2);
    assert!(
        config
            .effective_tools()
            .iter()
            .any(|name| name == "discover_tools")
    );
    let policy = ToolPolicy::new(config.mode, config.effective_tools());
    let cancel = CancellationToken::new();
    assert!(policy.authorize("discover_tools", true, &cancel).is_ok());
    assert!(policy.authorize("optional", true, &cancel).is_ok());
    assert!(!tools[0].exposed());
    assert!(
        tools[1]
            .execute(
                json!({"query":"stable"}),
                &FakeEnvironment::default(),
                cancel
            )
            .await
            .is_ok()
    );
}

#[test]
fn conflicting_disabled_unknown_and_large_catalog_selections_fail() {
    let changed = Arc::new(AtomicBool::new(false));
    assert!(discovery::configure(vec![], &["optional".into()]).is_err());
    assert!(discovery::configure(fixture(changed.clone()), &["missing".into()]).is_err());
    assert!(
        discovery::configure(
            fixture(changed.clone()),
            &["optional".into(), "optional".into()]
        )
        .is_err()
    );
    assert!(discovery::configure(fixture(changed.clone()), &vec!["optional".into(); 33]).is_err());
    let mut tools = fixture(changed.clone());
    tools.extend(fixture(changed));
    assert!(discovery::configure(tools, &["optional".into()]).is_err());
}

#[tokio::test]
async fn default_config_hides_optional_schemas_and_advertises_discovery() {
    let config = Config {
        mode: Mode::Act,
        tools: [
            "read",
            "write",
            "edit",
            "bash",
            "search",
            "delegate",
            "discover_tools",
            "web_search",
            "ask_user_question",
        ]
        .map(String::from)
        .to_vec(),
        ..Default::default()
    };
    assert_eq!(
        config.effective_deferred_tools(),
        ["search", "delegate", "web_search"]
    );
    let tools: Vec<Arc<dyn Tool>> = config
        .tools
        .iter()
        .filter(|name| name.as_str() != "discover_tools")
        .map(|name| Arc::new(Named(name.clone())) as Arc<dyn Tool>)
        .collect();
    let tools = discovery::configure(tools, &config.effective_deferred_tools()).unwrap();
    let by_name = |name: &str| {
        tools
            .iter()
            .find(|tool| tool.definition().name == name)
            .unwrap_or_else(|| panic!("missing {name}"))
    };
    for name in [
        "read",
        "write",
        "edit",
        "bash",
        "discover_tools",
        "ask_user_question",
    ] {
        assert!(by_name(name).exposed(), "{name} should start advertised");
    }
    for name in ["search", "delegate", "web_search"] {
        assert!(!by_name(name).exposed(), "{name} should start hidden");
    }
    by_name("discover_tools")
        .execute(
            json!({"load":"web_search"}),
            &FakeEnvironment::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(by_name("web_search").exposed());
    assert!(!by_name("search").exposed());
}

#[tokio::test]
async fn enabled_ask_user_question_stays_eager_while_other_optional_tools_are_deferred() {
    let config = Config {
        backend: "none".into(),
        delegation_enabled: false,
        tools: ["read", "ask_user_question", "web_search"]
            .map(String::from)
            .to_vec(),
        defer_optional_tools: true,
        ..Default::default()
    };
    let deferred = config.effective_deferred_tools();
    assert!(
        deferred.iter().any(|name| name == "web_search"),
        "{deferred:?}"
    );
    assert!(
        !deferred.iter().any(|name| name == "ask_user_question"),
        "{deferred:?}"
    );
    let effective = config.effective_tools();
    assert!(effective.iter().any(|name| name == "ask_user_question"));
    assert!(effective.iter().any(|name| name == "discover_tools"));

    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        ..config
    };
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let registered = app.registered_tools();
    assert!(
        registered.iter().any(|name| name == "ask_user_question"),
        "ask_user_question should be registered: {registered:?}"
    );
    app.shutdown().await.unwrap();
}
