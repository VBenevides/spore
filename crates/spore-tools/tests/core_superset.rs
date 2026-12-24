//! Regular's common core accepts slim calls without losing native extensions.
use serde_json::{Value, json};
use spore_agent::{
    Tool,
    native::{Composition, Source},
};
use spore_policy::{
    ExecutionEnvironment, ExecutionOutput, ExecutionProfile, Operation, fake::FakeEnvironment,
    select_backend,
};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn tools(source: Source) -> Vec<Arc<dyn Tool>> {
    if source == Source::Spore {
        return spore_tools::builtins();
    }
    let composition = Composition {
        preset: source,
        ..Default::default()
    };
    spore_tools::native::compose(
        &composition,
        &spore_agent::native::pi::assets("/workspace", &[]),
    )
    .unwrap()
}
async fn call(
    tools: &[Arc<dyn Tool>],
    env: &dyn ExecutionEnvironment,
    name: &str,
    args: Value,
) -> Result<String, spore_policy::ExecutionError> {
    tools
        .iter()
        .find(|tool| tool.definition().name == name)
        .unwrap()
        .execute(args, env, CancellationToken::new())
        .await
}
async fn environment(root: &std::path::Path) -> Arc<dyn ExecutionEnvironment> {
    select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.into(),
            ..Default::default()
        })
        .await
        .unwrap()
}
#[test]
fn regular_advertises_the_slim_core_and_native_extensions() {
    let regular = tools(Source::Spore);
    for slim in tools(Source::Pi) {
        let slim = slim.definition();
        let native = regular
            .iter()
            .find(|tool| tool.definition().name == slim.name)
            .unwrap()
            .definition();
        for field in slim.parameters["properties"].as_object().unwrap().keys() {
            assert!(
                native.parameters["properties"].get(field).is_some(),
                "{} lacks {field}",
                slim.name
            );
        }
        if slim.name == "edit" {
            for field in ["oldText", "newText"] {
                assert!(
                    native.parameters["properties"]["edits"]["items"]["properties"]
                        .get(field)
                        .is_some()
                );
                assert!(native.parameters["properties"]["files"]["items"]["properties"]["edits"]["items"]["properties"].get(field).is_some());
            }
        }
    }
    let bash = regular
        .iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap()
        .definition();
    for field in ["timeout", "timeout_ms", "reduce_output"] {
        assert!(bash.parameters["properties"].get(field).is_some());
    }
    for name in ["search", "ast_search"] {
        assert!(regular.iter().any(|tool| tool.definition().name == name));
    }
}
#[tokio::test]
async fn the_same_core_workflow_runs_with_either_preset() {
    for source in [Source::Spore, Source::Pi] {
        let root = tempfile::tempdir().unwrap();
        let env = environment(root.path()).await;
        let tools = tools(source);
        // The file exists before the session. A write would grant its own range.
        std::fs::write(root.path().join("file"), "one\ntwo\n").unwrap();
        call(
            &tools,
            env.as_ref(),
            "write",
            json!({"path":"other","content":"x\n"}),
        )
        .await
        .unwrap();
        call(
            &tools,
            env.as_ref(),
            "read",
            json!({"path":"file","offset":1,"limit":1}),
        )
        .await
        .unwrap();
        assert!(
            call(
                &tools,
                env.as_ref(),
                "edit",
                json!({"path":"file","edits":[{"oldText":"two","newText":"hidden"}]})
            )
            .await
            .is_err()
        );
        call(
            &tools,
            env.as_ref(),
            "edit",
            json!({"path":"file","edits":[{"oldText":"one","newText":"ONE"}]}),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.path().join("file")).unwrap(),
            "ONE\ntwo\n"
        );
        let output = call(
            &tools,
            env.as_ref(),
            "bash",
            json!({"command":"printf hello","timeout":2}),
        )
        .await
        .unwrap();
        assert!(output.contains("hello"));
        env.shutdown().await.unwrap();
    }
}
#[tokio::test]
async fn regular_keeps_multi_file_edits_legacy_calls_and_subsecond_timeouts() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a"), "one\n").unwrap();
    std::fs::write(root.path().join("b"), "two\n").unwrap();
    let env = environment(root.path()).await;
    let tools = tools(Source::Spore);
    for path in ["a", "b"] {
        call(&tools, env.as_ref(), "read", json!({"path":path}))
            .await
            .unwrap();
    }
    call(
        &tools,
        env.as_ref(),
        "edit",
        json!({"files":[
            {"path":"a","edits":[{"oldText":"one","newText":"ONE"}]},
            {"path":"b","old_text":"two","new_text":"TWO"}
        ]}),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("a")).unwrap(),
        "ONE\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("b")).unwrap(),
        "TWO\n"
    );
    // Regular's displayed previews still authorize follow-up edits.
    call(
        &tools,
        env.as_ref(),
        "edit",
        json!({"path":"a","edits":[{"old_text":"ONE","new_text":"done"}]}),
    )
    .await
    .unwrap();
    env.shutdown().await.unwrap();
    let fake = FakeEnvironment::with_outputs(vec![ExecutionOutput {
        stdout: "ok".into(),
        stderr: String::new(),
        exit_code: 0,
        truncated: false,
    }]);
    call(
        &tools,
        &fake,
        "bash",
        json!({"command":"printf ok","timeout_ms":1}),
    )
    .await
    .unwrap();
    assert!(matches!(
        fake.operations().last(),
        Some(Operation::Shell { timeout_ms: 1, .. })
    ));
}
#[tokio::test]
async fn regular_default_and_large_reads_share_slims_cap_without_hidden_receipts() {
    for source in [Source::Spore, Source::Pi] {
        for limit in [None, Some(10_000)] {
            let root = tempfile::tempdir().unwrap();
            let text = (1..=2200).map(|n| format!("row {n}\n")).collect::<String>();
            std::fs::write(root.path().join("file"), text).unwrap();
            let env = environment(root.path()).await;
            let tools = tools(source);
            let mut args = json!({"path":"file"});
            if let Some(limit) = limit {
                args["limit"] = json!(limit);
            }
            let shown = call(&tools, env.as_ref(), "read", args).await.unwrap();
            assert!(
                shown.contains("row 2000"),
                "{source:?}: default must reach the common cap"
            );
            assert!(!shown.contains("row 2001"));
            assert!(
                call(
                    &tools,
                    env.as_ref(),
                    "edit",
                    json!({"path":"file","edits":[{"oldText":"row 2100","newText":"hidden"}]})
                )
                .await
                .is_err()
            );
            env.shutdown().await.unwrap();
        }
    }
}
#[tokio::test]
async fn aliases_and_unknown_fields_cannot_hide_or_change_arguments() {
    for source in [Source::Spore, Source::Pi] {
        let tools = tools(source);
        for (name, args) in [
            (
                "bash",
                json!({"command":"true","timeout":1,"timeout_ms":1000}),
            ),
            ("bash", json!({"command":"true","timeout":0})),
            ("bash", json!({"command":"true","timeout":1.5})),
            ("bash", json!({"command":"true","timeout":u64::MAX})),
            ("bash", json!({"command":"true","timeout":1,"extra":true})),
            (
                "edit",
                json!({"path":"file","edits":[{"oldText":"one","old_text":"other","newText":"x"}]}),
            ),
            (
                "edit",
                json!({"path":"file","edits":[{"oldText":"one","newText":"x","new_text":"other"}]}),
            ),
            (
                "edit",
                json!({"path":"file","edits":[{"oldText":"one","newText":"x","extra":true}]}),
            ),
            (
                "edit",
                json!({"path":"file","old_text":"one","new_text":"x","edits":[{"oldText":"one","newText":"x"}]}),
            ),
            ("read", json!({"path":"file","extra":true})),
            ("read", json!({"path":"file","offset":0})),
            ("read", json!({"path":"file","limit":0})),
            ("read", json!({"path":"file","offset":1.5})),
            ("read", json!({"path":"file","limit":false})),
            ("read", json!({"path":"file","limit":null})),
            ("read", json!({"path":"file","offset":-1})),
        ] {
            let env = FakeEnvironment::default();
            assert!(
                call(&tools, &env, name, args.clone()).await.is_err(),
                "{source:?}/{name}: {args}"
            );
            assert!(
                env.operations().is_empty(),
                "{source:?}/{name}: invalid arguments reached execution: {args}"
            );
        }
    }
}
#[test]
fn slim_core_overrides_do_not_remove_regular_extensions() {
    for schemas in [Source::Spore, Source::Pi] {
        for output in [Source::Spore, Source::Pi] {
            let c = Composition {
                tool_schemas: Some(schemas),
                tool_output: Some(output),
                ..Default::default()
            };
            let metadata = spore_agent::native::pi::assets(
                "/workspace",
                &[
                    "read".into(),
                    "search".into(),
                    "jobs".into(),
                    "discover_tools".into(),
                ],
            );
            let tools = spore_tools::native::compose(&c, &metadata)
                .expect("core overrides must coexist with extension tools");
            assert!(tools.iter().any(|tool| tool.definition().name == "search"));
            let read = tools
                .iter()
                .find(|tool| tool.definition().name == "read")
                .unwrap();
            assert!(read.read_only());
            if output == Source::Spore {
                assert!(
                    read.parallel_safe(),
                    "schema overrides must retain native parallel reads"
                );
            }
        }
    }
}

#[tokio::test]
async fn invalid_edit_aliases_do_not_consume_or_overwrite_valid_read_ranges() {
    for source in [Source::Spore, Source::Pi] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("file"), "one\ntwo\n").unwrap();
        let env = environment(root.path()).await;
        let tools = tools(source);
        call(
            &tools,
            env.as_ref(),
            "read",
            json!({"path":"file","limit":1}),
        )
        .await
        .unwrap();
        for args in [
            json!({"path":"file","edits":[{"oldText":"one","old_text":"two","newText":"wrong"}]}),
            json!({"path":"file","edits":[{"oldText":"one","newText":"wrong","new_text":"different"}]}),
            json!({"path":"file","edits":[{"oldText":"one","newText":"wrong","extra":true}]}),
            json!({"path":"file","edits":[{"oldText":"one","newText":"wrong"}],"old_text":"one","new_text":"different"}),
        ] {
            assert!(call(&tools, env.as_ref(), "edit", args).await.is_err());
            assert_eq!(
                std::fs::read_to_string(root.path().join("file")).unwrap(),
                "one\ntwo\n"
            );
        }
        call(
            &tools,
            env.as_ref(),
            "edit",
            json!({"path":"file","edits":[{"oldText":"one","newText":"ONE"}]}),
        )
        .await
        .unwrap();
        call(&tools, env.as_ref(), "read", json!({"path":"file"}))
            .await
            .unwrap();
        std::fs::write(root.path().join("file"), "changed\ntwo\n").unwrap();
        assert!(
            call(
                &tools,
                env.as_ref(),
                "edit",
                json!({"path":"file","edits":[{"oldText":"changed","newText":"stale"}]})
            )
            .await
            .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("file")).unwrap(),
            "changed\ntwo\n"
        );
        env.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn common_empty_file_fill_and_second_units_preserve_host_guards() {
    for source in [Source::Spore, Source::Pi] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("file"), "").unwrap();
        let env = environment(root.path()).await;
        let tools = tools(source);
        call(&tools, env.as_ref(), "read", json!({"path":"file"}))
            .await
            .unwrap();
        call(
            &tools,
            env.as_ref(),
            "edit",
            json!({"path":"file","edits":[{"oldText":"","newText":"filled\n"}]}),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.path().join("file")).unwrap(),
            "filled\n"
        );
        call(&tools, env.as_ref(), "read", json!({"path":"file"}))
            .await
            .unwrap();
        assert!(
            call(
                &tools,
                env.as_ref(),
                "edit",
                json!({"path":"file","edits":[{"oldText":"","newText":"not empty"}]})
            )
            .await
            .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("file")).unwrap(),
            "filled\n"
        );
        env.shutdown().await.unwrap();
        let fake = FakeEnvironment::with_outputs(vec![ExecutionOutput {
            stdout: "ok".into(),
            stderr: String::new(),
            exit_code: 0,
            truncated: false,
        }]);
        call(
            &tools,
            &fake,
            "bash",
            json!({"command":"printf ok","timeout":2}),
        )
        .await
        .unwrap();
        assert!(matches!(
            fake.operations().last(),
            Some(Operation::Shell {
                timeout_ms: 2000,
                ..
            })
        ));
    }
}
