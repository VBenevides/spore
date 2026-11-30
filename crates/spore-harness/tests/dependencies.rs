#[test]
fn protocol_provider_catalog_matches_the_model_kinds() {
    for name in spore_protocol::providers::names() {
        let kind: spore_models::http::Kind = serde_json::from_value(serde_json::json!(name))
            .unwrap_or_else(|error| {
                panic!("provider {name} is unknown to the model layer: {error}")
            });
        assert_eq!(spore_models::http::Kind::name(kind), name);
    }
}

#[test]
fn terminal_and_runtime_details_stay_outside_core_contracts() {
    let tui = include_str!("../../spore-tui/Cargo.toml");
    for forbidden in [
        "spore-agent",
        "spore-models",
        "spore-policy",
        "spore-harness",
        "spore-tools",
    ] {
        assert!(!tui.contains(forbidden), "TUI imports {forbidden}");
    }
    let protocol = include_str!("../../spore-protocol/Cargo.toml");
    for forbidden in ["spore-", "ratatui", "crossterm", "reqwest"] {
        if forbidden == "spore-" {
            assert!(!protocol.contains("path ="));
        } else {
            assert!(!protocol.contains(forbidden));
        }
    }
    for contract in [
        include_str!("../../spore-agent/src/lib.rs"),
        include_str!("../../spore-models/src/lib.rs"),
    ] {
        assert!(!contract.contains("Command::new(\"bwrap\")"));
        assert!(!contract.contains("crossterm"));
    }
}
