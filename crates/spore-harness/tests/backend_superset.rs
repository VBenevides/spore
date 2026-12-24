//! A core interface override must not turn the regular preset into slim.
use spore_agent::native::{Composition, Source};
use spore_harness::{application::Application, config::Config};

#[tokio::test]
async fn regular_retains_extended_tools_and_delegation_with_slim_core_overrides() {
    for schemas in [Source::Spore, Source::Pi] {
        for output in [Source::Spore, Source::Pi] {
            let root = tempfile::tempdir().unwrap();
            let workspace = root.path().join("work");
            std::fs::create_dir(&workspace).unwrap();
            let mut app = Application::open(
                Config {
                    workspace,
                    state_dir: root.path().join("state"),
                    backend: "none".into(),
                    delegation_enabled: true,
                    web_network: false,
                    agent_backend: Composition {
                        tool_schemas: Some(schemas),
                        tool_output: Some(output),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                std::env::current_exe().unwrap(),
                None,
            )
            .await
            .unwrap();
            let registered = app.registered_tools();
            for name in [
                "read",
                "bash",
                "edit",
                "write",
                "search",
                "jobs",
                "service",
                "discover_tools",
                "delegate",
            ] {
                assert!(
                    registered.iter().any(|tool| tool == name),
                    "{schemas:?}/{output:?} lost {name}: {registered:?}"
                );
            }
            let snapshot = app.snapshot();
            assert_eq!(snapshot["agent_backend"]["tools"], "spore-regular");
            assert_eq!(snapshot["agent_backend"]["context"], "spore-regular");
            assert_eq!(snapshot["delegation"]["enabled"], true);
            app.shutdown().await.unwrap();
        }
    }
}
