# Go runtime memory experiments

## Decision

Keep the Go runtime defaults. Do not add a product GC preset or memory limit.
None of the tested candidates justified a default change.
Memory savings came with latency or CPU costs, or the candidate used more memory.

This is an exploratory comparison, not final Rust acceptance.
Repeat it after further allocation or ownership changes.

## Method

- Product source: the historical build before classification reuse.
- Build: Go `go1.27.5-X:nodwarf5`, `CGO_ENABLED=0`, `-trimpath`, `-ldflags '-s -w'`.
- Build tags: `grammar_subset,grammar_subset_bash`.
- Host: Linux amd64, AMD Ryzen 7 5800X3D.
- Workers: four per Go process. Terminal: 120 columns by 30 rows.
- Workloads: fresh, single, text, tools, Unicode, large, metadata, and images.
- Repeats: three alternating paired runs per workload and candidate.
- Reference: the same Go binaries with default runtime settings.
- Candidates: `GOGC=50`, `GOGC=200`, and `GOMEMLIMIT=32MiB`, each tested separately.
- State: private synthetic fixtures, scripted replies, no live provider calls.
- Cache: warm filesystem, fresh processes. No cold-cache claim is made.

The runner records binary hashes, initial journal hashes, host load, and raw process samples.
All 144 launches completed. Binary hashes stayed unchanged.
The candidate environment did not change the reference or the caller's environment.

## Selected results

Values are per-workload medians. RSS is the combined server and TUI RSS in KiB.
Input p95 is the median of each launch's ten-sample p95 probe.
Reply time measures the fixed final reply marker, not remote token latency.

| Candidate / workload | RSS default / candidate | Startup ms | Input p95 ms | Reply ms |
| --- | ---: | ---: | ---: | ---: |
| GOGC 50 / text | 53,228 / 48,672 | 79.54 / 83.13 | 2.59 / 3.09 | 125.77 / 163.40 |
| GOGC 200 / text | 51,304 / 60,140 | 89.34 / 85.85 | 3.11 / 3.02 | 157.41 / 120.48 |
| GOGC 200 / large | 72,956 / 82,000 | 368.83 / 371.68 | 2.92 / 2.77 | 373.31 / 338.25 |
| Limit 32 MiB / large | 73,416 / 66,160 | 357.88 / 378.65 | 3.05 / 2.87 | 342.74 / 628.00 |

`GOGC=50` saved about 8.6% RSS for text, but input p95 increased about 19%.
Its reply visibility time increased about 30%. It did not satisfy the provisional latency gate.

`GOGC=200` increased text RSS about 17% and large-session RSS about 12%.
It did not satisfy the memory objective.

The 32 MiB soft limit saved about 9.9% RSS for the large fixture.
Startup increased about 5.8%, and reply visibility time increased about 83%.
Startup/idle process CPU increased from 63 to 178 ticks in that fixture.
It did not satisfy the latency or CPU objective.

## Limits and safety

Three pairs are enough to reject these presets, not to establish a small latency improvement.
Several short probes are noisy. Do not average unlike workloads into a passing result.
CPU ticks describe startup and the settling window, before the reply probe.
They are whole-process CPU, not measured GC-specific CPU.
Per-process high-water values are recorded separately and are not added as a concurrent peak.

`GOMEMLIMIT` is a soft runtime limit. It is not a hard RSS cap or an allocation guarantee.
No candidate was retained. Full cancellation and parallel-tool stress under a retained preset was therefore not an acceptance step.
Any future preset needs those checks, production GC profiles, and repeated end-to-end latency measurements.
Existing user environment precedence stays unchanged because no runtime-setting code was added.
Ordinary UI frames still do not force collections.

## Recheck after classification reuse

The repeat used the historical build after classification reuse.
The same three candidates each ran another three pairs across all eight workloads.
All 144 additional launches completed, with unchanged binaries and matching initial journal hashes.
The decision is unchanged: retain defaults.

| Candidate / workload | RSS default / candidate KiB | Startup ms | Input p95 ms | Reply ms |
| --- | ---: | ---: | ---: | ---: |
| GOGC 50 / text | 51,676 / 51,096 | 57.12 / 60.83 | 2.29 / 2.78 | 106.02 / 143.73 |
| GOGC 200 / text | 51,190 / 58,656 | 56.18 / 55.60 | 3.79 / 2.11 | 103.64 / 108.46 |
| GOGC 200 / large | 75,064 / 80,212 | 216.51 / 218.25 | 2.42 / 2.39 | 291.29 / 298.32 |
| Limit 32 MiB / large | 73,580 / 65,924 | 219.79 / 228.95 | 2.38 / 2.49 | 288.94 / 524.77 |

GOGC 50 still worsened text input and reply probes. GOGC 200 still increased memory.
The soft limit saved large-session RSS but increased reply time about 82%.
Its startup/idle CPU rose from 38 to 111 ticks.
These results do not justify a default change after the structural improvement.

Private reports are `perf-gc-final-{gc50,gc200,limit32}/report.json` under the results directory.
Their summaries are included in `perf-final-summary.json`.

## Reproduction

Build the two static product binaries into one private directory, then run each candidate separately:

```sh
python3 benchmarks/runtime.py \
  --candidate /path/to/go/bin --reference /path/to/go/bin \
  --output .agent-work/todo-solver/results/gc50-new --runs 3 \
  --candidate-gogc 50 --toolchain-note 'record the actual build here'
```

Use `--candidate-gogc 200` or `--candidate-memlimit 32MiB` with another new output directory.
Apply the project's 16 GiB wrapper to each run. Do not modify installed binaries or real state.

The original private evidence is under `.agent-work/todo-solver/results/`:
`perf-gc-{gc50,gc200,limit32}/report.json` and `perf-gc-summary.json`.
