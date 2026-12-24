//! Slim records a receipt for text the model just wrote, and nothing more.
use serde_json::{Value, json};
use spore_agent::{
    Tool,
    native::{Composition, Source},
};
use spore_policy::{ExecutionEnvironment, ExecutionProfile, select_backend};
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
fn edit(old: &str, new: &str) -> Value {
    json!({"path":"file","edits":[{"oldText":old,"newText":new}]})
}
fn read(root: &std::path::Path) -> String {
    std::fs::read_to_string(root.join("file")).unwrap()
}

#[tokio::test]
async fn an_edit_may_follow_a_write_without_a_read() {
    let root = tempfile::tempdir().unwrap();
    let env = environment(root.path()).await;
    let tools = tools(Source::Pi);
    call(
        &tools,
        env.as_ref(),
        "write",
        json!({"path":"file","content":"one\ntwo\nthree\n"}),
    )
    .await
    .unwrap();
    call(&tools, env.as_ref(), "edit", edit("two", "TWO"))
        .await
        .unwrap();
    assert_eq!(read(root.path()), "one\nTWO\nthree\n");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_shell_change_after_the_write_makes_the_receipt_stale() {
    let root = tempfile::tempdir().unwrap();
    let env = environment(root.path()).await;
    let tools = tools(Source::Pi);
    call(
        &tools,
        env.as_ref(),
        "write",
        json!({"path":"file","content":"one\ntwo\n"}),
    )
    .await
    .unwrap();
    call(
        &tools,
        env.as_ref(),
        "bash",
        json!({"command":"printf 'one\\nchanged\\n' > file"}),
    )
    .await
    .unwrap();
    let error = call(&tools, env.as_ref(), "edit", edit("changed", "unsafe"))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("version changed"), "{error}");
    assert_eq!(read(root.path()), "one\nchanged\n");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_external_change_after_the_write_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let env = environment(root.path()).await;
    let tools = tools(Source::Pi);
    call(
        &tools,
        env.as_ref(),
        "write",
        json!({"path":"file","content":"one\ntwo\n"}),
    )
    .await
    .unwrap();
    std::fs::write(root.path().join("file"), "one\ntwo\nextra\n").unwrap();
    assert!(
        call(&tools, env.as_ref(), "edit", edit("two", "TWO"))
            .await
            .is_err()
    );
    assert_eq!(read(root.path()), "one\ntwo\nextra\n");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_edit_does_not_grant_the_next_edit() {
    let root = tempfile::tempdir().unwrap();
    let env = environment(root.path()).await;
    let tools = tools(Source::Pi);
    call(
        &tools,
        env.as_ref(),
        "write",
        json!({"path":"file","content":"one\ntwo\nthree\n"}),
    )
    .await
    .unwrap();
    call(&tools, env.as_ref(), "edit", edit("one", "ONE"))
        .await
        .unwrap();
    let error = call(&tools, env.as_ref(), "edit", edit("two", "TWO"))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("read receipt missing"), "{error}");
    assert_eq!(read(root.path()), "ONE\ntwo\nthree\n");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_second_write_replaces_the_receipt() {
    let root = tempfile::tempdir().unwrap();
    let env = environment(root.path()).await;
    let tools = tools(Source::Pi);
    for content in ["one\n", "alpha\nbeta\n"] {
        call(
            &tools,
            env.as_ref(),
            "write",
            json!({"path":"file","content":content}),
        )
        .await
        .unwrap();
    }
    call(&tools, env.as_ref(), "edit", edit("beta", "BETA"))
        .await
        .unwrap();
    assert_eq!(read(root.path()), "alpha\nBETA\n");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_empty_write_allows_the_empty_file_fill() {
    let root = tempfile::tempdir().unwrap();
    let env = environment(root.path()).await;
    let tools = tools(Source::Pi);
    call(
        &tools,
        env.as_ref(),
        "write",
        json!({"path":"file","content":""}),
    )
    .await
    .unwrap();
    call(&tools, env.as_ref(), "edit", edit("", "filled\n"))
        .await
        .unwrap();
    assert_eq!(read(root.path()), "filled\n");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn writes_larger_than_one_read_still_need_a_real_read() {
    let root = tempfile::tempdir().unwrap();
    let env = environment(root.path()).await;
    let tools = tools(Source::Pi);
    let many_lines: String = (1..=2001).map(|n| format!("line {n}\n")).collect();
    let long_text = format!("{}\nend\n", "x".repeat(60 * 1024));
    for content in [many_lines, long_text] {
        call(
            &tools,
            env.as_ref(),
            "write",
            json!({"path":"file","content":content}),
        )
        .await
        .unwrap();
        let error = call(&tools, env.as_ref(), "edit", edit("end", "END"))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("read receipt missing"), "{error}");
        assert_eq!(read(root.path()), content);
    }
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_failed_write_leaves_no_receipt() {
    let root = tempfile::tempdir().unwrap();
    let env = environment(root.path()).await;
    let tools = tools(Source::Pi);
    std::fs::write(root.path().join("file"), "one\n").unwrap();
    assert!(
        call(
            &tools,
            env.as_ref(),
            "write",
            json!({"path":"missing-dir/file","content":"x\n"})
        )
        .await
        .is_err()
    );
    let error = call(&tools, env.as_ref(), "edit", edit("one", "ONE"))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("read receipt missing"), "{error}");
    assert_eq!(read(root.path()), "one\n");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_unread_existing_file_still_needs_a_read_in_slim_but_not_regular() {
    for source in [Source::Pi, Source::Spore] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("file"), "one\n").unwrap();
        let env = environment(root.path()).await;
        let tools = tools(source);
        let args = if source == Source::Pi {
            edit("one", "ONE")
        } else {
            json!({"path":"file","old_text":"one","new_text":"ONE"})
        };
        let result = call(&tools, env.as_ref(), "edit", args).await;
        assert_eq!(result.is_ok(), source == Source::Spore, "{source:?}");
        env.shutdown().await.unwrap();
    }
}
