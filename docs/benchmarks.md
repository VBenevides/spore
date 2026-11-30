# Offline coding-contract benchmark

Run the reproducible offline fixture suite:

```text
python -B scripts/coding_benchmark.py --output .agent-work/benchmarks/run.json
```

Five fixed tasks cover Unicode search, exact edits, baseline-aware diagnostics, uncertain-effect recovery, and context pressure. Each task selects one named Rust fixture with `--exact`, `--locked`, and `--offline`. A successful Cargo invocation with zero selected tests is a failed benchmark task.

Reports record completion, failures, interruptions, wall latency, child CPU use, cumulative child maximum RSS in platform-native units, output size and digest, source fingerprint, revision, model fixture label, backend, network mode, and deadline. Fixture token counts and paid cost are `null`, not fabricated zeros. These contract fixtures do not measure coding-model quality or live-account performance.

The backend label is `none` for this fixed fixture suite. The diagnostics task uses an offline language-server fixture. Existing individual backend tests remain separate from this benchmark. Do not compare fixture latency to an account-backed agent run.

Reports use atomic private saves and an exclusive per-report lock. A durable started record precedes each subprocess. Interrupted or failed tasks remain visible, with earlier attempts retained when retried. Reusing an unchanged report resumes only incomplete tasks. Changed source, revision, or settings require a new report path. A task deadline kills its process group. `--task` selects a subset and `--deadline` sets a bounded wall limit.

Use the same revision, fingerprint, task set, machine, toolchain, and settings when comparing results. Cargo compilation and cache state affect latency and resource measurements. Warm and cold runs must be labeled separately by the report path or external run record.

This runner does not accept provider endpoints, credentials, model commands, or live mode. Live-account benchmarks and paid API use require separate explicit run authorization and a separately reviewed adapter. Offline results are not evidence of real-account authentication or paid-provider behavior.

## Built-in tool matrix

The ignored `spore-tools` performance test measures direct-backend read, write,
verified edit, text search, AST search, bash rendering, and output reduction
against temporary files:

```text
cargo test -p spore-tools --release --locked --offline --test performance -- --ignored --nocapture
```

It reports per-path median, minimum, and maximum timings. The AST fixture stays
below the fixed 48 KiB visible capture limit; a larger fixture would fail as a
truncated capture instead of producing a timing. Treat these numbers as a local
before/after signal, not a portable performance claim, and compare runs from the
same revision, toolchain, machine, and release profile.

A local 16-CPU before/after sample of the safe read/render and verified-edit
changes measured verified edit at 3.07 ms before and 2.52-2.70 ms after; search
at 4.55 ms before and 2.53 ms after; full 760 KiB read at 0.66 ms before and
0.59-0.68 ms after; and output reduction at 7.39 ms before and 7.46-7.62 ms
after (unchanged within noise).
