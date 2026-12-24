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

#[tokio::test]
async fn search_tool_advertises_and_executes_extended_native_features() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("src/nested")).unwrap();
    std::fs::write(
        root.path().join("src/main.rs"),
        "alpha one\nbeta two\nneedle café\ntail\n",
    )
    .unwrap();
    std::fs::write(root.path().join("src/skip.rs"), "alpha skip\n").unwrap();
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let tools = builtins();
    let search = tools
        .iter()
        .find(|tool| tool.definition().name == "search")
        .unwrap();
    let definition = search.definition();
    let properties = &definition.parameters["properties"];
    for field in [
        "query",
        "queries",
        "include",
        "exclude",
        "context",
        "files_only",
    ] {
        assert!(properties.get(field).is_some(), "missing {field}");
    }
    assert!(definition.description.contains("outcome"));
    spore_policy::ToolPolicy::new(spore_policy::Mode::Ask, ["search"])
        .authorize("search", search.read_only(), &CancellationToken::new())
        .unwrap();
    assert!(
        spore_policy::ToolPolicy::new(spore_policy::Mode::Ask, ["read"])
            .authorize("search", search.read_only(), &CancellationToken::new())
            .is_err(),
        "an ASK policy that excludes search must deny it"
    );

    let output = search
        .execute(
            json!({
                "path": ".",
                "queries": ["alpha", "café"],
                "include": ["src/**/*.rs"],
                "exclude": ["**/skip.rs"],
                "context": 1
            }),
            environment.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(result["backend"], "builtin");
    assert_eq!(result["outcome"], "matches");
    assert_eq!(result["matches"].as_array().unwrap().len(), 2);
    assert_eq!(result["matches"][1]["line"], 3);
    assert_eq!(result["matches"][1]["range"], serde_json::json!([2, 4]));
    assert_eq!(result["matches"][1]["context"].as_array().unwrap().len(), 2);

    let files_only = search
        .execute(
            json!({"path":".","query":"alpha","files_only":true}),
            environment.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&files_only).unwrap();
    assert_eq!(value["matches"].as_array().unwrap().len(), 2);
    assert!(value["matches"][0].get("line").is_none());

    let no_match = search
        .execute(
            json!({"path":".","queries":["absent-one","absent-two"]}),
            environment.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&no_match).unwrap();
    assert_eq!(value["outcome"], "no_match");
    assert!(value["matches"].as_array().unwrap().is_empty());
    assert_eq!(value["truncated"], false);

    for invalid in [
        json!({"path":".","query":"x","include":["["]}),
        json!({"path":".","query":"(","regex":true}),
        json!({"path":".","query":"x","exclude":["../escape"]}),
    ] {
        assert!(
            search
                .execute(invalid, environment.as_ref(), CancellationToken::new())
                .await
                .is_err(),
            "invalid patterns must be validation errors, not no-match results"
        );
    }
    environment.shutdown().await.unwrap();
}

#[tokio::test]
async fn search_validation_runs_before_the_backend_and_previews_grant_no_receipts() {
    use spore_policy::{ExecutionOutput, fake::FakeEnvironment};

    let fake = FakeEnvironment::with_outputs(vec![ExecutionOutput {
        stdout: String::new(),
        stderr: String::new(),
        exit_code: 0,
        truncated: false,
    }]);
    let tools = builtins();
    let search = tools
        .iter()
        .find(|tool| tool.definition().name == "search")
        .unwrap();
    let mut many = json!({"path":".","queries":[]});
    many["queries"] = json!(vec!["x"; 17]);
    let invalid = vec![
        json!({"path":".","query":"x","queries":["x"]}),
        json!({"path":".","queries":[]}),
        many,
        json!({"path":".","query":""}),
        json!({"path":".","query":"x","queries":[""]}),
        json!({"path":".","query":"x","context":21}),
        json!({"path":".","query":"x","files_only":"yes"}),
    ];
    for arguments in invalid {
        assert!(
            search
                .execute(arguments, &fake, CancellationToken::new())
                .await
                .is_err()
        );
    }
    assert!(
        fake.operations().is_empty(),
        "invalid search requests reached execution"
    );

    let root = tempfile::tempdir().unwrap();
    let mut lines = "filler line\n".repeat(2_050);
    lines.push_str("unique_old_value\n");
    std::fs::write(root.path().join("large.txt"), lines).unwrap();
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let tools = builtins();
    let search = tools
        .iter()
        .find(|tool| tool.definition().name == "search")
        .unwrap();
    let output = search
        .execute(
            json!({"path":".","query":"unique_old_value"}),
            environment.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.contains("unique_old_value"), "{output}");
    let edit = tools
        .iter()
        .find(|tool| tool.definition().name == "edit")
        .unwrap();
    assert!(
        edit.execute(
            json!({"path":"large.txt","old_text":"unique_old_value","new_text":"changed"}),
            environment.as_ref(),
            CancellationToken::new(),
        )
        .await
        .is_err(),
        "a search preview must not authorize an edit outside the displayed read range"
    );
    assert!(
        std::fs::read_to_string(root.path().join("large.txt"))
            .unwrap()
            .contains("unique_old_value")
    );
    environment.shutdown().await.unwrap();
}
