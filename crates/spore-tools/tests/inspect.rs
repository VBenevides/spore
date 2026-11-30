use serde_json::{Value, json};
use spore_policy::{
    ExecutionError, ExecutionOutput, Operation, fake::FakeEnvironment, inspection::Inspection,
};
use spore_tools::{builtins, inspect};
use tokio_util::sync::CancellationToken;

fn ok(stdout: &str) -> ExecutionOutput {
    ExecutionOutput {
        stdout: stdout.into(),
        stderr: String::new(),
        exit_code: 0,
        truncated: false,
    }
}

#[test]
fn inspect_exposes_only_fixed_read_only_operations() {
    let tool = inspect();
    assert!(tool.read_only());
    assert!(tool.parallel_safe());
    let definition = tool.definition();
    assert_eq!(definition.name, "inspect");
    assert!(definition.description.contains("No shell"));
    assert!(definition.description.contains("file writes"));
    assert!(
        definition
            .description
            .contains("arbitrary command execution")
    );
    assert!(definition.description.contains("list_dir"));
    assert!(definition.description.contains("/etc"));
    assert!(tool.prompt_snippet().is_some());
    assert_eq!(
        definition.parameters["required"],
        json!(["operation"]),
        "operation is the only required argument"
    );
    let operations = definition.parameters["properties"]["operation"]["enum"]
        .as_array()
        .expect("operation enum");
    assert_eq!(
        operations,
        &[
            json!("uname"),
            json!("whoami"),
            json!("id"),
            json!("os_release"),
            json!("disk_usage"),
            json!("memory"),
            json!("uptime"),
            json!("processes"),
            json!("list_dir"),
            json!("systemctl_status"),
        ]
    );
    assert!(
        builtins()
            .iter()
            .all(|tool| tool.definition().name != "inspect"),
        "inspect must only be exposed through inspect(), never builtins()"
    );
}

#[tokio::test]
async fn every_operation_lowers_to_the_fixed_inspection_variant() {
    let cases: Vec<(&str, Value, Inspection)> = vec![
        ("uname", json!({"operation":"uname"}), Inspection::Uname),
        ("whoami", json!({"operation":"whoami"}), Inspection::WhoAmI),
        ("id", json!({"operation":"id"}), Inspection::Id),
        (
            "os_release",
            json!({"operation":"os_release"}),
            Inspection::OsRelease,
        ),
        (
            "disk_usage",
            json!({"operation":"disk_usage"}),
            Inspection::DiskUsage,
        ),
        ("memory", json!({"operation":"memory"}), Inspection::Memory),
        ("uptime", json!({"operation":"uptime"}), Inspection::Uptime),
        (
            "processes",
            json!({"operation":"processes"}),
            Inspection::Processes,
        ),
        (
            "list_dir",
            json!({"operation":"list_dir","path":"/etc"}),
            Inspection::ListDir {
                path: "/etc".into(),
            },
        ),
        (
            "systemctl_status",
            json!({"operation":"systemctl_status","unit":"nginx.service"}),
            Inspection::SystemctlStatus {
                unit: "nginx.service".into(),
            },
        ),
    ];
    let environment =
        FakeEnvironment::with_outputs((0..cases.len()).map(|_| ok("host output\n")).collect());
    let tool = inspect();
    for (name, arguments, expected) in &cases {
        let output = tool
            .execute(arguments.clone(), &environment, CancellationToken::new())
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(
            output.starts_with(&format!("operation: {name}\n")),
            "{name}: {output}"
        );
        assert!(output.contains("host output"), "{name}: {output}");
        let operations = environment.operations();
        match operations.last().expect("recorded operation") {
            Operation::Inspect {
                command,
                timeout_ms,
            } => {
                assert_eq!(command, expected, "{name}");
                assert_eq!(*timeout_ms, 10_000, "{name}");
            }
            other => panic!("{name}: unexpected operation {other:?}"),
        }
    }
    assert_eq!(environment.operations().len(), cases.len());
    environment.assert_finished().unwrap();
}

#[tokio::test]
async fn invalid_arguments_are_denied_with_the_expected_field() {
    let tool = inspect();
    let environment = FakeEnvironment::with_outputs(vec![]);
    let cases = [
        (json!({}), "operation"),
        (json!({"operation":"shell"}), "operation"),
        (json!({"operation":42}), "operation"),
        (json!({"operation":"uname","path":"/etc"}), "path"),
        (json!({"operation":"uname","unit":"nginx.service"}), "unit"),
        (json!({"operation":"list_dir"}), "path"),
        (json!({"operation":"list_dir","path":"/home/user"}), "path"),
        (json!({"operation":"list_dir","path":"/root"}), "path"),
        (json!({"operation":"list_dir","path":"../etc"}), "path"),
        (json!({"operation":"list_dir","path":"etc"}), "path"),
        (
            json!({"operation":"list_dir","path":"/etc/../home"}),
            "path",
        ),
        (
            json!({"operation":"list_dir","path":"/etc","unit":"nginx.service"}),
            "unit",
        ),
        (json!({"operation":"systemctl_status"}), "unit"),
        (
            json!({"operation":"systemctl_status","unit":"nginx.service;id"}),
            "unit",
        ),
        (
            json!({"operation":"systemctl_status","unit":"/bin/sh"}),
            "unit",
        ),
        (
            json!({"operation":"systemctl_status","unit":"nginx.service","path":"/etc"}),
            "path",
        ),
        (json!({"operation":"uname","command":"id"}), "command"),
    ];
    for (arguments, field) in cases {
        let error = tool
            .execute(arguments.clone(), &environment, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            matches!(&error, ExecutionError::Denied(_)),
            "{arguments}: {error}"
        );
        let message = error.to_string();
        assert!(
            message.contains(field),
            "{arguments}: expected {field:?} in {message}"
        );
    }
    assert!(environment.operations().is_empty());
}

#[tokio::test]
async fn invalid_paths_and_units_explain_the_rejection() {
    let tool = inspect();
    let environment = FakeEnvironment::with_outputs(vec![]);
    let path = tool
        .execute(
            json!({"operation":"list_dir","path":"/home/user"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(path.contains("\"path\""), "{path}");
    assert!(path.contains("/etc"), "{path}");
    assert!(path.contains("/srv"), "{path}");
    let parent = tool
        .execute(
            json!({"operation":"list_dir","path":"/etc/../home"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(parent.contains(".."), "{parent}");
    let unit = tool
        .execute(
            json!({"operation":"systemctl_status","unit":"nginx.service;id"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(unit.contains("\"unit\""), "{unit}");
    assert!(unit.contains("ASCII"), "{unit}");
    assert!(environment.operations().is_empty());
}

#[tokio::test]
async fn list_dir_and_systemctl_status_accept_valid_names() {
    let environment = FakeEnvironment::with_outputs(vec![ok("etc\n"), ok("inactive\n")]);
    let tool = inspect();
    tool.execute(
        json!({"operation":"list_dir","path":"/etc"}),
        &environment,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    tool.execute(
        json!({"operation":"systemctl_status","unit":"nginx.service"}),
        &environment,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let operations = environment.operations();
    match &operations[0] {
        Operation::Inspect {
            command: Inspection::ListDir { path },
            timeout_ms,
        } => {
            assert_eq!(path, "/etc");
            assert_eq!(*timeout_ms, 10_000);
        }
        other => panic!("unexpected operation {other:?}"),
    }
    match &operations[1] {
        Operation::Inspect {
            command: Inspection::SystemctlStatus { unit },
            timeout_ms,
        } => {
            assert_eq!(unit, "nginx.service");
            assert_eq!(*timeout_ms, 10_000);
        }
        other => panic!("unexpected operation {other:?}"),
    }
    environment.assert_finished().unwrap();
}

#[tokio::test]
async fn nonzero_exit_returns_failed_with_bounded_output() {
    let tool = inspect();
    let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
        stdout: "x".repeat(100_000),
        stderr: "permission denied\n".into(),
        exit_code: 1,
        truncated: false,
    }]);
    let error = tool
        .execute(
            json!({"operation":"processes"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let message = match error {
        ExecutionError::Failed(message) => message,
        other => panic!("unexpected error: {other}"),
    };
    assert!(message.starts_with("operation: processes\n"), "{message}");
    assert!(message.contains("stderr:\n"), "{message}");
    assert!(message.contains("permission denied"), "{message}");
    assert!(message.contains("truncated: true"), "{message}");
    assert!(
        message.len() < 70_000,
        "output not bounded: {}",
        message.len()
    );
}
