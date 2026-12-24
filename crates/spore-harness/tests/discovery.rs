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
            description: if self.0 == "long_meta" {
                format!("{} fixture", "界".repeat(201))
            } else {
                format!("{} fixture", self.0)
            },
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
async fn listing_and_searching_discovery_match_the_documented_catalog_scope() {
    let names: Vec<_> = (0..25)
        .map(|index| format!("optional_{index:02}"))
        .collect();
    let mut native: Vec<Arc<dyn Tool>> = names
        .iter()
        .map(|name| Arc::new(Named(name.clone())) as Arc<dyn Tool>)
        .collect();
    native.push(Arc::new(Named("eager".into())));
    let tools = discovery::configure(native, &names).unwrap();
    let discover = tools.last().unwrap();
    let env = FakeEnvironment::default();
    let cancel = CancellationToken::new();
    for (query, count) in [
        ("", 20),
        ("OPTIONAL_24", 1),
        ("optional 24", 0),
        ("eager", 0),
    ] {
        let output = discover
            .execute(json!({"query":query}), &env, cancel.clone())
            .await
            .unwrap();
        let output: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(output["limit"], 20);
        assert_eq!(
            output["results"].as_array().unwrap().len(),
            count,
            "{query}: {output}"
        );
        assert!(tools[..25].iter().all(|tool| !tool.exposed()));
    }
    discover
        .execute(json!({"load":"optional_24"}), &env, cancel.clone())
        .await
        .unwrap();
    let output = discover
        .execute(json!({"query":"optional_24"}), &env, cancel.clone())
        .await
        .unwrap();
    let output: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(output["results"][0]["name"], "optional_24");
    assert!(tools[24].exposed());
    for invalid in [json!({}), json!({"query":"", "load":"optional_24"})] {
        assert!(
            discover
                .execute(invalid, &env, cancel.clone())
                .await
                .is_err()
        );
    }
}

#[test]
fn deferred_wrappers_preserve_explicit_tool_guidance() {
    let tools = spore_tools::builtins();
    let search = tools
        .iter()
        .find(|tool| tool.definition().name == "search")
        .unwrap();
    let wrapped = discovery::configure(vec![search.clone()], &["search".into()]).unwrap();
    assert!(search.prompt_snippet().is_some());
    assert_eq!(wrapped[0].prompt_snippet(), search.prompt_snippet());
}

#[tokio::test]
async fn discovery_short_metadata_is_bounded_but_loaded_schema_is_complete() {
    let tools = discovery::configure(
        vec![Arc::new(Named("long_meta".into()))],
        &["long_meta".into()],
    )
    .unwrap();
    let discovery = tools.last().unwrap();
    let environment = FakeEnvironment::default();
    let result = discovery
        .execute(json!({"query":""}), &environment, CancellationToken::new())
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&result).unwrap();
    let description = result["results"][0]["description"].as_str().unwrap();
    assert_eq!(description.chars().count(), 200);
    assert!(description.ends_with('…'));
    let result = discovery
        .execute(
            json!({"load":"long_meta"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(result.contains("fixture"));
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

fn resource_discovery_config(root: &std::path::Path, enabled: bool) -> Config {
    use spore_models::{Reply, ToolCall, scripted::Step};
    let workspace = root.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let mut calls = vec![("discover_tools", json!({"query":"resources"}))];
    if enabled {
        calls.extend([
            ("discover_tools", json!({"load":"resources"})),
            ("resources", json!({"action":"list"})),
            (
                "resources",
                json!({"action":"reference", "name":"format-commit/references/STE_WRITING.md"}),
            ),
        ]);
    }
    let mut steps: Vec<_> = calls
        .into_iter()
        .enumerate()
        .map(|(index, (name, arguments))| Step {
            reply: Reply {
                tool_calls: vec![ToolCall {
                    id: format!("resource-{index}"),
                    name: name.into(),
                    arguments,
                }],
                ..Default::default()
            },
            ..Default::default()
        })
        .collect();
    steps.push(Step {
        reply: Reply {
            text: "resource discovery complete".into(),
            ..Default::default()
        },
        ..Default::default()
    });
    let script = root.join("script.json");
    std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
    let mut config = Config {
        workspace,
        state_dir: root.join("state"),
        script: Some(script),
        backend: "none".into(),
        mode: Mode::Ask,
        delegation_enabled: false,
        ..Default::default()
    };
    if !enabled {
        config.tools.retain(|name| name != "resources");
    }
    config
}

#[tokio::test]
async fn fresh_defaults_discover_load_and_read_skill_resources_through_the_agent() {
    let root = tempfile::tempdir().unwrap();
    let config = resource_discovery_config(root.path(), true);
    assert!(config.tools.iter().any(|name| name == "resources"));
    assert!(
        config
            .effective_deferred_tools()
            .iter()
            .any(|name| name == "resources")
    );
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert!(
        app.registered_tools()
            .iter()
            .any(|name| name == "resources")
    );
    let (events, _receiver) = tokio::sync::mpsc::channel(128);
    assert_eq!(
        app.prompt(
            "Find the format-commit skill and its writing rules",
            events,
            CancellationToken::new()
        )
        .await
        .unwrap(),
        "resource discovery complete"
    );
    let outcomes: Vec<Value> = app
        .display_records()
        .iter()
        .filter(|record| record["type"] == "tool_outcome")
        .map(|record| {
            assert_eq!(record["message"]["is_error"], false, "{record}");
            serde_json::from_str(record["message"]["text"].as_str().unwrap()).unwrap()
        })
        .collect();
    assert_eq!(outcomes.len(), 4);
    assert!(
        outcomes[0]["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "resources" && item["loaded"] == false)
    );
    assert_eq!(outcomes[1]["name"], "resources");
    assert!(outcomes[2]["resources"].is_array());
    assert_eq!(
        outcomes[3]["text"],
        include_str!("../../../skills/format-commit/references/STE_WRITING.md")
    );
    assert!(
        app.registered_tools()
            .iter()
            .any(|name| name == "resources")
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_resource_opt_out_stays_out_of_discovery_and_policy() {
    let root = tempfile::tempdir().unwrap();
    let config = resource_discovery_config(root.path(), false);
    let cancel = CancellationToken::new();
    assert!(
        ToolPolicy::new(config.mode, config.effective_tools())
            .authorize("resources", true, &cancel)
            .is_err()
    );
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let (events, _receiver) = tokio::sync::mpsc::channel(128);
    app.prompt("Find available resources", events, cancel)
        .await
        .unwrap();
    let outcome = app
        .display_records()
        .iter()
        .find(|record| record["type"] == "tool_outcome")
        .unwrap();
    let value: Value = serde_json::from_str(outcome["message"]["text"].as_str().unwrap()).unwrap();
    assert!(
        !value["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "resources")
    );
    assert!(
        !app.registered_tools()
            .iter()
            .any(|name| name == "resources")
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn discovery_guides_web_research_and_loads_only_enabled_web_schemas() {
    let names = ["web_search".to_string(), "url_context".to_string()];
    let tools = discovery::configure(
        names
            .iter()
            .map(|name| Arc::new(Named(name.clone())) as Arc<dyn Tool>)
            .collect(),
        &names,
    )
    .unwrap();
    let discover = tools
        .iter()
        .find(|tool| tool.definition().name == "discover_tools")
        .unwrap();
    let description = discover.definition().description;
    for instruction in [
        "{\"query\":\"\"} to list up to 20 deferred tools",
        "{\"load\":\"exact_name\"} to load one schema",
        "Supply exactly one field",
        "catalog excludes eager tools",
        "includes deferred tools even after loading",
        "A search match does not load a schema",
        "Use one substring per query",
        "prefer enabled web_search and url_context over shell HTTP commands such as curl",
        "search for web_search or url_context, then load the exact name",
        "before calling it or declaring web research unavailable",
        "Discovery never grants execution permission or bypasses a network restriction",
        "If a web tool is disabled or denied, report the limitation",
    ] {
        assert!(
            description.contains(instruction),
            "missing guidance: {instruction}"
        );
    }
    let environment = FakeEnvironment::default();
    for name in &names {
        let tool = tools
            .iter()
            .find(|tool| tool.definition().name == *name)
            .unwrap();
        assert!(!tool.exposed());
        let result = discover
            .execute(
                json!({"query":name}),
                &environment,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let result: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(result["results"][0]["name"], name.as_str());
        assert!(!tool.exposed(), "search must not load a schema");
        discover
            .execute(json!({"load":name}), &environment, CancellationToken::new())
            .await
            .unwrap();
        assert!(tool.exposed());
    }
    assert!(
        discover
            .execute(
                json!({"load":"disabled_web_tool"}),
                &environment,
                CancellationToken::new()
            )
            .await
            .is_err()
    );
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
        delegation_enabled: true,
        ..Default::default()
    };
    assert_eq!(
        config.effective_deferred_tools(),
        ["delegate", "web_search", "ask_user_question"]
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
    for name in ["read", "search", "write", "edit", "bash", "discover_tools"] {
        assert!(by_name(name).exposed(), "{name} should start advertised");
    }
    for name in ["delegate", "web_search", "ask_user_question"] {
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
    assert!(by_name("search").exposed());
}

#[tokio::test]
async fn enabled_optional_control_tool_is_deferred_with_the_other_optional_tools() {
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
        deferred.iter().any(|name| name == "ask_user_question"),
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
