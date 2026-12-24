//! Direct Rust Pi tools, with no provider calls, Node, or SDK dependencies.
use serde_json::{Value, json};
use spore_agent::{
    Tool,
    native::{Composition, Source},
};
use spore_policy::{ExecutionEnvironment, ExecutionProfile, select_backend};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
fn composition(tools: Source, schemas: Source, output: Source) -> Composition {
    Composition {
        tools: Some(tools),
        tool_schemas: Some(schemas),
        tool_output: Some(output),
        ..Default::default()
    }
}
async fn setup(
    root: &std::path::Path,
    c: &Composition,
) -> (Arc<dyn ExecutionEnvironment>, Vec<Arc<dyn Tool>>) {
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let metadata = c
        .runtime()
        .unwrap()
        .call(
            json!({"action":"describe","cwd":root}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    (env, spore_tools::native::compose(c, &metadata).unwrap())
}
async fn call(
    tools: &[Arc<dyn Tool>],
    env: &dyn ExecutionEnvironment,
    name: &str,
    args: Value,
) -> Result<String, spore_policy::ExecutionError> {
    tools
        .iter()
        .find(|t| t.definition().name == name)
        .unwrap()
        .execute(args, env, CancellationToken::new())
        .await
}
fn edit_args(schema: Source, old: &str, new: &str) -> Value {
    if schema == Source::Pi {
        json!({"path":"file","edits":[{"oldText":old,"newText":new}]})
    } else {
        json!({"path":"file","old_text":old,"new_text":new})
    }
}
#[tokio::test]
async fn every_tool_schema_output_combination_preserves_read_ranges_and_failure_status() {
    for implementation in [Source::Spore, Source::Pi] {
        for schema in [Source::Spore, Source::Pi] {
            for output in [Source::Spore, Source::Pi] {
                let root = tempfile::tempdir().unwrap();
                let path = root.path().join("file");
                std::fs::write(&path, "one\ntwo\n").unwrap();
                let composition = composition(implementation, schema, output);
                let (env, tools) = setup(root.path(), &composition).await;
                let read = call(
                    &tools,
                    env.as_ref(),
                    "read",
                    json!({"path":"file","offset":1,"limit":1}),
                )
                .await
                .unwrap();
                assert!(
                    read.contains("one"),
                    "{implementation:?}/{schema:?}/{output:?}: {read}"
                );
                assert!(!read.contains("two"));
                assert!(
                    call(
                        &tools,
                        env.as_ref(),
                        "edit",
                        edit_args(schema, "two", "hidden")
                    )
                    .await
                    .is_err()
                );
                assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");
                call(
                    &tools,
                    env.as_ref(),
                    "edit",
                    edit_args(schema, "one", "ONE"),
                )
                .await
                .unwrap();
                assert_eq!(std::fs::read_to_string(&path).unwrap(), "ONE\ntwo\n");
                let error = call(
                    &tools,
                    env.as_ref(),
                    "bash",
                    json!({"command":"printf diagnostic >&2; exit 7"}),
                )
                .await
                .unwrap_err();
                assert!(error.to_string().contains("7"), "{error}");
                assert!(error.to_string().contains("diagnostic"), "{error}");
                env.shutdown().await.unwrap();
            }
        }
    }
}
#[tokio::test]
async fn pi_reads_do_not_authorize_hidden_lines_stale_content_or_giant_partial_lines() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    let composition = composition(Source::Pi, Source::Pi, Source::Pi);
    let (env, tools) = setup(root.path(), &composition).await;
    assert!(
        call(&tools, env.as_ref(), "read", json!({"path":"missing"}))
            .await
            .is_err()
    );
    std::fs::write(&path, format!("{}\nlast\n", "x".repeat(60_000))).unwrap();
    let result = call(
        &tools,
        env.as_ref(),
        "read",
        json!({"path":"file","limit":1}),
    )
    .await
    .unwrap();
    assert!(
        result.contains("exceeds") || result.contains("truncated"),
        "{result}"
    );
    assert!(
        call(
            &tools,
            env.as_ref(),
            "edit",
            edit_args(Source::Pi, "x", "y")
        )
        .await
        .is_err()
    );
    std::fs::write(&path, "one\ntwo\n").unwrap();
    call(
        &tools,
        env.as_ref(),
        "read",
        json!({"path":"file","offset":2,"limit":1}),
    )
    .await
    .unwrap();
    std::fs::write(&path, "one\nchanged\n").unwrap();
    assert!(
        call(
            &tools,
            env.as_ref(),
            "edit",
            edit_args(Source::Pi, "changed", "unsafe")
        )
        .await
        .is_err()
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\nchanged\n");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn pi_read_validates_missing_and_falsy_fields_and_empty_file_receipts() {
    let root = tempfile::tempdir().unwrap();
    let composition = composition(Source::Pi, Source::Pi, Source::Pi);
    let (env, tools) = setup(root.path(), &composition).await;
    std::fs::write(root.path().join("file"), "").unwrap();
    for args in [
        Value::Null,
        json!(false),
        json!({}),
        json!({"path":null}),
        json!({"path":false}),
        json!({"path":0}),
        json!({"path":"file","unknown":true}),
    ] {
        assert!(
            call(&tools, env.as_ref(), "read", args.clone())
                .await
                .is_err(),
            "{args}"
        );
    }
    for field in ["offset", "limit"] {
        for value in [
            Value::Null,
            json!(false),
            json!(0),
            json!(-1),
            json!(1.5),
            json!("1"),
        ] {
            let mut args = json!({"path":"file"});
            args[field] = value;
            assert!(
                call(&tools, env.as_ref(), "read", args.clone())
                    .await
                    .is_err(),
                "{args}"
            );
        }
    }
    assert!(
        call(
            &tools,
            env.as_ref(),
            "edit",
            edit_args(Source::Pi, "", "unread")
        )
        .await
        .is_err(),
        "empty fills still require a verified empty-file receipt"
    );
    assert_eq!(
        call(&tools, env.as_ref(), "read", json!({"path":"file"}))
            .await
            .unwrap(),
        ""
    );
    call(
        &tools,
        env.as_ref(),
        "edit",
        edit_args(Source::Pi, "", "zero\nfalse\n"),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("file")).unwrap(),
        "zero\nfalse\n"
    );
    assert!(
        call(
            &tools,
            env.as_ref(),
            "edit",
            edit_args(Source::Pi, "zero", "hidden")
        )
        .await
        .is_err(),
        "a hidden post-edit preview must not grant a receipt"
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn pi_output_keeps_private_capture_reference() {
    let root = tempfile::tempdir().unwrap();
    let captures = tempfile::tempdir().unwrap();
    let composition = composition(Source::Pi, Source::Pi, Source::Pi);
    let env = select_backend("none")
        .unwrap()
        .create(spore_policy::ExecutionProfile {
            workspace: root.path().into(),
            scratch: Some(captures.path().into()),
            read_only_roots: vec![captures.path().into()],
            ..Default::default()
        })
        .await
        .unwrap();
    let metadata = composition
        .runtime()
        .unwrap()
        .call(
            json!({"action":"describe","cwd":root.path()}),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let tools = spore_tools::native::compose(&composition, &metadata).unwrap();
    let text = call(
        &tools,
        env.as_ref(),
        "bash",
        json!({"command":"printf captured-output"}),
    )
    .await
    .unwrap();
    assert!(text.contains("captured-output"), "{text}");
    assert!(text.contains("Private raw capture: "), "{text}");
    let reference = text
        .split("Private raw capture: ")
        .nth(1)
        .unwrap()
        .split(". Retained")
        .next()
        .unwrap();
    assert!(std::path::Path::new(reference).starts_with(captures.path()));
    let raw: Value = serde_json::from_slice(&std::fs::read(reference).unwrap()).unwrap();
    assert_eq!(raw["stdout"], "captured-output");
    assert_eq!(raw["stderr"], "");
    assert_eq!(raw["exit_code"], 0);
    assert_eq!(raw["truncated"], false);
    env.shutdown().await.unwrap();
}
