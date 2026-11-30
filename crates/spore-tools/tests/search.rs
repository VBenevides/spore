use serde_json::json;
use spore_policy::{ExecutionProfile, select_backend};
use spore_tools::builtins;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn search_finds_unicode_text_without_crossing_workspace_roots() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(
        workspace.path().join("example.rs"),
        "fn greeting() {\n    // café\n}\n",
    )
    .unwrap();
    std::fs::write(outside.path().join("secret.rs"), "café outside\n").unwrap();
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: workspace.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let tools = builtins();
    let search = tools
        .iter()
        .find(|tool| tool.definition().name == "search")
        .expect("search must be available as a built-in tool");
    assert!(search.read_only());
    spore_policy::ToolPolicy::new(spore_policy::Mode::Ask, ["search"])
        .authorize("search", search.read_only(), &CancellationToken::new())
        .unwrap();
    let result = search
        .execute(
            json!({"path":".","query":"café","kind":"text"}),
            environment.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(result.contains("example.rs"));
    assert!(result.contains("café"));
    assert!(!result.contains("secret.rs"));
    assert!(
        search
            .execute(
                json!({"path":outside.path().to_str().unwrap(),"query":"café","kind":"text"}),
                environment.as_ref(),
                CancellationToken::new(),
            )
            .await
            .is_err()
    );
    for arguments in [
        json!({"path":".","query":"café","kind":"ast"}),
        json!({"path":".","query":"café","limit":0}),
        json!({"path":".","query":"café","command":"touch unexpected"}),
    ] {
        assert!(
            search
                .execute(arguments, environment.as_ref(), CancellationToken::new())
                .await
                .is_err()
        );
    }
    let result = search
        .execute(
            json!({"path":".","query":"café"}),
            environment.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(result.contains("example.rs"));
    let result: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["matches"][0]["line"], 2);
    environment.shutdown().await.unwrap();
}
