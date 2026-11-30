use serde_json::json;
use spore_policy::*;
use spore_tools::builtins;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn read_write_and_exact_edit_use_the_execution_environment() {
    let root = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let tools = builtins();
    assert_eq!(tools.len(), 6);
    let find = |name: &str| {
        tools
            .iter()
            .find(|tool| tool.definition().name == name)
            .unwrap()
    };
    find("write")
        .execute(
            json!({"path":"file","content":"one\r\ntwo\r\n"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    find("read")
        .execute(
            json!({"path":"file"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    find("edit")
        .execute(
            json!({"path":"file","old_text":"two","new_text":"three"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(root.path().join("file")).unwrap(),
        b"one\r\nthree\r\n"
    );
    let output = find("read")
        .execute(
            json!({"path":"file"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.contains("three"));
    assert!(
        find("read")
            .execute(
                json!({"path":"file","operation":"shell"}),
                env.as_ref(),
                CancellationToken::new()
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn edits_auto_read_when_needed_and_still_reject_stale_ranges() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    std::fs::write(&path, "α first\r\nβ second\r\nthird\r\n").unwrap();
    let env = select_backend("none")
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
    let cancel = CancellationToken::new();

    // No prior read: the internal read obtains a fresh receipt.
    edit.execute(
        json!({"path":"file","old_text":"first","new_text":"changed"}),
        env.as_ref(),
        cancel.clone(),
    )
    .await
    .unwrap();
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("α changed\r\n")
    );

    // A stale partial receipt still rejects an edit outside its range.
    let output = read
        .execute(
            json!({"path":"file","offset":1,"limit":1}),
            env.as_ref(),
            cancel.clone(),
        )
        .await
        .unwrap();
    assert!(output.contains("Read-Range: 1-1"));
    assert!(
        edit.execute(
            json!({"path":"file","old_text":"third","new_text":"THIRD"}),
            env.as_ref(),
            cancel.clone()
        )
        .await
        .is_err()
    );

    // A file changed after the read still fails the version check.
    read.execute(json!({"path":"file"}), env.as_ref(), cancel.clone())
        .await
        .unwrap();
    std::fs::write(&path, "external change\nα first\r\nβ second\r\nthird\r\n").unwrap();
    assert!(
        edit.execute(
            json!({"path":"file","old_text":"first","new_text":"changed"}),
            env.as_ref(),
            cancel.clone()
        )
        .await
        .is_err()
    );
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .starts_with("external change")
    );

    // A fresh read then succeeds.
    read.execute(json!({"path":"file"}), env.as_ref(), cancel.clone())
        .await
        .unwrap();
    edit.execute(
        json!({"path":"file","old_text":"β second\r\n","new_text":"β replaced\r\n"}),
        env.as_ref(),
        cancel.clone(),
    )
    .await
    .unwrap();
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("β replaced\r\n")
    );

    // A successful edit consumes the receipt; the next edit auto-reads.
    edit.execute(
        json!({"path":"file","old_text":"third","new_text":"THIRD"}),
        env.as_ref(),
        cancel.clone(),
    )
    .await
    .unwrap();
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("THIRD\r\n")
    );

    // reset_session also falls back to a fresh internal read.
    edit.reset_session();
    edit.execute(
        json!({"path":"file","old_text":"external change","new_text":"external changed"}),
        env.as_ref(),
        cancel,
    )
    .await
    .unwrap();
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .starts_with("external changed")
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn ambiguous_edits_do_not_change_files() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("file"), "same same").unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let tools = builtins();
    tools
        .iter()
        .find(|tool| tool.definition().name == "read")
        .unwrap()
        .execute(
            json!({"path":"file"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let edit = tools
        .iter()
        .find(|tool| tool.definition().name == "edit")
        .unwrap();
    assert!(
        edit.execute(
            json!({"path":"file","old_text":"same","new_text":"bad"}),
            env.as_ref(),
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("file")).unwrap(),
        "same same"
    );
}
