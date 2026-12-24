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
    let record = telemetry::record(
        &request,
        &Some((reports.clone(), "openai/fixed-model".into())),
    )
    .unwrap();
    reports.flush();
    let response = adapters::call(&handler, "/v1/chat/completions", json!({
        "model":"client-name", "messages":[{"role":"user","content":"secret prompt"}], "stream":true
    })).await;
    let response = telemetry::wrap(response, record);
    let before = runtime::report(root.path()).unwrap().unwrap();
    assert!(before["logs"][0]["status"].is_null());
    response.into_body().collect().await.unwrap();
    reports.flush();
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
    reports.flush();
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

#[test]
fn blocked_writer_does_not_delay_the_request() {
    use std::time::{Duration, Instant};

    let root = private_root();
    let _lease = runtime::Lease::acquire(root.path()).unwrap();
    let writer: runtime::Writer = Arc::new(|_, _| {
        std::thread::sleep(Duration::from_millis(10));
        Ok(())
    });
    let reports = runtime::Reports::with_writer(root.path(), json!({"logs":[]}), writer).unwrap();
    let started = Instant::now();
    reports.begin("POST", "/v1/responses", "fixed");
    assert!(started.elapsed() < Duration::from_millis(5));
}

#[test]
fn a_burst_of_requests_does_not_wait_on_a_slow_writer() {
    use std::sync::{Arc as Shared, Condvar, Mutex};
    use std::time::{Duration, Instant};

    let root = private_root();
    let _lease = runtime::Lease::acquire(root.path()).unwrap();
    // The constructor writes once before the worker starts. Later writes block
    // until the burst finishes, so the test proves that requests do not wait on
    // the writer without depending on a total wall-clock bound.
    let calls = Shared::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = Shared::new((Mutex::new((false, false)), Condvar::new()));
    let writer_calls = calls.clone();
    let writer_gate = gate.clone();
    let writer: runtime::Writer = Arc::new(move |_, _| {
        if writer_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            return Ok(());
        }
        let (lock, ready) = &*writer_gate;
        let mut state = lock.lock().unwrap();
        state.0 = true;
        ready.notify_all();
        while !state.1 {
            state = ready.wait(state).unwrap();
        }
        Ok(())
    });
    let reports =
        runtime::Reports::with_writer(root.path(), json!({ "logs": [] }), writer).unwrap();
    let first = Instant::now();
    reports.begin("POST", "/v1/responses", "fixed");
    assert!(first.elapsed() < Duration::from_millis(50));
    let (lock, ready) = &*gate;
    let mut state = lock.lock().unwrap();
    while !state.0 {
        let (next, timeout) = ready.wait_timeout(state, Duration::from_secs(1)).unwrap();
        assert!(!timeout.timed_out(), "the report writer did not start");
        state = next;
    }
    drop(state);
    for _ in 1..100 {
        let one = Instant::now();
        reports.begin("POST", "/v1/responses", "fixed");
        assert!(one.elapsed() < Duration::from_millis(50));
    }
    let (lock, ready) = &*gate;
    lock.lock().unwrap().1 = true;
    ready.notify_all();
}

#[test]
fn a_blocked_writer_reports_a_storage_error_and_requests_continue() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let root = private_root();
    let _lease = runtime::Lease::acquire(root.path()).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let failed = calls.clone();
    let writer: runtime::Writer = Arc::new(move |_, _| {
        if failed.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(())
        } else {
            Err(std::io::Error::other("disk full"))
        }
    });
    let reports = runtime::Reports::with_writer(root.path(), json!({"logs":[]}), writer).unwrap();
    reports.begin("POST", "/v1/responses", "fixed");
    reports.flush();
    assert_eq!(
        reports.snapshot()["log_error"],
        "Proxy log storage is unavailable"
    );
    reports.finish(1, 200, std::time::Instant::now(), None);
    reports.flush();
}

#[test]
fn interrupted_response_records_499_and_the_interrupted_text() {
    let root = private_root();
    let _lease = runtime::Lease::acquire(root.path()).unwrap();
    let reports = runtime::Reports::new(root.path(), json!({"logs":[]})).unwrap();
    let request = hyper::Request::builder()
        .method("POST")
        .uri("/v1/responses")
        .body(())
        .unwrap();
    let record = telemetry::record(&request, &Some((reports.clone(), "fixed".into()))).unwrap();
    drop(record);
    reports.flush();
    let report = runtime::report(root.path()).unwrap().unwrap();
    assert_eq!(report["logs"][0]["status"], 499);
    assert_eq!(
        report["logs"][0]["error"],
        "Response interrupted before completion"
    );
}

#[test]
fn begin_and_finish_rows_keep_request_order() {
    let root = private_root();
    let _lease = runtime::Lease::acquire(root.path()).unwrap();
    let reports = runtime::Reports::new(root.path(), json!({"logs":[]})).unwrap();
    let first = reports.begin("POST", "/v1/responses", "fixed");
    let second = reports.begin("POST", "/v1/chat/completions", "fixed");
    reports.finish(second, 201, std::time::Instant::now(), None);
    reports.finish(first, 200, std::time::Instant::now(), None);
    reports.flush();
    let report = runtime::report(root.path()).unwrap().unwrap();
    let logs = report["logs"].as_array().unwrap();
    assert_eq!(logs[0]["id"], first);
    assert_eq!(logs[1]["id"], second);
    assert_eq!(logs[0]["status"], 200);
    assert_eq!(logs[1]["status"], 201);
}

#[test]
fn shutdown_flushes_the_last_state() {
    let root = private_root();
    let _lease = runtime::Lease::acquire(root.path()).unwrap();
    let reports = runtime::Reports::new(root.path(), json!({"logs":[]})).unwrap();
    let id = reports.begin("POST", "/v1/responses", "fixed");
    reports.finish(id, 202, std::time::Instant::now(), None);
    drop(reports);
    let report = runtime::report(root.path()).unwrap().unwrap();
    assert_eq!(report["logs"][0]["status"], 202);
}

#[test]
fn status_file_uses_private_mode_and_replaces_a_symlink() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let root = private_root();
    let _lease = runtime::Lease::acquire(root.path()).unwrap();
    let reports = runtime::Reports::new(root.path(), json!({"logs":[]})).unwrap();
    let status = root.path().join("auth/api-proxy/status.json");
    assert_eq!(
        std::fs::metadata(&status).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let target = root.path().join("target.json");
    std::fs::write(&target, "unchanged").unwrap();
    std::fs::remove_file(&status).unwrap();
    symlink(&target, &status).unwrap();
    reports.begin("POST", "/v1/responses", "fixed");
    reports.flush();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "unchanged");
    assert!(
        !std::fs::symlink_metadata(&status)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::metadata(&status).unwrap().permissions().mode() & 0o777,
        0o600
    );
}
