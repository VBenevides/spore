//! Reproducible timings for the built-in tool paths.
//!
//! Run manually in release mode so the numbers are comparable:
//!
//! ```text
//! cargo test -p spore-tools --release --locked --offline --test performance -- --ignored --nocapture
//! ```
//!
//! The benchmark uses only the direct backend and temporary files. It reports
//! medians for read, write, verified edit, bounded search, AST search, the bash
//! render path, output reduction, and a real shell start. Timings are a local
//! before/after signal, not a portable performance claim.

use serde_json::json;
use spore_policy::{ExecutionOutput, ExecutionProfile, fake::FakeEnvironment, select_backend};
use spore_tools::builtins;
use std::{
    fmt::Write as _,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const LARGE_LINES: usize = 24_000;

fn median(samples: &mut [Duration]) -> Duration {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

fn report(name: &str, samples: &mut [Duration], work: &str) {
    let median = median(samples);
    let min = samples.first().copied().unwrap_or_default();
    let max = samples.last().copied().unwrap_or_default();
    println!(
        "{name:<44} median {:>9.3} ms  min {:>9.3} ms  max {:>9.3} ms  {work}",
        median.as_secs_f64() * 1_000.0,
        min.as_secs_f64() * 1_000.0,
        max.as_secs_f64() * 1_000.0,
    );
}

fn large_text() -> String {
    let mut text = String::with_capacity(LARGE_LINES * 40 + 32);
    for index in 0..LARGE_LINES {
        writeln!(text, "line {index:05} alpha beta gamma delta epsilon").unwrap();
    }
    text.push_str("unique EDIT-MARKER payload\n");
    text
}

fn tool<'a>(
    tools: &'a [std::sync::Arc<dyn spore_agent::Tool>],
    name: &str,
) -> &'a dyn spore_agent::Tool {
    tools
        .iter()
        .find(|tool| tool.definition().name == name)
        .map(|tool| tool.as_ref())
        .unwrap()
}

async fn run_file_benchmarks() {
    let root = tempfile::tempdir().unwrap();
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let tools = builtins();
    let read = tool(&tools, "read");
    let write = tool(&tools, "write");
    let edit = tool(&tools, "edit");
    let cancel = CancellationToken::new();
    let large = large_text();

    write
        .execute(
            json!({"path":"large.txt","content":large}),
            environment.as_ref(),
            cancel.clone(),
        )
        .await
        .unwrap();

    let mut samples = Vec::new();
    for _ in 0..20 {
        let started = Instant::now();
        read.execute(
            json!({"path":"large.txt"}),
            environment.as_ref(),
            cancel.clone(),
        )
        .await
        .unwrap();
        samples.push(started.elapsed());
    }
    report(
        "read full 760 KiB (hash + 32 KiB body)",
        &mut samples,
        &format!("{LARGE_LINES} lines"),
    );

    let mut samples = Vec::new();
    for _ in 0..40 {
        let started = Instant::now();
        read.execute(
            json!({"path":"large.txt","offset":20000,"limit":50}),
            environment.as_ref(),
            cancel.clone(),
        )
        .await
        .unwrap();
        samples.push(started.elapsed());
    }
    report(
        "read tail slice (hash full file)",
        &mut samples,
        "offset 20000, 50 lines",
    );

    let mut samples = Vec::new();
    for _ in 0..10 {
        let started = Instant::now();
        write
            .execute(
                json!({"path":"large.txt","content":large}),
                environment.as_ref(),
                cancel.clone(),
            )
            .await
            .unwrap();
        samples.push(started.elapsed());
    }
    report(
        "write 760 KiB over existing file",
        &mut samples,
        "truncate + create paths",
    );

    let mut samples = Vec::new();
    for _ in 0..10 {
        write
            .execute(
                json!({"path":"large.txt","content":large}),
                environment.as_ref(),
                cancel.clone(),
            )
            .await
            .unwrap();
        let started = Instant::now();
        write
            .execute(
                json!({"path":"large.txt","content":""}),
                environment.as_ref(),
                cancel.clone(),
            )
            .await
            .unwrap();
        samples.push(started.elapsed());
    }
    report(
        "write empty string over 760 KiB file",
        &mut samples,
        "truncate semantics",
    );

    write
        .execute(
            json!({"path":"large.txt","content":large}),
            environment.as_ref(),
            cancel.clone(),
        )
        .await
        .unwrap();
    let mut samples = Vec::new();
    for _ in 0..10 {
        read.execute(
            json!({"path":"large.txt","offset":LARGE_LINES,"limit":50}),
            environment.as_ref(),
            cancel.clone(),
        )
        .await
        .unwrap();
        let started = Instant::now();
        edit.execute(
            json!({"path":"large.txt","old_text":"EDIT-MARKER","new_text":"EDIT-MARKER"}),
            environment.as_ref(),
            cancel.clone(),
        )
        .await
        .unwrap();
        samples.push(started.elapsed());
    }
    report(
        "verified edit in 760 KiB file",
        &mut samples,
        "read, lock, double read, rewrite",
    );

    environment.shutdown().await.unwrap();
}

async fn run_search_benchmark() {
    let root = tempfile::tempdir().unwrap();
    for file in 0..200 {
        let mut text = String::with_capacity(4_000);
        for line in 0..100 {
            writeln!(text, "file {file:03} line {line:03} alpha beta gamma delta").unwrap();
        }
        if file == 199 {
            text.push_str("the only needle in this tree\n");
        }
        std::fs::write(root.path().join(format!("file-{file:03}.txt")), text).unwrap();
    }
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let tools = builtins();
    let search = tool(&tools, "search");
    let cancel = CancellationToken::new();
    let mut samples = Vec::new();
    for _ in 0..5 {
        let started = Instant::now();
        let result = search
            .execute(
                json!({"path":".","query":"needle","kind":"text"}),
                environment.as_ref(),
                cancel.clone(),
            )
            .await
            .unwrap();
        assert!(result.contains("needle"));
        samples.push(started.elapsed());
    }
    report(
        "search 200 files / 800 KiB",
        &mut samples,
        "one match in the last file",
    );
    environment.shutdown().await.unwrap();
}

async fn run_ast_search_benchmark() {
    let root = tempfile::tempdir().unwrap();
    for file in 0..40 {
        let mut text = String::new();
        // Keep the streamed ast-grep output below the 48 KiB visible capture
        // limit; larger fixtures would report a false truncation failure.
        for function in 0..2 {
            writeln!(
                text,
                "fn function_{file}_{function}() {{ let value = {function}; println!(\"{{value}}\"); }}"
            )
            .unwrap();
        }
        std::fs::write(root.path().join(format!("file-{file:02}.rs")), text).unwrap();
    }
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let tools = builtins();
    let ast_search = tool(&tools, "ast_search");
    let cancel = CancellationToken::new();
    let mut samples = Vec::new();
    for _ in 0..3 {
        let started = Instant::now();
        let result = ast_search
            .execute(
                json!({"path":".","pattern":"println!($ARG)","language":"rust","limit":50}),
                environment.as_ref(),
                cancel.clone(),
            )
            .await
            .unwrap();
        assert!(result.contains("matches"));
        samples.push(started.elapsed());
    }
    report(
        "ast_search 40 files / 80 calls",
        &mut samples,
        "parser scan + pattern scan",
    );
    environment.shutdown().await.unwrap();
}

async fn run_bash_and_rendering_benchmarks() {
    let bash = builtins()
        .into_iter()
        .find(|tool| tool.definition().name == "bash")
        .unwrap();
    let environment = FakeEnvironment::with_outputs(
        (0..10)
            .map(|_| ExecutionOutput {
                stdout: String::new(),
                stderr: String::new(),
                exit_code: 0,
                truncated: false,
            })
            .collect(),
    );
    let mut samples = Vec::new();
    for _ in 0..10 {
        let started = Instant::now();
        bash.execute(
            json!({"command":"printf rendered"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        samples.push(started.elapsed());
    }
    report(
        "bash render path (fixture output)",
        &mut samples,
        "argument lowering and output formatting",
    );

    let large = "x".repeat(200_000);
    let mut samples = Vec::new();
    for _ in 0..20 {
        let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
            stdout: large.clone(),
            stderr: "e".repeat(20_000),
            exit_code: 0,
            truncated: false,
        }]);
        let started = Instant::now();
        bash.execute(
            json!({"command":"printf large"}),
            &environment,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        samples.push(started.elapsed());
    }
    report(
        "bash preview 200 KiB stdout + 20 KiB stderr",
        &mut samples,
        "bounded preview copies",
    );

    let root = tempfile::tempdir().unwrap();
    let real = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let tools = builtins();
    let bash = tool(&tools, "bash");
    let mut samples = Vec::new();
    for _ in 0..10 {
        let started = Instant::now();
        bash.execute(
            json!({"command":"printf shell"}),
            real.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        samples.push(started.elapsed());
    }
    report(
        "bash /bin/sh start through none backend",
        &mut samples,
        "spawn, capture, render",
    );

    let reduced = (0..1_500)
        .map(|index| format!("test suite::case_{index:04} ... ok\n"))
        .collect::<String>()
        + "test result: ok. 1500 passed; 0 failed\n";
    let mut samples = Vec::new();
    for _ in 0..10 {
        let environment = FakeEnvironment::with_outputs(vec![ExecutionOutput {
            stdout: reduced.clone(),
            stderr: String::new(),
            exit_code: 0,
            truncated: false,
        }]);
        let started = Instant::now();
        let output = bash
            .execute(
                json!({"command":"cargo test","reduce_output":true}),
                &environment,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        samples.push(started.elapsed());
        if let Some(reference) = output
            .split("Private raw capture: ")
            .nth(1)
            .and_then(|text| text.split(". Retained").next())
            && let Some(directory) = std::path::Path::new(reference).parent()
        {
            std::fs::remove_dir_all(directory).unwrap();
        }
    }
    report(
        "output reduction 1,500 passing lines",
        &mut samples,
        "classify, reduce, private capture",
    );
    real.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "manual performance benchmark; run with --ignored --nocapture"]
async fn builtin_tool_performance_matrix() {
    println!(
        "spore-tools performance matrix (release recommended), {} CPUs",
        std::thread::available_parallelism().map_or(1, |value| value.get())
    );
    run_file_benchmarks().await;
    run_search_benchmark().await;
    run_ast_search_benchmark().await;
    run_bash_and_rendering_benchmarks().await;
}
