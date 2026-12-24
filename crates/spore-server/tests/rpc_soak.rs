//! Manual JSON-RPC server soak. Run with:
//! `cargo test -p spore-server --test rpc_soak -- --ignored --nocapture`

use serde_json::{Value, json};
use std::{
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
};

fn metric(pid: u32, name: &str) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    text.lines().find_map(|line| {
        line.strip_prefix(name)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse().ok())
    })
}

fn descriptors(pid: u32) -> Option<usize> {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .ok()
        .map(|items| items.count())
}

fn p95(samples: &mut [Duration]) -> Duration {
    samples.sort_unstable();
    let index = (samples.len() * 95).div_ceil(100).saturating_sub(1);
    samples[index]
}

async fn request(
    input: &mut tokio::process::ChildStdin,
    output: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    request: &Value,
) -> Value {
    input
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let line = tokio::time::timeout(Duration::from_secs(5), output.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        if response["id"] == request["id"] {
            return response;
        }
    }
}

async fn start(root: &std::path::Path) -> Child {
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    let script = root.join("script.json");
    std::fs::write(&script, "[]").unwrap();
    Command::new(env!("CARGO_BIN_EXE_spore-server"))
        .args(["--backend", "none", "--no-delegate", "--workspace"])
        .arg(&work)
        .arg("--state-dir")
        .arg(root.join("state"))
        .arg("--script")
        .arg(&script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

async fn one_round(count: usize) -> (Duration, u64, usize) {
    let root = tempfile::tempdir().unwrap();
    let mut child = start(root.path()).await;
    let pid = child.id().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    let initialized = request(
        &mut input,
        &mut output,
        &json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{"version":1}}),
    )
    .await;
    assert!(initialized.get("result").is_some(), "{initialized}");
    let baseline_fds = descriptors(pid).unwrap_or(0);
    let mut samples = Vec::with_capacity(count);
    for index in 0..count {
        let id = format!("state-{index}");
        let started = Instant::now();
        let response = request(
            &mut input,
            &mut output,
            &json!({"jsonrpc":"2.0","id":id,"method":"state"}),
        )
        .await;
        assert!(response.get("result").is_some(), "{response}");
        samples.push(started.elapsed());
    }
    let rss = metric(pid, "VmHWM:").unwrap_or(0);
    let fds = descriptors(pid).unwrap_or(0);
    assert!(
        fds <= baseline_fds + 8,
        "descriptor growth: baseline={baseline_fds} final={fds}"
    );
    let stopped = request(
        &mut input,
        &mut output,
        &json!({"jsonrpc":"2.0","id":"shutdown","method":"shutdown"}),
    )
    .await;
    assert!(stopped.get("result").is_some(), "{stopped}");
    drop(input);
    assert!(child.wait().await.unwrap().success());
    (p95(&mut samples), rss, fds)
}

#[tokio::test]
#[ignore = "manual JSON-RPC soak at 1, 10, and 100 requests"]
async fn rpc_soak_records_latency_memory_and_descriptors() {
    for count in [1, 10, 100] {
        let (p95, rss, fds) = one_round(count).await;
        println!(
            "rpc_soak count={count} p95_ms={:.3} rss_kb={rss} fds={fds}",
            p95.as_secs_f64() * 1000.0
        );
    }
}
