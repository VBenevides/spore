use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::{Tool, native::Composition};
use spore_policy::{
    ExecutionEnvironment, ExecutionError, ExecutionOutput, ExecutionProfile, Isolation, Operation,
    fake::FakeEnvironment, quota, select_backend,
};
use spore_tools::builtins;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio_util::sync::CancellationToken;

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

fn tool(tools: &[Arc<dyn Tool>], name: &str) -> Arc<dyn Tool> {
    tools
        .iter()
        .find(|tool| tool.definition().name == name)
        .unwrap()
        .clone()
}

async fn call(
    tools: &[Arc<dyn Tool>],
    env: &dyn ExecutionEnvironment,
    name: &str,
    arguments: Value,
) -> Result<String, ExecutionError> {
    tool(tools, name)
        .execute(arguments, env, CancellationToken::new())
        .await
}

struct Counting {
    inner: Arc<dyn ExecutionEnvironment>,
    reads: AtomicUsize,
}
#[async_trait]
impl ExecutionEnvironment for Counting {
    fn isolation(&self) -> Isolation {
        self.inner.isolation()
    }
    fn workspace(&self) -> Option<&std::path::Path> {
        self.inner.workspace()
    }
    fn quota(&self) -> quota::QuotaReport {
        self.inner.quota()
    }
    async fn execute(
        &self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        if matches!(operation, Operation::Read { .. }) {
            self.reads.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.execute(operation, cancel).await
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        self.inner.shutdown().await
    }
}

#[tokio::test]
async fn batch_reads_return_versions_ranges_unicode_empty_and_disjoint_receipts() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("alpha"),
        "one\n二\ntriple\nfour\nfive\nsix\n",
    )
    .unwrap();
    std::fs::write(root.path().join("empty"), "").unwrap();
    let env = environment(root.path()).await;
    let tools = builtins();
    let output = call(
        &tools,
        env.as_ref(),
        "read",
        json!({"files":[
            {"path":"alpha","offset":2,"limit":2},
            {"path":"alpha","offset":5,"limit":2},
            {"path":"empty"}
        ]}),
    )
    .await
    .unwrap();
    assert!(output.contains("Version: "), "{output}");
    assert!(output.contains("Read-Range: 2-3"), "{output}");
    assert!(output.contains("Read-Range: 5-6"), "{output}");
    assert!(output.contains("Read-Range: 1-0"), "{output}");
    assert!(output.contains("二"), "{output}");
    assert!(output.contains("five"), "{output}");
    assert!(output.contains("=== [1] alpha ==="), "{output}");
    assert!(output.contains("=== [3] empty ==="), "{output}");
    // Hidden line 4 has no receipt. A visible line and the empty file do.
    assert!(
        call(
            &tools,
            env.as_ref(),
            "edit",
            json!({"path":"alpha","old_text":"four","new_text":"FOUR"})
        )
        .await
        .is_err()
    );
    call(
        &tools,
        env.as_ref(),
        "edit",
        json!({"path":"alpha","old_text":"five","new_text":"FIVE"})
    )
    .await
    .unwrap();
    call(
        &tools,
        env.as_ref(),
        "edit",
        json!({"path":"empty","old_text":"","new_text":"filled\n"})
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("alpha")).unwrap(),
        "one\n二\ntriple\nfour\nFIVE\nsix\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("empty")).unwrap(),
        "filled\n"
    );
    // One-entry batches and legacy calls record equivalent full-file ranges.
    std::fs::write(root.path().join("single"), "sol\n").unwrap();
    let batch = call(
        &tools,
        env.as_ref(),
        "read",
        json!({"files":[{"path":"single"}]}),
    )
    .await
    .unwrap();
    assert!(batch.contains("Read-Range: 1-1"), "{batch}");
    call(
        &tools,
        env.as_ref(),
        "edit",
        json!({"path":"single","old_text":"sol","new_text":"SOL"})
    )
    .await
    .unwrap();
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn batch_read_schema_and_validation_bound_the_entries_before_execution() {
    let schema = tool(&builtins(), "read").definition().parameters;
    let files = &schema["properties"]["files"];
    assert_eq!(files["minItems"], json!(1));
    assert_eq!(files["maxItems"], json!(16));
    assert_eq!(
        files["items"]["properties"]["offset"]["minimum"],
        json!(1)
    );
    assert_eq!(files["items"]["properties"]["limit"]["minimum"], json!(1));
    for arguments in [
        json!({"files":[]}),
        json!({"files":(0..17).map(|i| json!({"path":format!("f{i}")})).collect::<Vec<_>>()}),
        json!({"files":[{"path":"a","limit":0}]}),
        json!({"files":[{"path":"a","offset":0}]}),
        json!({"files":[{"path":"a","extra":true}]}),
        json!({"path":"a","files":[{"path":"b"}]}),
        json!({"files":[{"path":"a"},{"path":"a","offset":2,"limit":1}],"extra":true}),
        json!({"files":"a"}),
        json!({"files":[{"offset":1}]}),
    ] {
        let env = FakeEnvironment::default();
        assert!(
            call(&builtins(), &env, "read", arguments.clone())
                .await
                .is_err(),
            "{arguments}"
        );
        assert!(
            env.operations().is_empty(),
            "invalid batch reached execution: {arguments}"
        );
    }
    // Identical entries collapse before the backend sees them.
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a"), "one\ntwo\n").unwrap();
    let inner = environment(root.path()).await;
    let counting = Counting {
        inner: inner.clone(),
        reads: AtomicUsize::new(0),
    };
    let output = call(
        &builtins(),
        &counting,
        "read",
        json!({"files":[
            {"path":"a","offset":1,"limit":1},
            {"path":"a","offset":1,"limit":1},
            {"path":"a"}
        ]}),
    )
    .await
    .unwrap();
    assert_eq!(counting.reads.load(Ordering::SeqCst), 2);
    assert_eq!(output.matches("=== [").count(), 2, "{output}");
    assert!(output.contains("=== [1] a ==="), "{output}");
    assert!(output.contains("=== [2] a ==="), "{output}");
    inner.shutdown().await.unwrap();
}

#[tokio::test]
async fn batch_read_isolates_missing_and_outside_paths_without_leaking_or_granting() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("allowed"), "permitted\n").unwrap();
    std::fs::write(root.path().join("outside"), "outside-secret\n").unwrap();
    let env = environment(&workspace).await;
    let tools = builtins();
    let output = call(
        &tools,
        env.as_ref(),
        "read",
        json!({"files":[
            {"path":"allowed"},
            {"path":"missing"},
            {"path":"../outside"}
        ]}),
    )
    .await
    .unwrap();
    assert!(output.contains("permitted"), "{output}");
    assert!(!output.contains("outside-secret"), "{output}");
    assert!(output.contains("=== [2] missing ==="), "{output}");
    assert!(output.contains("=== [3] ../outside ==="), "{output}");
    assert_eq!(output.matches("error:").count(), 2, "{output}");
    assert!(output.contains("errors: 2"), "{output}");
    assert!(output.contains("denied: true"), "{output}");
    assert!(
        call(
            &tools,
            env.as_ref(),
            "edit",
            json!({"path":"missing","old_text":"x","new_text":"y"})
        )
        .await
        .is_err()
    );
    call(
        &tools,
        env.as_ref(),
        "edit",
        json!({"path":"allowed","old_text":"permitted","new_text":"changed"})
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(workspace.join("allowed")).unwrap(),
        "changed\n"
    );
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn batch_read_shared_budget_marks_truncation_and_only_authorizes_displayed_lines() {
    let root = tempfile::tempdir().unwrap();
    let large = (1..=1500)
        .map(|line| format!("large-line-{line:04}-{}\n", "x".repeat(24)))
        .collect::<String>();
    std::fs::write(root.path().join("large"), large).unwrap();
    std::fs::write(root.path().join("small"), "small one\nsmall two\n").unwrap();
    let env = environment(root.path()).await;
    let tools = builtins();
    let output = call(
        &tools,
        env.as_ref(),
        "read",
        json!({"files":[
            {"path":"large"},
            {"path":"small"}
        ]}),
    )
    .await
    .unwrap();
    assert!(output.len() <= 50 * 1024, "output was {}", output.len());
    assert!(output.contains("large-line-0001"), "{output}");
    assert!(output.contains("small one"), "small file was starved: {output}");
    assert!(output.contains("small two"), "{output}");
    assert!(output.contains("large"), "{output}");
    assert!(output.contains("truncated: true"), "{output}");
    assert!(output.contains("continue: offset="), "{output}");
    // Hidden lines cannot be edited, while a displayed line can.
    assert!(
        call(
            &tools,
            env.as_ref(),
            "edit",
            json!({"path":"large","old_text":"large-line-1400","new_text":"changed"})
        )
        .await
        .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("large"))
            .unwrap()
            .lines()
            .count(),
        1500
    );
    call(
        &tools,
        env.as_ref(),
        "edit",
        json!({"path":"large","old_text":"large-line-0001","new_text":"changed"})
    )
    .await
    .unwrap();
    assert!(
        std::fs::read_to_string(root.path().join("large"))
            .unwrap()
            .starts_with("changed-")
    );
    env.shutdown().await.unwrap();
}

struct DocumentForPath {
    inner: Arc<dyn ExecutionEnvironment>,
}
#[async_trait]
impl ExecutionEnvironment for DocumentForPath {
    fn isolation(&self) -> Isolation {
        self.inner.isolation()
    }
    fn workspace(&self) -> Option<&std::path::Path> {
        self.inner.workspace()
    }
    fn quota(&self) -> quota::QuotaReport {
        self.inner.quota()
    }
    async fn execute(
        &self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        if matches!(&operation, Operation::Read { path, .. } if path == "doc.pdf") {
            return Ok(ExecutionOutput {
                stdout: format!(
                    "Document-Format: PDF\nSource-SHA256: {}\nExtracted-Range: 1-2\nVersion: {}\nRead-Range: 1-2000\n1: extracted\n",
                    "a".repeat(64),
                    "b".repeat(64)
                ),
                stderr: String::new(),
                exit_code: 0,
                truncated: false,
            });
        }
        self.inner.execute(operation, cancel).await
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        Ok(())
    }
}

#[tokio::test]
async fn batch_read_keeps_document_and_directory_semantics_without_text_receipts() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("source.txt"), "source line\n").unwrap();
    std::fs::write(root.path().join("doc.pdf"), "not really parsed here").unwrap();
    std::fs::create_dir(root.path().join("folder")).unwrap();
    std::fs::write(root.path().join("folder/child"), "child\n").unwrap();
    let inner = environment(root.path()).await;
    let env = DocumentForPath {
        inner: inner.clone(),
    };
    let tools = builtins();
    let output = call(
        &tools,
        &env,
        "read",
        json!({"files":[
            {"path":"doc.pdf"},
            {"path":"folder"},
            {"path":"source.txt"}
        ]}),
    )
    .await
    .unwrap();
    assert!(output.contains("Document-Format: PDF"), "{output}");
    assert!(output.contains("Extracted-Range: 1-2"), "{output}");
    assert!(output.contains("Directory listing"), "{output}");
    assert!(output.contains("child"), "{output}");
    assert!(output.contains("source line"), "{output}");
    assert!(
        call(
            &tools,
            &env,
            "edit",
            json!({"path":"doc.pdf","old_text":"extracted","new_text":"changed"})
        )
        .await
        .is_err()
    );
    assert!(
        call(
            &tools,
            &env,
            "edit",
            json!({"path":"folder","old_text":"child","new_text":"changed"})
        )
        .await
        .is_err()
    );
    call(
        &tools,
        &env,
        "edit",
        json!({"path":"source.txt","old_text":"source line","new_text":"changed"})
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("source.txt")).unwrap(),
        "changed\n"
    );
    inner.shutdown().await.unwrap();
}

struct CancelAfterFirst {
    inner: Arc<dyn ExecutionEnvironment>,
    cancel: CancellationToken,
    reads: AtomicUsize,
}
#[async_trait]
impl ExecutionEnvironment for CancelAfterFirst {
    fn isolation(&self) -> Isolation {
        self.inner.isolation()
    }
    fn workspace(&self) -> Option<&std::path::Path> {
        self.inner.workspace()
    }
    fn quota(&self) -> quota::QuotaReport {
        self.inner.quota()
    }
    async fn execute(
        &self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        let output = self.inner.execute(operation, cancel).await?;
        if self.reads.fetch_add(1, Ordering::SeqCst) == 0 {
            self.cancel.cancel();
        }
        Ok(output)
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        Ok(())
    }
}

struct MutateAfterRead {
    inner: Arc<dyn ExecutionEnvironment>,
    root: std::path::PathBuf,
}
#[async_trait]
impl ExecutionEnvironment for MutateAfterRead {
    fn isolation(&self) -> Isolation {
        self.inner.isolation()
    }
    fn workspace(&self) -> Option<&std::path::Path> {
        self.inner.workspace()
    }
    fn quota(&self) -> quota::QuotaReport {
        self.inner.quota()
    }
    async fn execute(
        &self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        let changing = matches!(&operation, Operation::Read { path, .. } if path == "changing");
        let output = self.inner.execute(operation, cancel).await?;
        if changing {
            std::fs::write(self.root.join("changing"), "new value\n").unwrap();
        }
        Ok(output)
    }
    async fn shutdown(&self) -> Result<(), ExecutionError> {
        Ok(())
    }
}

#[tokio::test]
async fn batch_read_cancellation_records_no_receipt_and_mutation_does_not_stale_authorize() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a"), "alpha\n").unwrap();
    std::fs::write(root.path().join("b"), "beta\n").unwrap();
    std::fs::write(root.path().join("changing"), "old value\n").unwrap();
    let inner = environment(root.path()).await;
    let cancel = CancellationToken::new();
    let cancelling = CancelAfterFirst {
        inner: inner.clone(),
        cancel: cancel.clone(),
        reads: AtomicUsize::new(0),
    };
    let composition = Composition {
        preset: spore_agent::native::Source::Pi,
        ..Default::default()
    };
    let metadata = spore_agent::native::pi::assets(root.path().to_str().unwrap(), &[]);
    let tools = spore_tools::native::compose(&composition, &metadata).unwrap();
    let error = tool(&tools, "read")
        .execute(
            json!({"files":[{"path":"a"},{"path":"b"}]}),
            &cancelling,
            cancel,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ExecutionError::Cancelled), "{error:?}");
    assert!(
        tool(&tools, "edit")
            .execute(
                json!({"path":"a","edits":[{"oldText":"alpha","newText":"changed"}]}),
                &cancelling,
                CancellationToken::new(),
            )
            .await
            .is_err(),
        "a cancelled batch must not leave a displayed receipt"
    );
    assert_eq!(std::fs::read_to_string(root.path().join("a")).unwrap(), "alpha\n");

    let regular = builtins();
    let mutating = MutateAfterRead {
        inner: inner.clone(),
        root: root.path().to_path_buf(),
    };
    let output = call(
        &regular,
        &mutating,
        "read",
        json!({"files":[{"path":"changing"}]}),
    )
    .await
    .unwrap();
    assert!(output.contains("old value"), "{output}");
    assert!(
        call(
            &regular,
            &mutating,
            "edit",
            json!({"path":"changing","old_text":"old value","new_text":"bad"})
        )
        .await
        .is_err(),
        "a version captured before a concurrent mutation must not authorize an edit"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("changing")).unwrap(),
        "new value\n"
    );
    inner.shutdown().await.unwrap();
}

#[tokio::test]
async fn slim_tools_accept_batch_reads_and_keep_explicit_receipts() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a"), "alpha\nbeta\n").unwrap();
    std::fs::write(root.path().join("b"), "gamma\n").unwrap();
    let env = environment(root.path()).await;
    let composition = Composition {
        preset: spore_agent::native::Source::Pi,
        ..Default::default()
    };
    let metadata = spore_agent::native::pi::assets(root.path().to_str().unwrap(), &[]);
    let tools = spore_tools::native::compose(&composition, &metadata).unwrap();
    let output = call(
        &tools,
        env.as_ref(),
        "read",
        json!({"files":[{"path":"a","offset":1,"limit":1},{"path":"b"}]}),
    )
    .await
    .unwrap();
    assert!(output.contains("alpha"), "{output}");
    assert!(output.contains("gamma"), "{output}");
    assert!(
        call(
            &tools,
            env.as_ref(),
            "edit",
            json!({"path":"a","edits":[{"oldText":"beta","newText":"bad"}]})
        )
        .await
        .is_err()
    );
    call(
        &tools,
        env.as_ref(),
        "edit",
        json!({"path":"a","edits":[{"oldText":"alpha","newText":"ALPHA"}]}),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("a")).unwrap(),
        "ALPHA\nbeta\n"
    );
    env.shutdown().await.unwrap();
}
