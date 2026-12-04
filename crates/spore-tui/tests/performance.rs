//! Offline transcript frame timings. Run with:
//! cargo test -p spore-tui --release --locked --offline --test performance -- --ignored --nocapture
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_protocol::{Event, EventKind};
use spore_tui::{ClientState, Editor, Entry};
use std::{
    fmt::Write,
    hint::black_box,
    time::{Duration, Instant},
};

const SAMPLES: usize = 30;
const WARMUP: usize = 5;

fn fixture(lines: usize) -> ClientState {
    let mut state = ClientState::default();
    state.snapshot = json!({"workspace":"/benchmark", "session":"synthetic"});
    for block in 0..lines.div_ceil(50) {
        let mut text = String::new();
        for line in block * 50..((block + 1) * 50).min(lines) {
            writeln!(text, "Line {line:05}: **status** and `identifier` with Unicode é界🦀 and a repeatable rendering payload.").unwrap();
        }
        state.entries.push(Entry {
            role: "assistant".into(),
            text,
            turn: None,
            tool_id: None,
            images: Vec::new(),
        });
    }
    state
}

fn event(state: &mut ClientState, sequence: u64, kind: EventKind) {
    state
        .apply(Event {
            sequence,
            turn_id: Some("stream".into()),
            kind,
        })
        .unwrap();
}

fn run_case(lines: usize, older: bool, growing: bool) {
    let mut state = fixture(lines);
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    let editor = Editor::default();
    let mut sequence = 1;
    event(&mut state, sequence, EventKind::TurnStarted);
    let mut samples = Vec::with_capacity(SAMPLES);
    for iteration in 0..WARMUP + SAMPLES {
        if growing {
            sequence += 1;
            // Event application is outside frame timing. Each redraw must still
            // rebuild invalidated transcript caches and wrap the changed block.
            event(
                &mut state,
                sequence,
                EventKind::TextDelta {
                    text: "Streamed delta with `code` and Unicode 界.\n".into(),
                },
            );
        }
        let started = Instant::now();
        terminal
            .draw(|frame| {
                spore_tui::ui::draw(frame, &state, &editor, if older { u16::MAX } else { 0 });
            })
            .unwrap();
        let elapsed = started.elapsed();
        black_box(terminal.backend().buffer());
        if iteration >= WARMUP {
            samples.push(elapsed);
        }
    }
    let cache = state.blocks.cache_usage();
    assert!(cache.render_bytes <= spore_tui::sections::RENDER_CACHE_BYTES);
    println!(
        "cache_usage lines={lines} view={} render_entries={} render_bytes={} layout_entries={} layout_bytes={}",
        if older { "older" } else { "latest" },
        cache.render_entries,
        cache.render_bytes,
        cache.layout_entries,
        cache.layout_bytes
    );
    samples.sort_unstable();
    let ms = |value: Duration| value.as_secs_f64() * 1000.0;
    let p95 = samples[(samples.len() * 95).div_ceil(100) - 1];
    println!(
        "tui_frame lines={lines:5} view={:6} content={:9} samples={SAMPLES} median_ms={:.3} p95_ms={:.3} min_ms={:.3} max_ms={:.3}",
        if older { "older" } else { "latest" },
        if growing { "streaming" } else { "unchanged" },
        ms(samples[samples.len() / 2]),
        ms(p95),
        ms(samples[0]),
        ms(*samples.last().unwrap())
    );
}

#[test]
#[ignore = "manual release-mode cache retention benchmark"]
fn render_cache_retention_under_pressure() {
    use spore_tui::sections::{Blocks, Kind, RENDER_CACHE_BYTES, Section, blocks};
    let sections: Vec<_> = (0..160)
        .map(|index| Section {
            kind: Kind::Assistant,
            text: format!(
                "Block {index}\n{}",
                "**bold** and `code` with a repeatable payload.\n".repeat(1024)
            ),
            images: Vec::new(),
        })
        .collect();
    let blocks = blocks(&sections);
    let renderer = Blocks::default();
    let started = Instant::now();
    for block in &blocks {
        black_box(renderer.render(block, 120, true, true, false, None, None, false));
        assert!(renderer.cache_usage().render_bytes <= RENDER_CACHE_BYTES);
    }
    let elapsed = started.elapsed();
    let usage = renderer.cache_usage();
    assert!(
        usage.render_entries < 128,
        "the byte cap, not just the entry cap, must cause eviction"
    );
    println!(
        "cache_pressure blocks={} retained_entries={} accounted_bytes={} budget_bytes={} total_ms={:.3}",
        blocks.len(),
        usage.render_entries,
        usage.render_bytes,
        RENDER_CACHE_BYTES,
        elapsed.as_secs_f64() * 1000.0
    );
}

#[test]
#[ignore = "manual release-mode transcript benchmark"]
fn transcript_frame_matrix() {
    if cfg!(debug_assertions) {
        eprintln!("WARNING: debug build; use --release for meaningful timings");
    }
    println!(
        "Synthetic TUI: 120x40, 50 lines/block, warmup={WARMUP}, samples={SAMPLES}; no provider or terminal-emulator I/O"
    );
    for lines in [100, 1_000, 10_000] {
        for older in [false, true] {
            for growing in [false, true] {
                run_case(lines, older, growing);
            }
        }
    }
}

/// Key-to-frame latency for composer typing. Run with:
/// `cargo test -p spore-tui --release --locked --offline --test performance -- --ignored --nocapture typing`
/// The approved target is p95 at or below 32 ms in a controlled local release
/// run. This measures a TestBackend frame, not terminal output or SSH latency.
#[test]
#[ignore = "manual release-mode composer latency benchmark"]
fn composer_typing_latency() {
    if cfg!(debug_assertions) {
        eprintln!("WARNING: debug build; use --release for meaningful timings");
    }
    println!(
        "Composer typing: 120x40 TestBackend, warmup={WARMUP}, samples={SAMPLES}; edit plus one draw per sample"
    );
    for (kind, text) in [
        ("words", "word ".repeat(12_000)),
        ("unbroken", "x".repeat(60_000)),
    ] {
        let mut editor = Editor::default();
        // Type the fixture instead of pasting it: a long paste becomes a short
        // marker, which would measure an empty composer.
        for character in text.chars() {
            editor.insert(character);
        }
        assert_eq!(editor.text().chars().count(), text.chars().count());
        let state = ClientState::default();
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        let mut samples = Vec::with_capacity(SAMPLES);
        let mut next = 'a';
        for iteration in 0..WARMUP + SAMPLES {
            editor.backspace();
            editor.insert(next);
            next = if next == 'a' { 'b' } else { 'a' };
            let started = Instant::now();
            terminal
                .draw(|frame| spore_tui::ui::draw(frame, &state, &editor, 0))
                .unwrap();
            let elapsed = started.elapsed();
            black_box(terminal.backend().buffer());
            if iteration >= WARMUP {
                samples.push(elapsed);
            }
        }
        samples.sort_unstable();
        let p50 = samples[samples.len() / 2].as_secs_f64() * 1000.0;
        let p95 = samples[(samples.len() * 95).div_ceil(100) - 1].as_secs_f64() * 1000.0;
        let max = samples.last().unwrap().as_secs_f64() * 1000.0;
        println!(
            "composer_typing kind={kind:8} chars={:5} samples={SAMPLES} p50_ms={p50:.3} p95_ms={p95:.3} max_ms={max:.3} target_p95_ms=32.000",
            editor.text().chars().count()
        );
        assert!(p95 <= 32.0, "p95 {p95:.3} ms exceeds the 32 ms target");
    }
}

/// One growing block and a long selected page. Run with:
/// `cargo test -p spore-tui --release --locked --offline --test performance -- --ignored --nocapture single_block`
/// No optimization follows from the report unless these numbers justify it.
#[test]
#[ignore = "manual release-mode transcript growth benchmark"]
fn transcript_single_block_latency() {
    if cfg!(debug_assertions) {
        eprintln!("WARNING: debug build; use --release for meaningful timings");
    }
    let mut state = ClientState::default();
    state.snapshot = json!({"workspace": "/benchmark", "session": "synthetic"});
    state.entries.push(Entry {
        role: "assistant".into(),
        text: "start\n".into(),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    });
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    let editor = Editor::default();
    let mut sequence = 1;
    event(&mut state, sequence, EventKind::TurnStarted);
    let mut samples = Vec::with_capacity(SAMPLES);
    for iteration in 0..WARMUP + 2_000 {
        sequence += 1;
        // One block grows for the whole run; nothing else changes.
        event(
            &mut state,
            sequence,
            EventKind::TextDelta {
                text: format!("growing line {iteration} with `code` and Unicode 界\n"),
            },
        );
        if iteration < WARMUP {
            continue;
        }
        let started = Instant::now();
        terminal
            .draw(|frame| spore_tui::ui::draw(frame, &state, &editor, 0))
            .unwrap();
        let elapsed = started.elapsed();
        black_box(terminal.backend().buffer());
        if iteration % 500 == 0 {
            let cache = state.blocks.cache_usage();
            println!(
                "single_block iteration={iteration:4} line_rows={} render_entries={} render_bytes={} layout_entries={} layout_bytes={} frame_ms={:.3}",
                state
                    .entries
                    .iter()
                    .map(|entry| entry.text.lines().count())
                    .sum::<usize>(),
                cache.render_entries,
                cache.render_bytes,
                cache.layout_entries,
                cache.layout_bytes,
                elapsed.as_secs_f64() * 1000.0
            );
        }
        samples.push(elapsed);
    }
    samples.sort_unstable();
    let p50 = samples[samples.len() / 2].as_secs_f64() * 1000.0;
    let p95 = samples[(samples.len() * 95).div_ceil(100) - 1].as_secs_f64() * 1000.0;
    let max = samples.last().unwrap().as_secs_f64() * 1000.0;
    println!(
        "single_block summary samples={} p50_ms={p50:.3} p95_ms={p95:.3} max_ms={max:.3}",
        samples.len()
    );
}
