use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::Tool;
use spore_policy::*;
use spore_tools::builtins;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

struct Fixture {
    root: tempfile::TempDir,
    environment: Arc<dyn ExecutionEnvironment>,
    tools: Vec<Arc<dyn Tool>>,
    cancel: CancellationToken,
}

impl Fixture {
    async fn new(content: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("file"), content).unwrap();
        let environment = select_backend("none")
            .unwrap()
            .create(ExecutionProfile {
                workspace: root.path().into(),
                ..Default::default()
            })
            .await
            .unwrap();
        Self {
            root,
            environment,
            tools: builtins(),
            cancel: CancellationToken::new(),
        }
    }

    fn path(&self) -> PathBuf {
        self.root.path().join("file")
    }

    fn contents(&self) -> String {
        std::fs::read_to_string(self.path()).unwrap()
    }

    fn tool(&self, name: &str) -> &Arc<dyn Tool> {
        self.tools
            .iter()
            .find(|tool| tool.definition().name == name)
            .unwrap()
    }

    async fn call(&self, name: &str, arguments: Value) -> Result<String, ExecutionError> {
        self.tool(name)
            .execute(arguments, self.environment.as_ref(), self.cancel.clone())
            .await
    }

    async fn close(self) {
        self.environment.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn successful_edit_carries_ranges_forward_and_rejects_external_changes() {
    let fixture = Fixture::new("one\ntwo\nthree\n").await;
    let output = fixture.call("read", json!({"path":"file"})).await.unwrap();
    assert!(output.contains("Read-Range: 1-3"), "{output}");
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"one","new_text":"ONE"}),
        )
        .await
        .unwrap();

    // The successful edit carries the read ranges to the new version. An
    // external change invalidates that version, so the next edit must reread.
    std::fs::write(fixture.path(), "ONE\ntwo\nthree\nfour\n").unwrap();
    let error = fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"two","new_text":"TWO"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("file version changed"), "{error}");
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"two","new_text":"TWO"}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.contents(), "ONE\nTWO\nthree\nfour\n");

    fixture.call("read", json!({"path":"file"})).await.unwrap();
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"three","new_text":"THREE"}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.contents(), "ONE\nTWO\nTHREE\nfour\n");
    fixture.close().await;
}

#[tokio::test]
async fn missing_old_text_is_reported_and_can_retry_without_rereading() {
    let fixture = Fixture::new("alpha\nbeta\ngamma\n").await;
    fixture.call("read", json!({"path":"file"})).await.unwrap();

    let error = fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"missing","new_text":"replacement"}),
        )
        .await
        .unwrap_err()
        .to_string();
    for expected in [
        "edit text was not found",
        "\"file\"",
        "file version is unchanged",
        "did not match the last read range",
        "Read-Range: 1-3",
        "Retry",
    ] {
        assert!(error.contains(expected), "missing {expected:?} in {error}");
    }
    assert_eq!(fixture.contents(), "alpha\nbeta\ngamma\n");

    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"beta","new_text":"BETA"}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.contents(), "alpha\nBETA\ngamma\n");
    fixture.close().await;
}

#[tokio::test]
async fn stale_file_version_still_rejects_retry_without_rereading() {
    let fixture = Fixture::new("one\ntwo\n").await;
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    std::fs::write(fixture.path(), "one\nchanged\n").unwrap();

    let error = fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"two","new_text":"TWO"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("file version changed"), "{error}");
    assert!(error.contains("\"file\""), "{error}");
    assert_eq!(fixture.contents(), "one\nchanged\n");

    let error = fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"changed","new_text":"CHANGED"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("file version changed"), "{error}");
    assert_eq!(fixture.contents(), "one\nchanged\n");

    fixture.call("read", json!({"path":"file"})).await.unwrap();
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"changed","new_text":"CHANGED"}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.contents(), "one\nCHANGED\n");
    fixture.close().await;
}

#[tokio::test]
async fn edit_outside_the_read_range_is_rejected_and_recovered_by_rereading() {
    let fixture = Fixture::new("one\ntwo\nthree\n").await;
    let output = fixture
        .call("read", json!({"path":"file","offset":1,"limit":1}))
        .await
        .unwrap();
    assert!(output.contains("Read-Range: 1-1"), "{output}");

    for _ in 0..2 {
        let error = fixture
            .call(
                "edit",
                json!({"path":"file","old_text":"three","new_text":"THREE"}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("outside the last authorized read range"),
            "{error}"
        );
        assert!(error.contains("Read-Range: 1-1"), "{error}");
        assert!(error.contains("\"file\""), "{error}");
    }
    assert_eq!(fixture.contents(), "one\ntwo\nthree\n");

    fixture.call("read", json!({"path":"file"})).await.unwrap();
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"three","new_text":"THREE"}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.contents(), "one\ntwo\nTHREE\n");
    fixture.close().await;
}

#[tokio::test]
async fn ambiguous_match_can_retry_with_more_context_without_rereading() {
    let fixture = Fixture::new("same same\n").await;
    fixture.call("read", json!({"path":"file"})).await.unwrap();

    for _ in 0..2 {
        let error = fixture
            .call(
                "edit",
                json!({"path":"file","old_text":"same","new_text":"bad"}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("exactly once"), "{error}");
        assert!(error.contains("\"file\""), "{error}");
    }
    assert_eq!(fixture.contents(), "same same\n");

    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"same same","new_text":"unique"}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.contents(), "unique\n");
    fixture.close().await;
}

#[tokio::test]
async fn missing_receipt_error_when_the_internal_read_fails_names_the_read_tool() {
    let fixture = Fixture::new("one\n").await;
    let error = fixture
        .call(
            "edit",
            json!({"path":"missing","old_text":"one","new_text":"ONE"}),
        )
        .await
        .unwrap_err()
        .to_string();
    for expected in [
        "read receipt missing",
        "\"missing\"",
        "automatic read failed",
        "`read`",
        "required read range",
        "Read-Range: 1-0",
    ] {
        assert!(error.contains(expected), "missing {expected:?} in {error}");
    }
    assert_eq!(fixture.contents(), "one\n");

    fixture.call("read", json!({"path":"file"})).await.unwrap();
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"one","new_text":"ONE"}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.contents(), "ONE\n");
    fixture.close().await;
}

#[test]
fn edit_schema_and_prompt_describe_the_receipt_lifecycle() {
    let tools = builtins();
    let edit = tools
        .iter()
        .find(|tool| tool.definition().name == "edit")
        .unwrap();
    let description = &edit.definition().description;
    for expected in [
        "Attempts consume read ranges",
        "exact version, unique matches, no overlaps",
        "Displayed changed lines authorize follow-up edits",
        "Batch preflight precedes ordered, not atomic, writes",
        "Read complete matches first",
    ] {
        assert!(
            description.contains(expected),
            "missing {expected:?} in {description}"
        );
    }
    for dropped in ["Carried-Range rebases", "Reread affected paths"] {
        assert!(
            !description.contains(dropped),
            "{dropped} is in errors, not the description"
        );
    }
    let snippet = edit.prompt_snippet().unwrap();
    for expected in [
        "files[] for a preflighted batch",
        "Inspect changed lines",
        "reread omitted/stale ranges",
        "Read-Range: 1-0",
    ] {
        assert!(
            snippet.contains(expected),
            "missing {expected:?} in {snippet}"
        );
    }
}

struct GateEnvironment {
    inner: Arc<dyn ExecutionEnvironment>,
    block_next_edit: AtomicBool,
    edit_started: Notify,
    release_edit: Notify,
}

impl GateEnvironment {
    fn new(inner: Arc<dyn ExecutionEnvironment>) -> Self {
        Self {
            inner,
            block_next_edit: AtomicBool::new(true),
            edit_started: Notify::new(),
            release_edit: Notify::new(),
        }
    }
}

#[async_trait]
impl ExecutionEnvironment for GateEnvironment {
    fn isolation(&self) -> Isolation {
        self.inner.isolation()
    }

    async fn execute(
        &self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        if matches!(&operation, Operation::VerifiedEdit { .. })
            && self.block_next_edit.swap(false, Ordering::SeqCst)
        {
            self.edit_started.notify_one();
            self.release_edit.notified().await;
        }
        self.inner.execute(operation, cancel).await
    }

    async fn shutdown(&self) -> Result<(), ExecutionError> {
        self.inner.shutdown().await
    }
}

#[tokio::test]
async fn concurrent_read_prevents_a_failed_edit_from_restoring_its_old_receipt() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("file"), "one\ntwo\nthree\n").unwrap();
    let inner = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let gate = Arc::new(GateEnvironment::new(inner));
    let tools = builtins();
    let read = tools
        .iter()
        .find(|tool| tool.definition().name == "read")
        .unwrap()
        .clone();
    let edit = tools
        .iter()
        .find(|tool| tool.definition().name == "edit")
        .unwrap()
        .clone();
    let cancel = CancellationToken::new();

    let output = read
        .execute(
            json!({"path":"file","offset":1,"limit":3}),
            gate.as_ref(),
            cancel.clone(),
        )
        .await
        .unwrap();
    assert!(output.contains("Read-Range: 1-3"), "{output}");

    let task_edit = edit.clone();
    let task_gate = gate.clone();
    let task_cancel = cancel.clone();
    let task = tokio::spawn(async move {
        task_edit
            .execute(
                json!({"path":"file","old_text":"missing","new_text":"replacement"}),
                task_gate.as_ref(),
                task_cancel,
            )
            .await
    });

    gate.edit_started.notified().await;
    let output = read
        .execute(
            json!({"path":"file","offset":1,"limit":1}),
            gate.as_ref(),
            cancel.clone(),
        )
        .await
        .unwrap();
    assert!(output.contains("Read-Range: 1-1"), "{output}");
    gate.release_edit.notify_one();

    let error = task.await.unwrap().unwrap_err().to_string();
    assert!(error.contains("edit text was not found"), "{error}");

    let error = edit
        .execute(
            json!({"path":"file","old_text":"three","new_text":"THREE"}),
            gate.as_ref(),
            cancel.clone(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("outside the last authorized read range"),
        "{error}"
    );
    assert!(error.contains("Read-Range: 1-1"), "{error}");
    assert_eq!(
        std::fs::read_to_string(root.path().join("file")).unwrap(),
        "one\ntwo\nthree\n"
    );

    read.execute(
        json!({"path":"file","offset":1,"limit":3}),
        gate.as_ref(),
        cancel.clone(),
    )
    .await
    .unwrap();
    edit.execute(
        json!({"path":"file","old_text":"three","new_text":"THREE"}),
        gate.as_ref(),
        cancel,
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("file")).unwrap(),
        "one\ntwo\nTHREE\n"
    );
    gate.shutdown().await.unwrap();
}

#[tokio::test]
async fn one_batch_call_applies_multiple_hunks_atomically() {
    let fixture = Fixture::new("alpha\nbeta\ngamma\n").await;
    let read = fixture.call("read", json!({"path":"file"})).await.unwrap();
    assert!(read.contains("Read-Range: 1-3"), "{read}");
    fixture
        .call(
            "edit",
            json!({"path":"file","edits":[
                {"old_text":"alpha","new_text":"ALPHA"},
                {"old_text":"gamma","new_text":"GAMMA"}
            ]}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.contents(), "ALPHA\nbeta\nGAMMA\n");
    fixture.close().await;
}

#[tokio::test]
async fn a_batch_hunk_outside_the_read_range_reports_the_match_span() {
    let fixture = Fixture::new("alpha\nbeta\ngamma\n").await;
    let read = fixture
        .call("read", json!({"path":"file","offset":1,"limit":1}))
        .await
        .unwrap();
    assert!(read.contains("Read-Range: 1-1"), "{read}");
    let error = fixture
        .call(
            "edit",
            json!({"path":"file","edits":[
                {"old_text":"alpha","new_text":"ALPHA"},
                {"old_text":"gamma","new_text":"GAMMA"}
            ]}),
        )
        .await
        .unwrap_err()
        .to_string();
    for expected in [
        "edit 2 of 2",
        "Read-Range: 1-1",
        "match lines 3-3",
        "read 1-8",
    ] {
        assert!(error.contains(expected), "missing {expected:?} in {error}");
    }
    assert_eq!(fixture.contents(), "alpha\nbeta\ngamma\n");
    fixture.close().await;
}

#[tokio::test]
async fn batch_edit_forms_are_validated_before_the_receipt_is_consumed() {
    let fixture = Fixture::new("alpha\nbeta\n").await;
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    for (arguments, expected) in [
        (
            json!({"path":"file","edits":[],"old_text":"alpha","new_text":"x"}),
            "not both",
        ),
        (json!({"path":"file","edits":[]}), "must not be empty"),
        (
            json!({"path":"file","edits":[{"old_text":"alpha"}]}),
            "missing string field new_text",
        ),
        (
            json!({"path":"file","old_text":"alpha"}),
            "missing new_text",
        ),
        (
            json!({"file":"file","edits":[{"old_text":"alpha","new_text":"x"}]}),
            "use \"path\"",
        ),
    ] {
        let error = fixture
            .call("edit", arguments)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "missing {expected:?} in {error}");
    }
    // The receipt was not consumed by any rejected form.
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"alpha","new_text":"ALPHA"}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.contents(), "ALPHA\nbeta\n");
    fixture.close().await;
}

#[tokio::test]
async fn batch_edits_reject_ambiguous_and_overlapping_matches() {
    let fixture = Fixture::new("alpha\nbeta\ngamma\n").await;
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    let ambiguous = fixture
        .call(
            "edit",
            json!({"path":"file","edits":[{"old_text":"a","new_text":"A"}]}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(ambiguous.contains("matches 5 times"), "{ambiguous}");

    let overlap = fixture
        .call(
            "edit",
            json!({"path":"file","edits":[
                {"old_text":"alpha\nbeta","new_text":"x"},
                {"old_text":"beta","new_text":"y"}
            ]}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(overlap.contains("overlaps"), "{overlap}");
    assert_eq!(fixture.contents(), "alpha\nbeta\ngamma\n");
    fixture.close().await;
}

#[tokio::test]
async fn truncated_automatic_read_names_the_next_read_call() {
    let content = (1..=2200)
        .map(|line| format!("line {line:04} padding padding padding\n"))
        .collect::<String>();
    let fixture = Fixture::new(&content).await;
    let error = fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"line 2100 padding","new_text":"changed"}),
        )
        .await
        .unwrap_err()
        .to_string();
    for expected in [
        "automatic read was truncated",
        "Read-Range: 1-",
        "offset",
        "limit 2000",
        "truncated automatic read cannot authorize an edit",
    ] {
        assert!(error.contains(expected), "missing {expected:?} in {error}");
    }
    assert_eq!(fixture.contents(), content);
    fixture.close().await;
}

#[tokio::test]
async fn one_batch_edit_uses_two_distinct_read_ranges() {
    let mut content = String::new();
    for line in 1..=100 {
        content.push_str(&format!("line {line:03}\n"));
    }
    content = content
        .replace("line 002\n", "alpha\n")
        .replace("line 099\n", "omega\n");
    let fixture = Fixture::new(&content).await;
    let first = fixture
        .call("read", json!({"path":"file","offset":1,"limit":10}))
        .await
        .unwrap();
    assert!(first.contains("Read-Range: 1-10"), "{first}");
    let second = fixture
        .call("read", json!({"path":"file","offset":90,"limit":11}))
        .await
        .unwrap();
    assert!(second.contains("Read-Range: 90-100"), "{second}");
    fixture
        .call(
            "edit",
            json!({"path":"file","edits":[
                {"old_text":"alpha","new_text":"ALPHA"},
                {"old_text":"omega","new_text":"OMEGA"}
            ]}),
        )
        .await
        .unwrap();
    let changed = fixture.contents();
    assert!(changed.contains("ALPHA\n"), "{changed}");
    assert!(changed.contains("OMEGA\n"), "{changed}");
    assert!(!changed.contains("alpha\n"), "{changed}");
    assert!(!changed.contains("omega\n"), "{changed}");
    fixture.close().await;
}

#[tokio::test]
async fn separate_edits_after_a_success_reuse_carried_ranges() {
    let mut content = String::new();
    for line in 1..=100 {
        content.push_str(&format!("line {line:03}\n"));
    }
    content = content
        .replace("line 002\n", "alpha\n")
        .replace("line 099\n", "omega\n");
    let fixture = Fixture::new(&content).await;
    fixture
        .call("read", json!({"path":"file","offset":1,"limit":10}))
        .await
        .unwrap();
    fixture
        .call("read", json!({"path":"file","offset":90,"limit":11}))
        .await
        .unwrap();
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"alpha","new_text":"ALPHA"}),
        )
        .await
        .unwrap();
    // The first edit changed the version, but both read ranges were carried
    // forward. The second edit must not trigger an automatic reread.
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"omega","new_text":"OMEGA"}),
        )
        .await
        .unwrap();
    let changed = fixture.contents();
    assert!(changed.contains("ALPHA\n"), "{changed}");
    assert!(changed.contains("OMEGA\n"), "{changed}");
    fixture.close().await;
}

#[tokio::test]
async fn complete_shell_file_reads_authorize_a_later_edit() {
    let fixture = Fixture::new("one\ntwo\nthree\n").await;
    let output = fixture
        .call("bash", json!({"command":"cat file"}))
        .await
        .unwrap();
    assert!(
        output.contains("recorded edit receipt for \"file\" Read-Range: 1-3"),
        "{output}"
    );
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"two","new_text":"TWO"}),
        )
        .await
        .expect("a complete shell read authorizes the edit without a separate read");
    assert_eq!(fixture.contents(), "one\nTWO\nthree\n");
    fixture.close().await;
}

#[tokio::test]
async fn complete_sed_ranges_authorize_edits_inside_the_range() {
    let fixture = Fixture::new("one\ntwo\nthree\nfour\n").await;
    let output = fixture
        .call(
            "bash",
            json!({"command":"cd . && sed -n '2,3p' file && echo done"}),
        )
        .await
        .unwrap();
    assert!(
        output.contains("recorded edit receipt for \"file\" Read-Range: 2-3"),
        "{output}"
    );
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"two\nthree","new_text":"TWO\nTHREE"}),
        )
        .await
        .expect("an edit inside the recorded sed range is authorized");
    assert_eq!(fixture.contents(), "one\nTWO\nTHREE\nfour\n");
    fixture.close().await;
}

#[tokio::test]
async fn truncated_shell_reads_keep_output_but_require_a_valid_read_before_editing() {
    let content: String = (1..=3200)
        .map(|line| format!("row-{line:04}-{}\n", "x".repeat(80)))
        .collect();
    let fixture = Fixture::new(&content).await;
    let output = fixture
        .call("bash", json!({"command":"cat file"}))
        .await
        .expect("a successful truncated shell read stays successful");
    for expected in [
        "status: ok",
        "exit_code: 0",
        "truncated: true",
        "shell read output was truncated",
        "no edit receipts were recorded",
        "Full output:",
    ] {
        assert!(output.contains(expected), "missing {expected}: {output}");
    }
    assert!(!output.contains("note: recorded edit receipt"));
    assert!(
        !output.contains("row-2100-"),
        "the edit target must be in omitted output"
    );
    let arguments: serde_json::Value = serde_json::from_str(
        output
            .lines()
            .find(|line| line.starts_with("  {"))
            .expect("read recovery arguments")
            .trim(),
    )
    .expect("valid read arguments");
    assert_eq!(arguments, json!({"path":"file","offset":1,"limit":2000}));
    let raw_path = output
        .split("Full output: ")
        .nth(1)
        .unwrap()
        .split(" (private")
        .next()
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(std::path::Path::new(raw_path).join("stdout")).unwrap(),
        content
    );

    // The omitted target is also beyond the automatic internal read. Neither
    // the shell preview nor a truncated automatic read may authorize this edit.
    let error = fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"row-2100-","new_text":"UPDATED-"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("automatic read was truncated"), "{error}");
    assert_eq!(fixture.contents(), content);
    fixture
        .call("read", json!({"path":"file","offset":2100,"limit":1}))
        .await
        .unwrap();
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"row-2100-","new_text":"UPDATED-"}),
        )
        .await
        .expect("an explicit read of the target range authorizes the edit");
    assert_eq!(fixture.contents(), content.replace("row-2100-", "UPDATED-"));
    std::fs::remove_dir_all(raw_path).unwrap();
    fixture.close().await;
}

#[tokio::test]
async fn pipelines_and_searches_stay_allowed_without_receipts() {
    let fixture = Fixture::new("one\ntwo\nthree\n").await;
    let grep = fixture
        .call("bash", json!({"command":"grep one file"}))
        .await
        .unwrap();
    assert!(grep.contains("one"), "{grep}");
    assert!(!grep.contains("recorded edit receipt"), "{grep}");
    let pipeline = fixture
        .call("bash", json!({"command":"cat file | head -1"}))
        .await
        .unwrap();
    assert!(pipeline.contains("one"), "{pipeline}");
    assert!(!pipeline.contains("recorded edit receipt"), "{pipeline}");
    fixture.close().await;
}

#[tokio::test]
async fn adjacent_and_overlapping_reads_merge_for_a_boundary_crossing_edit() {
    let fixture = Fixture::new("line 1\nline 2\nline 3\nline 4\nline 5\nline 6\n").await;
    fixture
        .call("read", json!({"path":"file","offset":1,"limit":3}))
        .await
        .unwrap();
    fixture
        .call("read", json!({"path":"file","offset":4,"limit":3}))
        .await
        .unwrap();
    // The match spans 3-4, across the original receipt boundary.
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"line 3\nline 4","new_text":"LINE 3\nLINE 4"}),
        )
        .await
        .expect("adjacent read ranges merge into one authorized range");
    assert_eq!(
        fixture.contents(),
        "line 1\nline 2\nLINE 3\nLINE 4\nline 5\nline 6\n"
    );

    fixture
        .call("read", json!({"path":"file","offset":1,"limit":2}))
        .await
        .unwrap();
    fixture
        .call("read", json!({"path":"file","offset":2,"limit":2}))
        .await
        .unwrap();
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"line 1\nline 2\nLINE 3","new_text":"L1\nL2\nL3"}),
        )
        .await
        .expect("overlapping read ranges merge into one authorized range");
    assert_eq!(fixture.contents(), "L1\nL2\nL3\nLINE 4\nline 5\nline 6\n");
    fixture.close().await;
}

#[tokio::test]
async fn relative_reads_and_absolute_edits_share_a_receipt() {
    let fixture = Fixture::new("one\ntwo\nthree\n").await;
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    let absolute = fixture.path().to_string_lossy().into_owned();
    fixture
        .call(
            "edit",
            json!({"path":absolute,"old_text":"two","new_text":"TWO"}),
        )
        .await
        .expect("a relative read authorizes an absolute edit of the same file");
    assert_eq!(fixture.contents(), "one\nTWO\nthree\n");
    fixture.close().await;
}

async fn failed_edit(fixture: &Fixture, old: &str) -> String {
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":old,"new_text":"replacement"}),
        )
        .await
        .unwrap_err()
        .to_string()
}

#[tokio::test]
async fn hint_names_the_nearest_lines_and_the_first_difference() {
    let content = "fn alpha() {}\nfn beta() {}\nfn gamma() {}\n";
    let fixture = Fixture::new(content).await;
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    let error = failed_edit(&fixture, "fn betx() {}\n").await;
    for expected in [
        "edit text was not found",
        "nearest text in",
        "2 | fn beta() {}",
        "first difference at line 2",
        "\"fn betx() {}\"",
    ] {
        assert!(error.contains(expected), "missing {expected:?} in {error}");
    }
    assert_eq!(fixture.contents(), content);
    fixture.close().await;
}

#[tokio::test]
async fn hint_names_an_indentation_difference_and_never_applies_the_edit() {
    let content = "fn main() {\n\tlet value = 1;\n}\n";
    let fixture = Fixture::new(content).await;
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    let error = failed_edit(&fixture, "    let value = 1;").await;
    assert!(
        error.contains("only leading or trailing whitespace"),
        "{error}"
    );
    assert!(error.contains("2 | \tlet value = 1;"), "{error}");
    assert_eq!(fixture.contents(), content);
    fixture.close().await;
}

#[tokio::test]
async fn no_hint_when_no_line_is_similar() {
    let content = "alpha\nbeta\ngamma\n";
    let fixture = Fixture::new(content).await;
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    let error = failed_edit(&fixture, "zzzzzzzzzz qqqqqqqqqq").await;
    assert!(error.contains("edit text was not found"), "{error}");
    assert!(!error.contains("nearest text"), "{error}");
    assert!(!error.contains("first difference"), "{error}");
    assert_eq!(fixture.contents(), content);
    fixture.close().await;
}

#[tokio::test]
async fn hint_never_shows_lines_outside_the_read_range() {
    let content = "one\ntwo\nsecret_marker_line = 1\nfour\n";
    let fixture = Fixture::new(content).await;
    fixture
        .call("read", json!({"path":"file","offset":1,"limit":2}))
        .await
        .unwrap();
    let error = failed_edit(&fixture, "secret_marker_line = 2").await;
    assert!(!error.contains("secret_marker_line"), "{error}");
    assert!(
        error.contains("outside the authorized read range"),
        "{error}"
    );
    assert!(error.contains("line 3"), "{error}");
    assert!(error.contains("read 1-8"), "{error}");
    assert_eq!(fixture.contents(), content);
    fixture.close().await;
}

#[tokio::test]
async fn hint_on_a_50000_line_file_is_fast_and_bounded() {
    let mut content = String::new();
    for index in 0..50_000 {
        content.push_str(&format!("line number {index} of the generated file\n"));
    }
    let fixture = Fixture::new(&content).await;
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    let old: String = (30_000..30_040)
        .map(|index| format!("line number {index} of the generated fil\n"))
        .collect();
    let started = std::time::Instant::now();
    let error = failed_edit(&fixture, &old).await;
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    let shown = error.lines().filter(|line| line.contains(" | ")).count();
    assert!(shown <= 20, "{shown} lines in {error}");
    assert!(error.contains("nearest text"), "{error}");
    assert_eq!(fixture.contents(), content);
    fixture.close().await;
}

#[tokio::test]
async fn empty_or_blank_old_text_keeps_the_current_message() {
    let content = "alpha\n  \nbeta\n";
    let fixture = Fixture::new(content).await;
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    let error = failed_edit(&fixture, "     ").await;
    assert!(error.contains("edit text was not found"), "{error}");
    assert!(!error.contains("nearest text"), "{error}");
    let error = failed_edit(&fixture, "").await;
    assert!(error.contains("empty old_text"), "{error}");
    assert!(!error.contains("nearest text"), "{error}");
    assert_eq!(fixture.contents(), content);
    fixture.close().await;
}

#[tokio::test]
async fn hint_keeps_line_numbers_for_crlf_and_never_splits_unicode() {
    let content = "first\r\ncafé au lait\r\nnaïve façade\r\nlast\r\n";
    let fixture = Fixture::new(content).await;
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    let error = failed_edit(&fixture, "naïve facade").await;
    assert!(error.contains("3 | naïve façade"), "{error}");
    assert!(error.contains("first difference at line 3"), "{error}");
    assert_eq!(fixture.contents(), content);
    fixture.close().await;
}

#[tokio::test]
async fn batch_failure_names_the_entry_and_leaves_the_file_unchanged() {
    let content = "alpha\nbeta\ngamma\n";
    let fixture = Fixture::new(content).await;
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    let error = fixture
        .call(
            "edit",
            json!({"path":"file","edits":[
                {"old_text":"alpha","new_text":"ALPHA"},
                {"old_text":"betx","new_text":"BETA"},
                {"old_text":"gamma","new_text":"GAMMA"}
            ]}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("edit 2 of 3"), "{error}");
    assert!(error.contains("2 | beta"), "{error}");
    assert_eq!(fixture.contents(), content);
    fixture.close().await;
}

#[tokio::test]
async fn long_lines_in_the_hint_are_cut_on_a_character_boundary() {
    let long = format!("prefix {}", "é".repeat(500));
    let content = format!("{long}\nshort\n");
    let fixture = Fixture::new(&content).await;
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    let error = failed_edit(&fixture, &format!("prefix {}x", "é".repeat(500))).await;
    assert!(error.contains('…'), "{error}");
    assert!(!error.contains(&"é".repeat(300)), "{error}");
    assert_eq!(fixture.contents(), content);
    fixture.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn hint_never_reads_through_a_symlink() {
    let fixture = Fixture::new("alpha\n").await;
    let secret = fixture.root.path().join("secret.txt");
    std::fs::write(&secret, "private_marker_value = 1\n").unwrap();
    std::os::unix::fs::symlink(&secret, fixture.root.path().join("link")).unwrap();
    let error = fixture
        .call(
            "edit",
            json!({"path":"link","old_text":"private_marker_value = 2","new_text":"x"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(!error.contains("private_marker_value"), "{error}");
    assert!(!error.contains("nearest text"), "{error}");
    assert_eq!(
        std::fs::read_to_string(&secret).unwrap(),
        "private_marker_value = 1\n"
    );
    fixture.close().await;
}
