use async_trait::async_trait;
use serde_json::{Value, json};
use spore_agent::Tool;
use spore_policy::{
    ExecutionEnvironment, ExecutionError, ExecutionOutput, ExecutionProfile, Isolation, Operation,
    quota, select_backend, session,
};
use spore_tools::builtins;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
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

    async fn call(&self, name: &str, arguments: Value) -> Result<String, ExecutionError> {
        self.tools
            .iter()
            .find(|tool| tool.definition().name == name)
            .unwrap()
            .execute(arguments, self.environment.as_ref(), self.cancel.clone())
            .await
    }

    async fn close(self) {
        self.environment.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn exact_edit_without_prior_read_succeeds() {
    let fixture = Fixture::new("alpha\nbeta\ngamma\ndelta\n").await;
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"beta","new_text":"BETA"}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.contents(), "alpha\nBETA\ngamma\ndelta\n");
    fixture.close().await;
}

#[tokio::test]
async fn ambiguous_old_text_without_prior_read_fails_unchanged() {
    let fixture = Fixture::new("same\nsame\nother\n").await;
    let error = fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"same","new_text":"changed"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("exactly once"), "{error}");
    assert!(error.contains("Read-Range: 1-3"), "{error}");
    assert!(error.contains("\"file\""), "{error}");
    assert_eq!(fixture.contents(), "same\nsame\nother\n");
    fixture.close().await;
}

#[tokio::test]
async fn missing_old_text_without_prior_read_fails_unchanged() {
    let fixture = Fixture::new("alpha\nbeta\ngamma\n").await;
    let error = fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"missing","new_text":"replacement"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("old_text"), "{error}");
    assert!(error.contains("Read-Range: 1-3"), "{error}");
    assert!(error.contains("Retry"), "{error}");
    assert_eq!(fixture.contents(), "alpha\nbeta\ngamma\n");
    fixture.close().await;
}

#[tokio::test]
async fn file_over_two_thousand_lines_without_prior_read_fails_with_range_guidance() {
    let content = (1..=2500)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    let fixture = Fixture::new(&content).await;

    let error = fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"line 100\n","new_text":"LINE 100\n"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("automatic read was truncated"), "{error}");
    assert!(error.contains("truncated"), "{error}");
    assert!(error.contains("Read-Range: 1-"), "{error}");
    assert!(error.contains("`read`"), "{error}");
    assert_eq!(fixture.contents(), content);
    fixture.close().await;
}

#[tokio::test]
async fn file_over_read_byte_limit_without_prior_read_fails_with_range_guidance() {
    let content = (0..1000)
        .map(|line| format!("line-{line:04}-{}\n", "x".repeat(40)))
        .collect::<String>();
    assert!(
        content.len() > 32_000,
        "fixture must exceed the read byte limit"
    );
    assert!(
        content.lines().count() < 2000,
        "fixture must stay under the line limit"
    );
    let fixture = Fixture::new(&content).await;

    let error = fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"line-0005-","new_text":"LINE-0005-"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("automatic read was truncated"), "{error}");
    assert!(error.contains("truncated"), "{error}");
    assert!(error.contains("Read-Range: 1-"), "{error}");
    assert!(error.contains("`read`"), "{error}");
    assert_eq!(fixture.contents(), content);
    fixture.close().await;
}

struct MutateAfterRead {
    inner: Arc<dyn ExecutionEnvironment>,
    path: PathBuf,
    replacement: &'static str,
}

#[async_trait]
impl ExecutionEnvironment for MutateAfterRead {
    fn isolation(&self) -> Isolation {
        self.inner.isolation()
    }

    fn quota(&self) -> quota::QuotaReport {
        self.inner.quota()
    }

    async fn execute(
        &self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        if matches!(&operation, Operation::Read { .. }) {
            let output = self.inner.execute(operation, cancel).await?;
            std::fs::write(&self.path, self.replacement).unwrap();
            return Ok(output);
        }
        self.inner.execute(operation, cancel).await
    }

    async fn code_session(
        &self,
        runtime: session::Runtime,
    ) -> Result<Box<dyn session::CodeSession>, ExecutionError> {
        self.inner.code_session(runtime).await
    }

    async fn shutdown(&self) -> Result<(), ExecutionError> {
        self.inner.shutdown().await
    }
}

struct ReadOnce {
    inner: Arc<dyn ExecutionEnvironment>,
    reads: AtomicUsize,
}

impl ReadOnce {
    fn new(inner: Arc<dyn ExecutionEnvironment>) -> Self {
        Self {
            inner,
            reads: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl ExecutionEnvironment for ReadOnce {
    fn isolation(&self) -> Isolation {
        self.inner.isolation()
    }

    fn quota(&self) -> quota::QuotaReport {
        self.inner.quota()
    }

    async fn execute(
        &self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutput, ExecutionError> {
        if matches!(&operation, Operation::Read { .. })
            && self.reads.fetch_add(1, Ordering::SeqCst) > 0
        {
            return Err(ExecutionError::Denied("no further reads".into()));
        }
        self.inner.execute(operation, cancel).await
    }

    async fn code_session(
        &self,
        runtime: session::Runtime,
    ) -> Result<Box<dyn session::CodeSession>, ExecutionError> {
        self.inner.code_session(runtime).await
    }

    async fn shutdown(&self) -> Result<(), ExecutionError> {
        self.inner.shutdown().await
    }
}

#[tokio::test]
async fn automatic_read_receipt_is_not_restored_after_a_failed_edit() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    std::fs::write(&path, "same\nsame\nother\n").unwrap();
    let inner = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let environment = ReadOnce::new(inner.clone());
    let tools = builtins();
    let edit = tools
        .iter()
        .find(|tool| tool.definition().name == "edit")
        .unwrap();
    let cancel = CancellationToken::new();
    let arguments = json!({"path":"file","old_text":"same","new_text":"changed"});

    // The internal read succeeds, but the ambiguous edit fails. The automatic
    // receipt must not return to the book.
    let error = edit
        .execute(arguments.clone(), &environment, cancel.clone())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("exactly once"), "{error}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "same\nsame\nother\n"
    );

    // If the automatic receipt had been restored, this call would skip the
    // internal read and fail with the same ambiguity error instead.
    let error = edit
        .execute(arguments, &environment, cancel)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("automatic read failed"), "{error}");
    assert!(error.contains("no further reads"), "{error}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "same\nsame\nother\n"
    );

    inner.shutdown().await.unwrap();
}

#[tokio::test]
async fn file_changed_after_internal_read_rejects_stale_version() {
    const ORIGINAL: &str = "original one\noriginal two\noriginal three\n";
    const REPLACEMENT: &str = "replacement one\nreplacement two\nreplacement three\n";

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    std::fs::write(&path, ORIGINAL).unwrap();
    let inner = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let environment = MutateAfterRead {
        inner: inner.clone(),
        path: path.clone(),
        replacement: REPLACEMENT,
    };
    let tools = builtins();
    let edit = tools
        .iter()
        .find(|tool| tool.definition().name == "edit")
        .unwrap();

    let error = edit
        .execute(
            json!({"path":"file","old_text":"original one","new_text":"changed"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("file version changed"), "{error}");
    let contents = std::fs::read_to_string(&path).unwrap();
    assert_eq!(contents, REPLACEMENT);
    assert!(contents.contains("replacement one"), "{contents}");
    assert!(!contents.contains("original one"), "{contents}");

    inner.shutdown().await.unwrap();
}

#[tokio::test]
async fn empty_file_edit_without_prior_read_is_safe() {
    let fixture = Fixture::new("").await;
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"","new_text":"created\n"}),
        )
        .await
        .unwrap();
    assert_eq!(fixture.contents(), "created\n");
    fixture.close().await;
}
