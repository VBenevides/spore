use serde_json::json;
use spore_policy::{ExecutionOutput, ExecutionProfile, Operation, fake::FakeEnvironment};
use spore_tools::builtins;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn omitted_shell_deadline_is_not_an_implicit_two_minute_timer() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    for (argument, expected) in [
        (None, 0),
        (Some(3_600_001), 3_600_001),
        (Some(2_147_483_647), 2_147_483_647),
    ] {
        let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 0,
            truncated: false,
        }]);
        let mut arguments = json!({"command":"printf done"});
        if let Some(value) = argument {
            arguments["timeout_ms"] = json!(value);
        }
        tool.execute(arguments, &environment, CancellationToken::new())
            .await
            .unwrap();
        assert!(
            matches!(&environment.operations()[0], Operation::Shell { timeout_ms, .. } if *timeout_ms == expected)
        );
    }
}

#[tokio::test]
async fn structured_stdout_up_to_fifty_kib_is_rendered_without_another_cut() {
    let tool = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "search")
        .unwrap();
    let stdout = "x".repeat(50 * 1024);
    let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
        stdout: stdout.clone(),
        stderr: String::new(),
        exit_code: 0,
        truncated: false,
    }]);
    let output = tool
        .execute(
            json!({"path":".","query":"x"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.ends_with(&stdout), "search output was cut again");
    assert!(!output.contains("preview truncated"));
}

#[tokio::test]
async fn batch_tool_accepts_sixty_five_hunks_and_read_keeps_its_full_visible_receipt() {
    let root = tempfile::tempdir().unwrap();
    let content = (0..65)
        .map(|index| format!("entry-{index:03}\n"))
        .collect::<String>();
    std::fs::write(root.path().join("file"), &content).unwrap();
    let env = spore_policy::select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let tools = builtins();
    let read = tools
        .iter()
        .find(|tool| tool.definition().name == "read")
        .unwrap();
    let edit = tools
        .iter()
        .find(|tool| tool.definition().name == "edit")
        .unwrap();
    assert!(
        edit.definition().parameters["properties"]["edits"]
            .get("maxItems")
            .is_none()
    );
    read.execute(
        json!({"path":"file"}),
        env.as_ref(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let edits = (0..65).map(|index| json!({"old_text":format!("entry-{index:03}"),"new_text":format!("changed-{index:03}")})).collect::<Vec<_>>();
    edit.execute(
        json!({"path":"file","edits":edits}),
        env.as_ref(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("file")).unwrap(),
        content.replace("entry-", "changed-")
    );

    let line = "β".repeat((51_200 - 4) / 2);
    std::fs::write(root.path().join("wide"), format!("{line}\n")).unwrap();
    let output = read
        .execute(
            json!({"path":"wide"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.contains("Read-Range: 1-1"));
    assert!(output.ends_with(&format!("1: {line}\n")));
    edit.execute(
        json!({"path":"wide","old_text":line,"new_text":"short"}),
        env.as_ref(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("wide")).unwrap(),
        "short\n"
    );
}
