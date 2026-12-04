use super::{adapters, runtime, telemetry};
use async_trait::async_trait;
use http_body_util::BodyExt;
use serde_json::json;
use spore_models::{ModelError, ModelEvent, ModelInfo, Provider, Reply, Request};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn private_root() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    root
}

struct FailedProvider;
#[async_trait]
impl Provider for FailedProvider {
    fn model(&self) -> ModelInfo {
        ModelInfo {
            id: "fixed-model".into(),
            context_tokens: 32000,
            output_tokens: 4096,
            tools: false,
        }
    }
    async fn stream(
        &self,
        _: Request,
        _: mpsc::Sender<ModelEvent>,
        _: CancellationToken,
    ) -> Result<Reply, ModelError> {
        Err(ModelError::Provider("secret provider payload".into()))
    }
}

#[tokio::test]
async fn streaming_logs_include_sanitized_errors_after_the_body_finishes() {
    let root = private_root();
    let _lease = runtime::Lease::acquire(root.path()).unwrap();
    let reports = runtime::Reports::new(root.path(), json!({"logs":[]})).unwrap();
    let provider: Arc<dyn Provider> = Arc::new(FailedProvider);
    let resolver: adapters::Resolver = Arc::new(move || Ok(provider.clone()));
    let handler = adapters::handler(Default::default(), resolver);
    let request = hyper::Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .body(())
        .unwrap();
    let record =
        telemetry::record(&request, &Some((reports, "openai/fixed-model".into()))).unwrap();
    let response = adapters::call(&handler, "/v1/chat/completions", json!({
        "model":"client-name", "messages":[{"role":"user","content":"secret prompt"}], "stream":true
    })).await;
    let response = telemetry::wrap(response, record);
    let before = runtime::report(root.path()).unwrap().unwrap();
    assert!(before["logs"][0]["status"].is_null());
    response.into_body().collect().await.unwrap();
    let report = runtime::report(root.path()).unwrap().unwrap();
    assert_eq!(report["logs"][0]["status"], 200);
    assert_eq!(report["logs"][0]["error"], "Provider request failed");
    assert!(report["logs"][0]["duration_ms"].is_number());
    assert!(!report.to_string().contains("secret"));
    assert!(!report.to_string().contains("client-name"));
}

#[test]
fn receipt_order_is_retained_and_evicted_calls_do_not_return_on_completion() {
    let root = private_root();
    let _lease = runtime::Lease::acquire(root.path()).unwrap();
    let reports = runtime::Reports::new(root.path(), json!({"logs":[]})).unwrap();
    let first = reports.begin("POST", "/v1/responses", "fixed");
    for _ in 0..31 {
        reports.begin("POST", "/v1/responses", "fixed");
    }
    reports.finish(first, 200, std::time::Instant::now(), None);
    let report = runtime::report(root.path()).unwrap().unwrap();
    let logs = report["logs"].as_array().unwrap();
    assert_eq!(logs.len(), 30);
    assert_eq!(logs[0]["id"], 3);
    assert_eq!(logs[29]["id"], 32);
    assert!(logs.iter().all(|entry| entry["status"].is_null()));
}

#[test]
fn ownership_rejects_symlinks_public_locks_and_releases_on_drop() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = private_root();
    let lease = runtime::Lease::acquire(root.path()).unwrap();
    assert!(runtime::Lease::acquire(root.path()).is_err());
    drop(lease);
    assert!(!runtime::running(root.path()).unwrap());
    let lock = root.path().join("auth/api-proxy/owner.lock");
    std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(runtime::Lease::acquire(root.path()).is_err());
    std::fs::remove_file(&lock).unwrap();
    let target = root.path().join("target");
    std::fs::write(&target, "unchanged").unwrap();
    symlink(&target, &lock).unwrap();
    assert!(runtime::Lease::acquire(root.path()).is_err());
    assert_eq!(std::fs::read_to_string(target).unwrap(), "unchanged");
}
