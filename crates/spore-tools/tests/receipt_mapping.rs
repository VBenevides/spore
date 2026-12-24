use async_trait::async_trait;
use serde_json::json;
use spore_policy::*;
use tokio_util::sync::CancellationToken;

async fn environment(root: &std::path::Path) -> std::sync::Arc<dyn ExecutionEnvironment> {
    select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.into(),
            ..Default::default()
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn changed_line_counts_preserve_distant_read_ranges_but_not_unread_gaps() {
    for (old, new) in [
        ("line 001\n", "inserted\nline 001\n"),
        ("line 001\n", ""),
        ("line 001\n", "joined"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let content = (1..=100)
            .map(|n| format!("line {n:03}\n"))
            .collect::<String>();
        std::fs::write(root.path().join("file"), content).unwrap();
        let env = environment(root.path()).await;
        let tools = spore_tools::builtins();
        let read = tools
            .iter()
            .find(|t| t.definition().name == "read")
            .unwrap();
        let edit = tools
            .iter()
            .find(|t| t.definition().name == "edit")
            .unwrap();
        for offset in [1, 90] {
            read.execute(
                json!({"path":"file","offset":offset,"limit":1}),
                env.as_ref(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        }
        edit.execute(
            json!({"path":"file","old_text":old,"new_text":new}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let error = edit
            .execute(
                json!({"path":"file","old_text":"line 050","new_text":"unread"}),
                env.as_ref(),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("outside"), "{error}");
        edit.execute(
            json!({"path":"file","old_text":"line 090","new_text":"NINETY"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        env.shutdown().await.unwrap();
    }
}

struct ExternalChange {
    inner: std::sync::Arc<dyn ExecutionEnvironment>,
    path: std::path::PathBuf,
}
#[async_trait]
impl ExecutionEnvironment for ExternalChange {
    fn isolation(&self) -> Isolation {
        self.inner.isolation()
    }
    async fn execute(
        &self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        let edit = matches!(operation, Operation::VerifiedEdit { .. });
        let output = self.inner.execute(operation, cancel).await?;
        if edit && output.exit_code == 0 {
            std::fs::write(&self.path, "ONE\ntwo\nexternal\n").unwrap();
        }
        Ok(output)
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        self.inner.shutdown().await
    }
}

#[tokio::test]
async fn post_commit_external_changes_never_receive_old_read_authorization() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
    let env = ExternalChange {
        inner: environment(root.path()).await,
        path,
    };
    let tools = spore_tools::builtins();
    let read = tools
        .iter()
        .find(|t| t.definition().name == "read")
        .unwrap();
    let edit = tools
        .iter()
        .find(|t| t.definition().name == "edit")
        .unwrap();
    read.execute(json!({"path":"file"}), &env, CancellationToken::new())
        .await
        .unwrap();
    edit.execute(
        json!({"path":"file","old_text":"one","new_text":"ONE"}),
        &env,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let error = edit
        .execute(
            json!({"path":"file","old_text":"two","new_text":"TWO"}),
            &env,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("file version changed"),
        "{error}"
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn multiple_length_changing_hunks_rebase_distant_and_eof_ranges() {
    let root = tempfile::tempdir().unwrap();
    let content = (1..=12)
        .map(|n| format!("line {n:02}\n"))
        .collect::<String>();
    std::fs::write(root.path().join("file"), &content).unwrap();
    let env = environment(root.path()).await;
    let tools = spore_tools::builtins();
    let read = tools
        .iter()
        .find(|t| t.definition().name == "read")
        .unwrap();
    let edit = tools
        .iter()
        .find(|t| t.definition().name == "edit")
        .unwrap();
    for (offset, limit) in [(1, 2), (8, 5)] {
        read.execute(
            json!({"path":"file","offset":offset,"limit":limit}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    }
    edit.execute(
        json!({"path":"file","edits":[
            {"old_text":"line 01","new_text":"line 01\ninserted"},
            {"old_text":"line 09\nline 10\nline 11\nline 12","new_text":"line 09\nline 12"}
        ]}),
        env.as_ref(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("file")).unwrap(),
        "line 01\ninserted\nline 02\nline 03\nline 04\nline 05\nline 06\nline 07\nline 08\nline 09\nline 12\n"
    );
    // A carried distant line and a fully displayed changed line both authorize
    // the follow-up. An unread gap does not.
    edit.execute(
        json!({"path":"file","old_text":"line 02","new_text":"LINE 02"}),
        env.as_ref(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    edit.execute(
        json!({"path":"file","old_text":"inserted","new_text":"INSERTED"}),
        env.as_ref(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let error = edit
        .execute(
            json!({"path":"file","old_text":"line 07","new_text":"LINE 07"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("outside"), "{error}");
    edit.execute(
        json!({"path":"file","old_text":"line 12","new_text":"LINE 12"}),
        env.as_ref(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("file")).unwrap(),
        "line 01\nINSERTED\nLINE 02\nline 03\nline 04\nline 05\nline 06\nline 07\nline 08\nline 09\nLINE 12\n"
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn omitted_changed_preview_does_not_authorize_hidden_lines() {
    let root = tempfile::tempdir().unwrap();
    let content = (1..=30)
        .map(|n| format!("line {n:02}\n"))
        .collect::<String>();
    std::fs::write(root.path().join("file"), &content).unwrap();
    let env = environment(root.path()).await;
    let tools = spore_tools::builtins();
    let read = tools
        .iter()
        .find(|t| t.definition().name == "read")
        .unwrap();
    let edit = tools
        .iter()
        .find(|t| t.definition().name == "edit")
        .unwrap();
    read.execute(
        json!({"path":"file"}),
        env.as_ref(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let hidden = format!(
        "{}HIDDEN_MARKER",
        (1..=400)
            .map(|n| format!("new line {n:03} {}\n", "x".repeat(80)))
            .collect::<String>()
    );
    edit.execute(
        json!({"path":"file","old_text":"line 02","new_text":hidden}),
        env.as_ref(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let error = edit
        .execute(
            json!({"path":"file","old_text":"HIDDEN_MARKER","new_text":"changed"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("outside"), "{error}");
    // The unchanged tail after the changed region was carried to the new version.
    edit.execute(
        json!({"path":"file","old_text":"line 29\n","new_text":"LINE 29\n"}),
        env.as_ref(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(
        std::fs::read_to_string(root.path().join("file"))
            .unwrap()
            .contains("LINE 29")
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn empty_file_fill_and_eof_edit_carry_the_new_version() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("file"), "").unwrap();
    let env = environment(root.path()).await;
    let tools = spore_tools::builtins();
    let read = tools
        .iter()
        .find(|t| t.definition().name == "read")
        .unwrap();
    let edit = tools
        .iter()
        .find(|t| t.definition().name == "edit")
        .unwrap();
    let read = read
        .execute(
            json!({"path":"file"}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(read.contains("Read-Range: 1-0"), "{read}");
    edit.execute(
        json!({"path":"file","old_text":"","new_text":"hello"}),
        env.as_ref(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    edit.execute(
        json!({"path":"file","old_text":"hello","new_text":"hello\nworld"}),
        env.as_ref(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("file")).unwrap(),
        "hello\nworld"
    );
    env.shutdown().await.unwrap();
}

struct CancelNextEdit {
    inner: std::sync::Arc<dyn ExecutionEnvironment>,
    cancel_next: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl ExecutionEnvironment for CancelNextEdit {
    fn isolation(&self) -> Isolation {
        self.inner.isolation()
    }
    async fn execute(
        &self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        if matches!(operation, Operation::VerifiedEdit { .. })
            && self
                .cancel_next
                .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ExecutionError::Cancelled);
        }
        self.inner.execute(operation, cancel).await
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        self.inner.shutdown().await
    }
}

#[tokio::test]
async fn cancelled_edit_restores_the_previous_read_receipt() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
    let env = CancelNextEdit {
        inner: environment(root.path()).await,
        cancel_next: std::sync::atomic::AtomicBool::new(true),
    };
    let tools = spore_tools::builtins();
    let read = tools
        .iter()
        .find(|t| t.definition().name == "read")
        .unwrap();
    let edit = tools
        .iter()
        .find(|t| t.definition().name == "edit")
        .unwrap();
    read.execute(json!({"path":"file"}), &env, CancellationToken::new())
        .await
        .unwrap();
    let error = edit
        .execute(
            json!({"path":"file","old_text":"two","new_text":"TWO"}),
            &env,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ExecutionError::Cancelled), "{error:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\nthree\n");
    edit.execute(
        json!({"path":"file","old_text":"two","new_text":"TWO"}),
        &env,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\nTWO\nthree\n");
    env.shutdown().await.unwrap();
}
