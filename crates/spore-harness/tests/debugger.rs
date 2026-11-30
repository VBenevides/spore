use serde_json::json;
use spore_agent::Tool;
use spore_harness::{config::Config, debugger::Debugger};
use spore_policy::{ExecutionProfile, Mode, ToolPolicy, select_backend};
use tokio_util::sync::CancellationToken;

fn setup() -> (tempfile::TempDir, Config) {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("adapter.py"),
        include_str!("../../../tests/fixtures/dap_adapter.py"),
    )
    .unwrap();
    std::fs::write(root.path().join("main.py"), "print('hello')\n").unwrap();
    std::fs::write(
        root.path().join("commands.json"),
        br#"{"debug":{"demo":{"program":"/usr/bin/python3","arguments":["adapter.py"]}}}"#,
    )
    .unwrap();
    let mut config = Config {
        workspace: root.path().into(),
        tools: vec!["debugger".into()],
        ..Default::default()
    };
    config.project_trust = Default::default();
    (root, config)
}

#[tokio::test]
async fn the_debugger_needs_act_permission_and_a_reviewed_command() {
    let (root, config) = setup();
    assert!(config.validate().is_ok());
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let tool = Debugger::new(config.clone());
    assert!(!tool.read_only());
    let arguments = json!({"configuration":"commands.json","adapter":"demo","requests":[{"command":"threads"}]});
    // ASK mode denies a tool that can start a target process.
    assert!(
        ToolPolicy::new(Mode::Ask, ["debugger"])
            .authorize("debugger", tool.read_only(), &CancellationToken::new())
            .is_err()
    );
    // ACT with the tool enabled is authorized, but the reviewed command is still required.
    let policy = ToolPolicy::new(Mode::Act, ["debugger"]);
    assert!(
        policy
            .authorize("debugger", tool.read_only(), &CancellationToken::new())
            .is_ok()
    );
    let error = tool
        .execute(arguments.clone(), &*environment, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("trust") || error.to_string().contains("commands"));
    // A command that is not in the reviewed file is refused.
    let unknown = json!({"configuration":"commands.json","adapter":"missing","requests":[{"command":"threads"}]});
    assert!(
        tool.execute(unknown, &*environment, CancellationToken::new())
            .await
            .is_err()
    );
    // Unreviewed debug commands never reach the adapter.
    let hostile = json!({"configuration":"commands.json","adapter":"demo","requests":[{"command":"runInTerminal"}]});
    let error = tool
        .execute(hostile, &*environment, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not allowed"), "{error}");
}

#[tokio::test]
async fn an_approved_adapter_runs_a_bounded_scripted_session() {
    use sha2::{Digest, Sha256};
    use spore_harness::project_trust::Approval;
    let (root, mut config) = setup();
    let bytes = std::fs::read(root.path().join("commands.json")).unwrap();
    config.project_trust.push(Approval {
        project_root: root.path().canonicalize().unwrap(),
        configuration: "commands.json".into(),
        sha256: format!("{:x}", Sha256::digest(&bytes)),
    });
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let tool = Debugger::new(config);
    let output = tool
        .execute(
            json!({"configuration":"commands.json","adapter":"demo","requests":[
                {"command":"initialize","arguments":{}},
                {"command":"threads"},
                {"command":"evaluate","arguments":{"expression":"1+1"}}
            ]}),
            &*environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(result["responses"].as_array().unwrap().len(), 3);
    assert_eq!(result["responses"][1]["body"]["threads"][0]["name"], "main");
    assert_eq!(result["responses"][2]["body"]["result"], "1");
    // A cancelled exchange stops before the adapter answers.
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        tool.execute(
            json!({"configuration":"commands.json","adapter":"demo","requests":[{"command":"threads"}]}),
            &*environment,
            cancel
        )
        .await
        .is_err()
    );
}
