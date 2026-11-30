use serde_json::{Value, json};
use spore_policy::*;
use spore_tools::builtins;
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

struct Fixture {
    root: tempfile::TempDir,
    environment: std::sync::Arc<dyn ExecutionEnvironment>,
    tools: Vec<std::sync::Arc<dyn spore_agent::Tool>>,
    cancel: CancellationToken,
}

impl Fixture {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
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

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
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
async fn empty_file_read_receipt_allows_insertion_at_line_one() {
    let fixture = Fixture::new().await;
    std::fs::write(fixture.path("empty"), b"").unwrap();
    let output = fixture.call("read", json!({"path":"empty"})).await.unwrap();
    assert!(output.contains("Version: "));
    assert!(output.contains("Read-Range: 1-0"));
    fixture
        .call(
            "edit",
            json!({"path":"empty","old_text":"","new_text":"first\nsecond\n"}),
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(fixture.path("empty")).unwrap(),
        "first\nsecond\n"
    );
    let error = fixture
        .call(
            "edit",
            json!({"path":"empty","old_text":"","new_text":"again\n"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("empty old_text requires an empty file"),
        "{error}"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.path("empty")).unwrap(),
        "first\nsecond\n"
    );
    fixture.close().await;
}

#[tokio::test]
async fn empty_old_text_is_rejected_for_a_nonempty_file() {
    let fixture = Fixture::new().await;
    std::fs::write(fixture.path("file"), "existing\n").unwrap();
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    let error = fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"","new_text":"inserted\n"}),
        )
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("empty old_text requires an empty file"),
        "{error}"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.path("file")).unwrap(),
        "existing\n"
    );
    fixture.close().await;
}

#[tokio::test]
async fn failed_empty_old_text_keeps_receipt_for_a_corrected_retry() {
    let fixture = Fixture::new().await;
    std::fs::write(fixture.path("file"), "existing\n").unwrap();
    fixture.call("read", json!({"path":"file"})).await.unwrap();
    let error = fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"","new_text":"inserted\n"}),
        )
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("empty old_text requires an empty file"),
        "{error}"
    );
    fixture
        .call(
            "edit",
            json!({"path":"file","old_text":"existing","new_text":"replaced"}),
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(fixture.path("file")).unwrap(),
        "replaced\n"
    );
    fixture.close().await;
}

#[tokio::test]
async fn empty_file_edit_rejects_a_stale_receipt() {
    let fixture = Fixture::new().await;
    std::fs::write(fixture.path("empty"), b"").unwrap();
    fixture.call("read", json!({"path":"empty"})).await.unwrap();
    std::fs::write(fixture.path("empty"), "external\n").unwrap();
    let error = fixture
        .call(
            "edit",
            json!({"path":"empty","old_text":"","new_text":"inserted\n"}),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("file version changed"),
        "{error}"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.path("empty")).unwrap(),
        "external\n"
    );
    fixture.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn empty_file_edit_rejects_a_symlink_alias() {
    let fixture = Fixture::new().await;
    let target = fixture.path("target");
    std::fs::write(&target, b"").unwrap();
    std::os::unix::fs::symlink("target", fixture.path("alias")).unwrap();
    fixture.call("read", json!({"path":"alias"})).await.unwrap();
    let error = fixture
        .call(
            "edit",
            json!({"path":"alias","old_text":"","new_text":"inserted\n"}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("symlink"), "{error}");
    assert_eq!(std::fs::read(&target).unwrap(), b"");
    assert!(
        std::fs::symlink_metadata(fixture.path("alias"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    fixture.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn empty_file_edit_rejects_a_read_only_file_without_mutation() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new().await;
    let path = fixture.path("read-only");
    std::fs::write(&path, b"").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    fixture
        .call("read", json!({"path":"read-only"}))
        .await
        .unwrap();
    assert!(
        fixture
            .call(
                "edit",
                json!({"path":"read-only","old_text":"","new_text":"inserted\n"}),
            )
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"");
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o444
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    fixture.close().await;
}

#[tokio::test]
async fn write_empty_content_to_an_existing_empty_file_succeeds() {
    let fixture = Fixture::new().await;
    std::fs::write(fixture.path("empty"), b"").unwrap();
    fixture
        .call("write", json!({"path":"empty","content":""}))
        .await
        .unwrap();
    assert_eq!(std::fs::read(fixture.path("empty")).unwrap(), b"");
    fixture.close().await;
}

#[tokio::test]
async fn write_empty_content_truncates_a_nonempty_file() {
    let fixture = Fixture::new().await;
    std::fs::write(fixture.path("file"), "content\n").unwrap();
    fixture
        .call("write", json!({"path":"file","content":""}))
        .await
        .unwrap();
    assert_eq!(std::fs::read(fixture.path("file")).unwrap(), b"");
    fixture.close().await;
}

#[tokio::test]
async fn write_nonempty_content_fills_an_empty_file() {
    let fixture = Fixture::new().await;
    std::fs::write(fixture.path("empty"), b"").unwrap();
    fixture
        .call("write", json!({"path":"empty","content":"replacement\n"}))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(fixture.path("empty")).unwrap(),
        "replacement\n"
    );
    fixture.close().await;
}
