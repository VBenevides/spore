use spore_tools::builtins;

fn definition(name: &str) -> spore_models::ToolDefinition {
    builtins()
        .into_iter()
        .map(|tool| tool.definition())
        .find(|tool| tool.name == name)
        .unwrap()
}

/// Description text and schema size that every request pays for.
fn definition_bytes(name: &str) -> usize {
    let tool = definition(name);
    tool.description.len() + serde_json::to_string(&tool.parameters).unwrap().len()
}

#[test]
fn read_description_names_no_document_format_list() {
    let description = definition("read").description;
    for dropped in ["XLSX", "OCR", "64 MiB", "30-second", "10000 entries"] {
        assert!(
            !description.contains(dropped),
            "{dropped} belongs in errors"
        );
    }
    assert!(description.contains("PDF/DOCX/spreadsheets or directories"));
    assert!(description.contains("versioned edit receipts"));
    assert!(description.contains("offset/limit"));
}

#[test]
fn nested_files_entry_keeps_structure_without_repeated_descriptions() {
    let schema = definition("edit").parameters;
    let top =
        serde_json::to_string(&schema["properties"]["edits"]["items"]["properties"]["oldText"])
            .unwrap();
    assert!(
        top.contains("Exact unique text"),
        "top-level field keeps its text"
    );
    let entry = &schema["properties"]["files"]["items"];
    assert_eq!(entry["required"], serde_json::json!(["path"]));
    assert!(entry.get("additionalProperties").is_none());
    let text = serde_json::to_string(entry).unwrap();
    assert!(!text.contains("description"), "{text}");
    assert_eq!(
        entry["properties"]["edits"]["items"]["required"],
        serde_json::json!(["oldText", "newText"])
    );
    for field in ["path", "edits"] {
        assert!(
            entry["properties"].get(field).is_some(),
            "entry lacks {field}"
        );
    }
}

#[test]
fn builtin_tool_definitions_stay_within_the_trimmed_budget() {
    // Source bytes, not provider tokens. Keep all native fields and capabilities.
    for (name, limit) in [
        // files[] adds 16-entry schema fields to the legacy single-path read.
        ("read", 580),
        ("edit", 1_250),
        ("bash", 550),
        ("search", 720),
    ] {
        let bytes = definition_bytes(name);
        assert!(bytes <= limit, "{name} definition grew to {bytes} bytes");
    }
}

#[tokio::test]
async fn unknown_builtin_fields_are_rejected_by_host_validation() {
    use serde_json::json;
    use spore_policy::{ExecutionOutput, fake::FakeEnvironment};
    use tokio_util::sync::CancellationToken;
    for (name, arguments) in [
        ("read", json!({"path":"a","extra":true})),
        ("write", json!({"path":"a","content":"x","extra":true})),
        ("search", json!({"path":".","query":"x","extra":true})),
        ("bash", json!({"command":"true","extra":true})),
        (
            "edit",
            json!({"path":"a","old_text":"x","new_text":"y","extra":true}),
        ),
        (
            "edit",
            json!({"files":[{"path":"a","old_text":"x","new_text":"y","extra":true}]}),
        ),
        (
            "edit",
            json!({"path":"a","edits":[{"old_text":"x","new_text":"y","extra":true}]}),
        ),
    ] {
        let tool = builtins()
            .into_iter()
            .find(|tool| tool.definition().name == name)
            .unwrap();
        let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 0,
            truncated: false,
        }]);
        let error = tool
            .execute(arguments, &environment, CancellationToken::new())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("extra") || error.contains("unknown") || error.contains("unexpected"),
            "{name}: {error}"
        );
        assert!(
            environment.operations().is_empty(),
            "{name} reached execution"
        );
    }
}
