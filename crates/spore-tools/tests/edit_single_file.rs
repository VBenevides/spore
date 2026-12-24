use serde_json::{Value, json};
use spore_agent::Tool;
use spore_policy::{ExecutionEnvironment, ExecutionProfile};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

struct Fixture {
    root: tempfile::TempDir,
    env: Arc<dyn ExecutionEnvironment>,
    tools: Vec<Arc<dyn Tool>>,
}
impl Fixture {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c"] {
            std::fs::write(root.path().join(name), "one\ntwo\n").unwrap();
        }
        let env = spore_policy::select_backend("none")
            .unwrap()
            .create(ExecutionProfile {
                workspace: root.path().into(),
                ..Default::default()
            })
            .await
            .unwrap();
        Self {
            root,
            env,
            tools: spore_tools::builtins(),
        }
    }
    async fn call(&self, name: &str, args: Value) -> Result<String, spore_policy::ExecutionError> {
        self.tools
            .iter()
            .find(|tool| tool.definition().name == name)
            .unwrap()
            .execute(args, self.env.as_ref(), CancellationToken::new())
            .await
    }
    fn content(&self, path: &str) -> String {
        std::fs::read_to_string(self.root.path().join(path)).unwrap()
    }
}

#[tokio::test]
async fn files_accept_sixteen_files_and_sixty_four_hunks_with_crlf_and_unicode() {
    let fixture = Fixture::new().await;
    let mut files = Vec::new();
    for index in 0..16 {
        let path = format!("boundary-{index}");
        std::fs::write(
            fixture.root.path().join(&path),
            "alpha\r\nbeta\r\ngamma\r\ndelta\r\n",
        )
        .unwrap();
        fixture.call("read", json!({"path":path})).await.unwrap();
        files.push(json!({"path":path,"edits":[
            {"old_text":"alpha","new_text":"α"}, {"old_text":"beta","new_text":"β"},
            {"old_text":"gamma","new_text":"γ"}, {"old_text":"delta","new_text":"δ"}
        ]}));
    }
    fixture.call("edit", json!({"files":files})).await.unwrap();
    for index in 0..16 {
        assert_eq!(
            fixture.content(&format!("boundary-{index}")),
            "α\r\nβ\r\nγ\r\nδ\r\n"
        );
    }
    std::fs::write(fixture.root.path().join("empty"), "").unwrap();
    fixture.call("read", json!({"path":"empty"})).await.unwrap();
    fixture
        .call(
            "edit",
            json!({"files":[{"path":"empty","old_text":"","new_text":"🦀\n"}]}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.content("empty"), "🦀\n");
    fixture.env.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn files_reject_a_readonly_or_symlink_final_path_without_writing_first_path() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    for link in [false, true] {
        let fixture = Fixture::new().await;
        for path in ["a", "b"] {
            fixture.call("read", json!({"path":path})).await.unwrap();
        }
        if link {
            std::fs::remove_file(fixture.root.path().join("b")).unwrap();
            symlink(fixture.root.path().join("c"), fixture.root.path().join("b")).unwrap();
        } else {
            std::fs::set_permissions(
                fixture.root.path().join("b"),
                std::fs::Permissions::from_mode(0o444),
            )
            .unwrap();
        }
        assert!(
            fixture
                .call(
                    "edit",
                    json!({"files":[
                        {"path":"a","old_text":"one","new_text":"ONE"},
                        {"path":"b","old_text":"one","new_text":"ONE"}
                    ]})
                )
                .await
                .is_err()
        );
        assert_eq!(fixture.content("a"), "one\ntwo\n");
        assert_eq!(fixture.content("b"), "one\ntwo\n");
        fixture.env.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn files_preflight_errors_leave_every_file_unchanged_and_receipts_usable() {
    let fixture = Fixture::new().await;
    for path in ["a", "b"] {
        fixture
            .call("read", json!({"path":path,"limit":1}))
            .await
            .unwrap();
    }
    for bad in [
        json!({"path":"b","old_text":"missing","new_text":"x"}),
        json!({"path":"b","old_text":"two","new_text":"x"}),
        json!({"path":"b","edits":[{"old_text":"one","new_text":"x"},{"old_text":"on","new_text":"y"}]}),
        json!({"path":"b","old_text":"o","new_text":"x"}),
        json!({"path":"missing","old_text":"one","new_text":"x"}),
        json!({"path":"./a","old_text":"one","new_text":"x"}),
        json!({"path":"b","old_text":"one"}),
        json!({"path":"b","old_text":"one","new_text":"x","expected_sha256":"injected"}),
    ] {
        let error = fixture
            .call(
                "edit",
                json!({"files":[{"path":"a","old_text":"one","new_text":"ONE"}, bad]}),
            )
            .await;
        assert!(error.is_err(), "{error:?}");
        assert_eq!(fixture.content("a"), "one\ntwo\n");
        assert_eq!(fixture.content("b"), "one\ntwo\n");
    }
    // A restored narrow receipt must not become an internal full-file read.
    let error = fixture
        .call(
            "edit",
            json!({"path":"a","old_text":"two","new_text":"TWO"}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("outside"), "{error}");
    fixture
        .call(
            "edit",
            json!({"path":"a","old_text":"one","new_text":"ONE"}),
        )
        .await
        .unwrap();
    fixture.env.shutdown().await.unwrap();
}

#[tokio::test]
async fn files_limits_and_mixed_forms_are_rejected_before_mutation() {
    let fixture = Fixture::new().await;
    for args in [
        json!({"files":[]}),
        json!({"files":{}}),
        json!({"files":[{"path":"a","old_text":"one","new_text":"x"}],"path":"b"}),
        json!({"files":vec![json!({"path":"a","old_text":"one","new_text":"x"});17]}),
        json!({"files":[{"path":"a","edits":vec![json!({"old_text":"one","new_text":"x"});65]}]}),
    ] {
        assert!(fixture.call("edit", args).await.is_err());
        assert_eq!(fixture.content("a"), "one\ntwo\n");
    }
    fixture.env.shutdown().await.unwrap();
}

/// E1: the multi-file form preflights every file and returns per-file previews.
#[tokio::test]
async fn files_batch_applies_every_file_and_preserves_followup_receipts() {
    let fixture = Fixture::new().await;
    for path in ["a", "b"] {
        fixture.call("read", json!({"path":path})).await.unwrap();
    }
    let result = fixture
        .call(
            "edit",
            json!({"files":[
                {"path":"a","old_text":"one","new_text":"ONE\ninserted"},
                {"path":"b","old_text":"one","new_text":"ONE"}
            ]}),
        )
        .await
        .unwrap();
    assert!(result.contains("File-Index: 1"), "{result}");
    assert!(result.contains("2: inserted"), "{result}");
    for path in ["a", "b"] {
        fixture
            .call(
                "edit",
                json!({"path":path,"old_text":"two","new_text":"TWO"}),
            )
            .await
            .unwrap();
    }
    assert_eq!(fixture.content("a"), "ONE\ninserted\nTWO\n");
    assert_eq!(fixture.content("b"), "ONE\nTWO\n");
    fixture.env.shutdown().await.unwrap();
}

/// E2: top-level path with edits[] applies every hunk in order.
#[tokio::test]
async fn edits_array_applies_every_hunk_in_order() {
    let fixture = Fixture::new().await;
    fixture.call("read", json!({"path":"a"})).await.unwrap();
    let result = fixture
        .call(
            "edit",
            json!({"path":"a","edits":[
                {"old_text":"one","new_text":"ONE"},
                {"old_text":"two","new_text":"TWO"}
            ]}),
        )
        .await
        .unwrap();
    assert!(result.contains("1: ONE"), "{result}");
    assert_eq!(fixture.content("a"), "ONE\nTWO\n");
    fixture.env.shutdown().await.unwrap();
}

/// E4: a script writes files and leaves no edit receipt.
#[tokio::test]
async fn a_script_write_leaves_no_edit_receipt() {
    let fixture = Fixture::new().await;
    let output = fixture
        .call(
            "bash",
            json!({"command":"printf 'alpha\\n' > a && printf 'beta\\n' > b"}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.content("a"), "alpha\n");
    assert_eq!(fixture.content("b"), "beta\n");
    assert!(!output.contains("recorded edit receipt"), "{output}");
    fixture.env.shutdown().await.unwrap();
}

/// E3: a stale read range refuses the edit and keeps the file.
#[tokio::test]
async fn a_stale_read_range_refuses_the_edit() {
    let fixture = Fixture::new().await;
    fixture.call("read", json!({"path":"a"})).await.unwrap();
    std::fs::write(fixture.root.path().join("a"), "one\ntwo\nthree\n").unwrap();
    let error = fixture
        .call(
            "edit",
            json!({"path":"a","old_text":"two","new_text":"TWO"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("stale") || error.contains("changed"),
        "{error}"
    );
    assert_eq!(fixture.content("a"), "one\ntwo\nthree\n");
    fixture.env.shutdown().await.unwrap();
}

#[tokio::test]
async fn files_preflight_failure_names_the_path_and_hunk_and_keeps_receipts() {
    let fixture = Fixture::new().await;
    fixture.call("read", json!({"path":"a"})).await.unwrap();
    fixture
        .call("read", json!({"path":"b","limit":1}))
        .await
        .unwrap();
    let error = fixture
        .call(
            "edit",
            json!({"files":[
                {"path":"a","old_text":"one","new_text":"ONE"},
                {"path":"b","edits":[
                    {"old_text":"one","new_text":"ONE"},
                    {"old_text":"two","new_text":"TWO"}
                ]}
            ]}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("Preflight failed"), "{error}");
    assert!(error.contains("\"b\""), "{error}");
    assert!(error.contains("edit 2 of 2"), "{error}");
    assert!(error.contains("outside"), "{error}");
    assert_eq!(fixture.content("a"), "one\ntwo\n");
    assert_eq!(fixture.content("b"), "one\ntwo\n");
    // The earlier valid entry's receipt is still usable for the narrower edit.
    fixture
        .call(
            "edit",
            json!({"path":"a","old_text":"one","new_text":"ONE"}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.content("a"), "ONE\ntwo\n");
    fixture.env.shutdown().await.unwrap();
}

#[tokio::test]
async fn preflight_cancelled_file_batch_writes_nothing_and_keeps_receipts() {
    let fixture = Fixture::new().await;
    for path in ["a", "b"] {
        fixture.call("read", json!({"path":path})).await.unwrap();
    }
    let cancel = CancellationToken::new();
    cancel.cancel();
    let edit = fixture
        .tools
        .iter()
        .find(|tool| tool.definition().name == "edit")
        .unwrap();
    let error = edit
        .execute(
            json!({"files":[
                {"path":"a","old_text":"one","new_text":"ONE"},
                {"path":"b","old_text":"one","new_text":"ONE"}
            ]}),
            fixture.env.as_ref(),
            cancel,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, spore_policy::ExecutionError::Cancelled),
        "{error:?}"
    );
    assert_eq!(fixture.content("a"), "one\ntwo\n");
    assert_eq!(fixture.content("b"), "one\ntwo\n");
    fixture
        .call(
            "edit",
            json!({"path":"a","old_text":"one","new_text":"ONE"}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.content("a"), "ONE\ntwo\n");
    fixture.env.shutdown().await.unwrap();
}
