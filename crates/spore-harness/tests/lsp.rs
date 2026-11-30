use serde_json::json;
use sha2::{Digest, Sha256};
use spore_agent::Tool;
use spore_harness::{config::Config, lsp::Lsp, project_trust::Approval};
use spore_policy::{ExecutionProfile, Mode, ToolPolicy, select_backend};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn advanced_actions_are_exposed_and_rename_is_preview_only() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("fixture.py"),
        include_str!("../../spore-policy/tests/fixtures/lsp_advanced.py"),
    )
    .unwrap();
    std::fs::write(root.path().join("source.rs"), "fn main() {}\n").unwrap();
    std::fs::write(root.path().join("nested.rs"), "fn nested() {}\n").unwrap();
    let bytes = br#"{"lsp":{"demo":{"program":"/usr/bin/python3","arguments":["fixture.py"]}}}"#;
    std::fs::write(root.path().join("commands.json"), bytes).unwrap();
    let mut config = Config {
        workspace: root.path().into(),
        ..Default::default()
    };
    config.tools.push("lsp".into());
    config.project_trust.push(Approval {
        project_root: root.path().canonicalize().unwrap(),
        configuration: "commands.json".into(),
        sha256: format!("{:x}", Sha256::digest(bytes)),
    });
    assert!(config.validate().is_ok());
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let tool = Lsp::new(config);
    let definition = tool.definition();
    let actions = definition.parameters["properties"]["action"]["enum"]
        .as_array()
        .unwrap();
    for action in [
        "implementation",
        "type_definition",
        "signature_help",
        "document_symbols",
        "workspace_symbols",
        "formatting",
        "rename",
    ] {
        assert!(actions.iter().any(|value| value == action), "{action}");
    }
    assert!(definition.description.contains("preview"));
    assert!(definition.description.contains("never applies edits"));

    let arguments = json!({"configuration":"commands.json","server":"demo","path":"source.rs","language":"rust"});
    let mut formatting = arguments.clone();
    formatting["action"] = json!("formatting");
    let output = tool
        .execute(formatting, env.as_ref(), CancellationToken::new())
        .await
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(output["result"].as_array().unwrap().len(), 2);
    assert_eq!(
        std::fs::read_to_string(root.path().join("source.rs")).unwrap(),
        "fn main() {}\n"
    );

    let mut symbols = arguments.clone();
    symbols["action"] = json!("workspace_symbols");
    symbols["query"] = json!("many");
    let output = tool
        .execute(symbols, env.as_ref(), CancellationToken::new())
        .await
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(output["result"].as_array().unwrap().len(), 200);
    assert_eq!(output["truncated"], true);

    let mut missing_query = arguments.clone();
    missing_query["action"] = json!("workspace_symbols");
    assert!(
        tool.execute(missing_query, env.as_ref(), CancellationToken::new())
            .await
            .is_err()
    );

    let mut rename = arguments.clone();
    rename["action"] = json!("rename");
    rename["new_name"] = json!("renamed");
    let output = tool
        .execute(rename.clone(), env.as_ref(), CancellationToken::new())
        .await
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(output["preview"], true);
    assert_eq!(output["result"]["preview"], true);
    assert!(output["result"]["changes"]["source.rs"].is_array());
    assert!(!output.to_string().contains(root.path().to_str().unwrap()));
    assert_eq!(
        std::fs::read_to_string(root.path().join("source.rs")).unwrap(),
        "fn main() {}\n"
    );

    let mut invalid = rename.clone();
    invalid["new_name"] = json!("line\nbreak");
    assert!(
        tool.execute(invalid, env.as_ref(), CancellationToken::new())
            .await
            .is_err()
    );
    let mut invalid = rename.clone();
    invalid["new_name"] = json!("traversal");
    assert!(
        tool.execute(invalid, env.as_ref(), CancellationToken::new())
            .await
            .is_err()
    );
    let mut invalid = arguments.clone();
    invalid["action"] = json!("hover");
    invalid["new_name"] = json!("unused");
    assert!(
        tool.execute(invalid, env.as_ref(), CancellationToken::new())
            .await
            .is_err()
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn tool_requires_execution_permission_and_rechecks_project_trust() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("fixture.py"),
        include_str!("../../../tests/fixtures/lsp_server.py"),
    )
    .unwrap();
    std::fs::write(root.path().join("source.rs"), "fn main() {}\n").unwrap();
    let bytes = br#"{"lsp":{"demo":{"program":"/usr/bin/python3","arguments":["fixture.py"]}}}"#;
    std::fs::write(root.path().join("commands.json"), bytes).unwrap();
    let mut config = Config {
        workspace: root.path().into(),
        ..Default::default()
    };
    assert!(!config.tools.iter().any(|name| name == "lsp"));
    config.tools.push("lsp".into());
    assert!(config.validate().is_ok());
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let arguments = json!({"configuration":"commands.json","server":"demo","path":"source.rs","language":"rust","action":"hover"});
    let tool = Lsp::new(config.clone());
    assert!(!tool.read_only());
    assert!(
        ToolPolicy::new(Mode::Ask, ["lsp"])
            .authorize("lsp", tool.read_only(), &CancellationToken::new())
            .is_err()
    );
    assert!(
        tool.execute(arguments.clone(), env.as_ref(), CancellationToken::new())
            .await
            .is_err()
    );
    config.project_trust.push(Approval {
        project_root: root.path().canonicalize().unwrap(),
        configuration: "commands.json".into(),
        sha256: format!("{:x}", Sha256::digest(bytes)),
    });
    let tool = Lsp::new(config);
    assert!(
        tool.execute(arguments.clone(), env.as_ref(), CancellationToken::new())
            .await
            .unwrap()
            .contains("fn main()")
    );
    let mut forged = arguments.clone();
    forged["program"] = json!("/bin/sh");
    assert!(
        tool.execute(forged, env.as_ref(), CancellationToken::new())
            .await
            .is_err()
    );
    std::fs::write(root.path().join("commands.json"), "{}").unwrap();
    assert!(
        tool.execute(arguments, env.as_ref(), CancellationToken::new())
            .await
            .is_err()
    );
    env.shutdown().await.unwrap();
}
