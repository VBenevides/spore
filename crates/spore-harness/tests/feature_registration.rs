use spore_harness::{application::Application, config::Config};

#[tokio::test]
async fn optional_tools_register_independently_without_lsp() {
    for name in [
        "lsp",
        "mcp",
        "resources",
        "web_search",
        "url_context",
        "browser",
        "debugger",
        "code_worker",
    ] {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let config = Config {
            workspace,
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            tools: vec![name.into()],
            ..Default::default()
        };
        let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
            .await
            .unwrap();
        let registered = app.registered_tools();
        assert!(
            registered.iter().any(|tool| tool == name),
            "{name}: {registered:?}"
        );
        assert!(
            registered.iter().any(|tool| tool == "discover_tools"),
            "{name} needs discovery: {registered:?}"
        );
        assert!(
            registered
                .iter()
                .all(|tool| tool == name || tool == "discover_tools"),
            "{name}: {registered:?}"
        );
        app.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn jobs_and_services_register_independently_when_selected() {
    for (tools, has_jobs, has_service) in [
        (vec!["bash"], false, false),
        (vec!["bash", "jobs"], true, false),
        (vec!["bash", "service"], false, true),
        (vec!["bash", "jobs", "service"], true, true),
    ] {
        let root = tempfile::tempdir().unwrap();
        let config = Config {
            workspace: root.path().into(),
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            tools: tools.iter().map(|name| (*name).into()).collect(),
            ..Default::default()
        };
        let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
            .await
            .unwrap();
        let registered = app.registered_tools();
        assert_eq!(
            registered.iter().any(|name| name == "jobs"),
            has_jobs,
            "{tools:?}"
        );
        assert_eq!(
            registered.iter().any(|name| name == "service"),
            has_service,
            "{tools:?}"
        );
        assert_eq!(app.job_handle().is_some(), has_jobs || has_service);
        app.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn a_service_only_session_can_start_and_list_a_service_through_the_agent() {
    use serde_json::{Value, json};
    use spore_models::{Reply, ToolCall, scripted::Step};
    use spore_policy::Mode;
    use tokio_util::sync::CancellationToken;

    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let mut steps: Vec<_> = [
        json!({"action":"start","id":"demo","command":"sleep 300"}),
        json!({"action":"list"}),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, arguments)| Step {
        reply: Reply {
            tool_calls: vec![ToolCall {
                id: format!("service-{index}"),
                name: "service".into(),
                arguments,
            }],
            ..Default::default()
        },
        ..Default::default()
    })
    .collect();
    steps.push(Step {
        reply: Reply {
            text: "service ready".into(),
            ..Default::default()
        },
        ..Default::default()
    });
    let script = root.path().join("script.json");
    std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        mode: Mode::Act,
        script: Some(script),
        delegation_enabled: false,
        tools: vec!["service".into(), "bash".into()],
        ..Default::default()
    };
    let mut app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    assert!(app.registered_tools().iter().any(|name| name == "service"));
    assert!(!app.registered_tools().iter().any(|name| name == "jobs"));
    let (tx, _rx) = tokio::sync::mpsc::channel(128);
    app.prompt("Start and list demo", tx, CancellationToken::new())
        .await
        .unwrap();
    let outcomes: Vec<Value> = app
        .display_records()
        .iter()
        .filter(|record| record["type"] == "tool_outcome")
        .map(|record| {
            assert_eq!(record["message"]["is_error"], false, "{record}");
            serde_json::from_str(record["message"]["text"].as_str().unwrap()).unwrap()
        })
        .collect();
    assert_eq!(outcomes.len(), 2);
    let handle = app.job_handle().unwrap();
    let session = handle.session().unwrap();
    let listed = handle.list(&session).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].kind, spore_protocol::JobKind::Service);
    assert_eq!(listed[0].status, spore_protocol::JobStatus::Running);
    println!("demo: running service, session {session}");
    app.shutdown().await.unwrap();
    assert!(
        handle
            .list(&session)
            .await
            .unwrap()
            .iter()
            .all(|job| job.status != spore_protocol::JobStatus::Running)
    );
}
