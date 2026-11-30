//! Offline preparation and configuration microbenchmarks. No providers or tools.
use serde_json::json;
use spore_models::{Message, Request};
use std::{
    hint::black_box,
    time::{Duration, Instant},
};

fn measure(label: &str, mut run: impl FnMut()) {
    for _ in 0..3 {
        run();
    }
    let mut times = Vec::new();
    for _ in 0..15 {
        let start = Instant::now();
        run();
        times.push(start.elapsed());
    }
    times.sort_unstable();
    let ms = |time: Duration| time.as_secs_f64() * 1000.0;
    println!(
        "{label} samples=15 median_ms={:.3} p95_ms={:.3}",
        ms(times[7]),
        ms(times[14])
    );
}

fn records(bytes: usize, checkpoint: bool) -> Vec<serde_json::Value> {
    let mut records = vec![json!({"type":"session","page_context_version":1})];
    let text = "x".repeat(8192);
    for index in 0..bytes.div_ceil(text.len()) {
        let message = if index % 2 == 0 {
            Message::user(&text)
        } else {
            Message::assistant_text(&text)
        };
        records.push(json!({"type":"message","message":message}));
    }
    if checkpoint {
        let through = records.len() as u64 - 1;
        let active_from = records.len() as u64 + 1;
        records.push(json!({"type":"message","message":Message::user("Current task") }));
        records.push(json!({"type":"context_checkpoint","through":through,"active_from":active_from,"summary":"Preserve the original constraints."}));
    }
    records
}

#[test]
#[ignore = "manual release-mode context preparation benchmark"]
fn context_preparation_matrix() {
    for bytes in [32 * 1024, 1024 * 1024, 48 * 1024 * 1024] {
        for checkpoint in [false, true] {
            let records = records(bytes, checkpoint);
            let messages = spore_harness::pages::restore(&records).unwrap();
            let request = Request {
                system: "System".into(),
                messages,
                tools: Vec::new(),
                max_output_tokens: 100,
            };
            measure(
                &format!("restore bytes={bytes} checkpoint={checkpoint}"),
                || {
                    black_box(spore_harness::pages::restore(black_box(&records)).unwrap());
                },
            );
            measure(
                &format!("estimate bytes={bytes} checkpoint={checkpoint}"),
                || {
                    black_box(black_box(&request).estimated_tokens());
                },
            );
        }
    }
}

#[test]
#[ignore = "manual release-mode configuration benchmark"]
fn configuration_load_matrix() {
    let root = tempfile::tempdir().unwrap();
    for count in [1, 16, 32] {
        let path = root.path().join("config.yml");
        let mut text = String::from("backend: none\ndelegation_enabled: false\nread_only_roots:\n");
        for index in 0..count {
            text.push_str(&format!("  - /synthetic/reference-{index}\n"));
        }
        std::fs::write(&path, &text).unwrap();
        spore_harness::config::Config::load(&path).unwrap();
        measure(
            &format!("config_load bytes={} references={count}", text.len()),
            || {
                black_box(spore_harness::config::Config::load(black_box(&path)).unwrap());
            },
        );
    }
}
