use serde_json::json;
use spore_policy::ExecutionProfile;
use spore_tools::builtins;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn reduced_output_is_readable_through_the_same_environment() {
    let workspace = tempfile::tempdir().unwrap();
    let captures = tempfile::tempdir().unwrap();
    // Exceed the reduction line limit without triggering stream truncation.
    let original = (0..420)
        .map(|i| {
            if i == 209 {
                "line-hidden-middle\n"
            } else {
                "line\n"
            }
        })
        .collect::<String>();
    std::fs::write(workspace.path().join("fixture.txt"), &original).unwrap();
    let env = spore_policy::select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: workspace.path().into(),
            scratch: Some(captures.path().into()),
            read_only_roots: vec![captures.path().into()],
            ..Default::default()
        })
        .await
        .unwrap();
    let tools = builtins();
    let shell = tools
        .iter()
        .find(|t| t.definition().name == "bash")
        .unwrap();
    let read = tools
        .iter()
        .find(|t| t.definition().name == "read")
        .unwrap();
    let text = shell
        .execute(
            json!({"command":"rg line fixture.txt"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!text.contains("line-hidden-middle"), "{text}");
    let reference = text
        .split("Private raw capture: ")
        .nth(1)
        .unwrap()
        .split(". Retained")
        .next()
        .unwrap();
    assert!(std::path::Path::new(reference).starts_with(captures.path()));
    let recovered = read
        .execute(
            json!({"path":reference}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(recovered.contains("line-hidden-middle"), "{recovered}");
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(reference).unwrap()).unwrap();
    assert_eq!(raw["stdout"], original);
    assert_eq!(raw["stderr"], "");
    assert_eq!(raw["exit_code"], 0);
    let write = tools
        .iter()
        .find(|t| t.definition().name == "write")
        .unwrap();
    assert!(
        write
            .execute(
                json!({"path":reference,"content":"overwrite"}),
                env.as_ref(),
                CancellationToken::new()
            )
            .await
            .is_err()
    );
}
