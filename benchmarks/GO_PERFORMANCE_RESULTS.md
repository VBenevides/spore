# Go performance results

## Decision

**GO-PERF-09 is not accepted.**

Go still uses more combined RSS than Rust in every measured workload.
Go also starts slower for text-heavy, tool-heavy, Unicode, and large journals.
Faster fresh startup and input probes do not offset those failures.
The optimization work does not yet meet the overall memory and startup objective.

GO-PERF-01 through GO-PERF-08 are implemented or evaluated.
GO-14 remains paused. Existing parity and rollback gates still block Rust removal.
No installed binary or real user session was changed.

The working targets were provisional: at least 10% lower RSS/startup medians, with no latency regression above 5%.
Those margins are not an approved cutover rule. The measured memory gap fails even the weaker goal of using less RSS.

## Method

- Candidate: the historical harness build used for this comparison.
- Go compiler: `go1.27.5-X:nodwarf5`, Linux amd64.
- Build: `CGO_ENABLED=0`, `-trimpath`, `-ldflags '-s -w'`.
- Tags: `grammar_subset,grammar_subset_bash`. Both binaries were verified as static.
- Reference: the unchanged installed Rust 0.1.5 binaries. Their compiler provenance is unknown.
- Host: AMD Ryzen 7 5800X3D. Reports record host capacity and initial load.
- Runtime worker budgets: `GOMAXPROCS=4` and `TOKIO_WORKER_THREADS=4`.
- Terminal: 120 columns by 30 rows.
- Samples: seven alternating paired runs per workload, plus seven separate no-script pairs.
- State: private synthetic journals, isolated homes/configuration, and scripted replies. No live provider requests were used.
- Cache: warm filesystem, fresh processes. This is not a cold-cache comparison.

All 126 Rust/Go launches completed. Every resumed pair had identical initial journal metadata and hashes.
All report binary checks passed. Installed binary hashes also matched before and after the complete run.

## Startup and combined RSS

Values are medians. Each RSS sample sums the server and TUI at the same sampling time.

| Workload | Rust startup ms | Go startup ms | Rust RSS MiB | Go RSS MiB |
| --- | ---: | ---: | ---: | ---: |
| Fresh, scripted | 36.59 | 21.79 | 27.92 | 44.97 |
| Single turn | 36.53 | 21.46 | 27.85 | 43.24 |
| Text, 100 turns | 38.48 | 56.95 | 34.07 | 49.23 |
| Tools, 100 turns | 73.35 | 131.54 | 38.91 | 54.42 |
| Unicode, 100 turns | 37.80 | 73.45 | 31.51 | 48.30 |
| Large, 1,000 turns | 80.81 | 220.57 | 58.77 | 71.68 |
| Opaque provider metadata | 36.47 | 38.64 | 31.30 | 46.90 |
| Generated PNG images | 36.56 | 23.86 | 28.05 | 45.44 |
| Fresh, no script | 36.38 | 22.32 | 27.89 | 45.19 |

PSS was recorded separately. For text, Rust/Go combined PSS was about 29.11/49.21 MiB.
The large-fixture settling-window sampled peak median was about 58.77/100.84 MiB for Rust/Go.
That sampled value is not the true peak over the complete startup and reply sequence.
Per-process high-water values remain separate. Their sum is not reported as a concurrent peak.

## Input and reply probes

Input values are medians of each launch's ten-sample nearest-rank p95.
With ten observations, that p95 is the maximum observed sample.
The probe measures inserted ASCII appearing in terminal output, not a complete screen-equivalence check.
Reply values measure the fixed final scripted reply marker. They are not remote token latency or a streaming distribution.

| Workload | Rust input p95 ms | Go input p95 ms | Rust reply ms | Go reply ms |
| --- | ---: | ---: | ---: | ---: |
| Fresh | 17.82 | 1.06 | 17.25 | 9.56 |
| Single | 17.87 | 1.00 | 17.35 | 8.71 |
| Text | 18.87 | 2.34 | 52.17 | 98.00 |
| Tools | 18.91 | 1.28 | 120.63 | 247.76 |
| Unicode | 18.42 | 1.40 | 51.47 | 103.29 |
| Large | 18.48 | 2.42 | 124.43 | 291.07 |
| Metadata | 17.81 | 1.08 | 17.36 | 45.19 |
| Images | 17.73 | 1.00 | 17.71 | 54.83 |

Go's input-byte probe is faster in this matrix. Several reply probes are slower.
Neither result establishes general input-to-frame or live-provider streaming performance.

## Uncertainty and unavailable counters

Raw samples include per-launch minima, maxima, process RSS/PSS, high-water RSS, and CPU ticks.
The private summary also uses 10,000 paired bootstrap resamples with a fixed seed.
Its 95% intervals describe median candidate/reference ratios, not universal performance guarantees.

For fresh startup, the paired Go/Rust ratio interval was approximately 0.594 to 0.609.
For text startup, it was 1.467 to 1.570. For large startup, it was 2.681 to 2.772.
Every workload's RSS ratio interval remained above 1.0.
Host noise does not explain away the measured memory gap, but seven pairs cannot establish all latency tails.

CPU ticks cover startup and the settling window, before the reply probe.
For the large fixture, median Rust/Go startup-idle CPU was 4/38 ticks.
Very short runs can fall below tick resolution. These are not GC-specific CPU measurements.
Installed-Rust live heap and GC-specific CPU are unavailable. Go retained-object probes are test-process measurements only.
No missing counter is inferred from RSS or cumulative allocation.

## Component changes

These gains are real component results, not substitutes for the failed process-level objective:

- Streamed wire-shape validation avoids intermediate raw-value trees while retaining error compatibility.
- Bulk journal reads share compact validated classifications without another retained payload copy.
- Snapshot history counts reuse metadata and allocate no bytes when unchanged.
- Finished transcripts share immutable final strings. The retained fixture dropped from about 1.97 MB to 9 KB of additional heap.
- Deleted image files no longer retain their old cached base64 payloads.
- Warm section hashing fell from about 6.2 ms/328 allocations to 0.014 ms/166 allocations in its fixture.
- Production-only source embeds shrank the server by about 1.4 MiB, without an equal RSS saving.

The full tagged suite, complete harness race suite, protocol/TUI race checks, differential fuzzing, and related vet passed.
These checks do not close the remaining GO-14 inventory or prove every Rust rollback gate.

## GC decision

The [GC experiments](GC_EXPERIMENTS.md) were repeated after the final metadata change.
All three candidates still failed the objectives. Defaults remain unchanged.
No forced collection was added to ordinary UI frames, and user runtime environment precedence remains intact.

## Evidence and reproduction

Use the commands in [PERFORMANCE.md](PERFORMANCE.md), with the same build flags and worker budgets.
Do not combine earlier default-worker smoke runs with this corrected four-worker comparison.
A runtime marker and equal input hashes are not a complete behavior-parity proof.

Private evidence under `.agent-work/todo-solver/results/` includes:

- `perf-final-rust-go/report.json` and `perf-final-no-script/report.json`.
- `perf-final-summary.json`, `perf-final-analysis.log`, and `analyze-final-performance.py`.
- `perf-final-installed-{before,after}.sha256` and `perf-final-static-build.log`.
- `perf-classification-{race,full-suite,fuzz,before-bench,after-paired-bench}.log`.

No acceptance or Rust-removal claim follows from this report.
The combined-RSS and heavy-restore startup criteria remain unmet.
