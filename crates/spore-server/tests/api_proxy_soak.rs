//! Manual API proxy soak. Run with:
//! `cargo test -p spore-server --test api_proxy_soak -- --ignored --nocapture`

use serde_json::json;
use spore_server::api_proxy::{self, Handler, Key, Limits, Listener};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

fn process_metric(name: &str) -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    text.lines().find_map(|line| {
        line.strip_prefix(name)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse().ok())
    })
}

fn descriptor_count() -> Option<usize> {
    std::fs::read_dir("/proc/self/fd")
        .ok()
        .map(|items| items.count())
}

fn p95(samples: &mut [Duration]) -> Duration {
    samples.sort_unstable();
    let index = (samples.len() * 95).div_ceil(100).saturating_sub(1);
    samples[index]
}

async fn one_round(root: &std::path::Path, token: &str, count: usize) -> (Duration, u64, usize) {
    let handler: Handler = Arc::new(|_, _, _| {
        Box::pin(async { api_proxy::json_response(hyper::StatusCode::OK, json!({"ok":true})) })
    });
    let key = Key::load_or_create(root).unwrap();
    let listener = Listener::start(0, key, handler, Limits::default())
        .await
        .unwrap();
    let url = format!("http://127.0.0.1:{}/v1/messages", listener.port());
    let client = reqwest::Client::new();
    let baseline_fds = descriptor_count().unwrap_or(0);
    let mut samples = Vec::with_capacity(count);
    for _ in 0..count {
        let started = Instant::now();
        let response = client
            .post(&url)
            .bearer_auth(token)
            .json(&json!({"model":"test","messages":[]}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let _ = response.bytes().await.unwrap();
        samples.push(started.elapsed());
    }
    let p95 = p95(&mut samples);
    let rss = process_metric("VmHWM:").unwrap_or(0);
    let fds = descriptor_count().unwrap_or(0);
    assert!(
        fds <= baseline_fds + 8,
        "descriptor growth: baseline={baseline_fds} final={fds}"
    );
    listener.stop().await;
    (p95, rss, fds)
}

#[tokio::test]
#[ignore = "manual API proxy soak at 1, 10, and 100 requests"]
async fn api_proxy_soak_records_latency_memory_and_descriptors() {
    let root = tempfile::tempdir().unwrap();
    let key = Key::load_or_create(root.path()).unwrap();
    let token = std::fs::read_to_string(Key::path(root.path())).unwrap();
    drop(key);
    for count in [1, 10, 100] {
        let (p95, rss, fds) = one_round(root.path(), token.trim(), count).await;
        println!(
            "api_proxy_soak count={count} p95_ms={:.3} rss_kb={rss} fds={fds}",
            p95.as_secs_f64() * 1000.0
        );
    }
}
