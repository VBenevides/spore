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
