# Runtime performance measurements

These tools use synthetic journals and scripted replies. They do not need live provider calls.
They do not add listeners, profiling hooks, or forced garbage collection to product builds.

The [final recorded comparison](GO_PERFORMANCE_RESULTS.md) does not meet the overall memory and startup objective.
Component improvements do not establish acceptance against Rust.

## Build and compare

1. Build each implementation into a separate directory.
2. Use static Go release binaries with `CGO_ENABLED=0`.
3. Run the comparison with a new result directory:

```sh
python3 benchmarks/runtime.py \
  --candidate build/go \
  --reference /path/to/reference/bin \
  --output .agent-work/todo-solver/results/runtime-comparison \
  --runs 7
```

The runner alternates implementation order. It uses fresh processes and warm filesystem caches.
It sets the same 120-column, 30-row terminal geometry for both implementations.
It sets `GOMAXPROCS=4` and `TOKIO_WORKER_THREADS=4` for the Go and Rust runtime worker budgets.
Earlier reports without these explicit settings are a separate comparison group.
The workload matrix includes fresh, single-turn, text-heavy, tool-heavy, Unicode, and larger-journal sessions.
Separate `metadata` and `images` fixtures cover opaque provider data and valid generated PNG payloads.
Use `--toolchain-note` to record build toolchains and artifact provenance. Report unknown build details as unknown.
Reports also record host memory, logical CPU count, Python version, and initial host load.
The journal header uses one shared synthetic workspace. Matching fixtures therefore have equal initial journal hashes.
Each process has its own state, configuration, and home directory. The environment contains no provider credentials.
The runner refuses an existing result directory and records binary hashes before and after the run.
A launch error or timeout records a failure. Process-group cleanup runs after both success and failure.

Run the unconfigured baseline separately:

```sh
python3 benchmarks/runtime.py \
  --candidate build/go --reference /path/to/reference/bin \
  --output .agent-work/todo-solver/results/runtime-no-script \
  --fixtures fresh --no-script --runs 7
```

No-script runs do not submit prompts. Keep their results separate from scripted runs.

## Explicit GC experiments

Use `--candidate-gogc 50` or `--candidate-memlimit 64MiB` for an isolated candidate experiment.
Both flags affect the candidate TUI and server only. Reports record their values.
The reference keeps default runtime settings. The runner does not inherit provider credentials or ambient GC settings.
These benchmark flags do not change product defaults or the precedence of a user's production environment.

`GOMEMLIMIT` is a soft Go runtime limit, not a hard RSS cap.
Compare input/reply latency, startup, CPU ticks, and peak memory before retaining any setting.
Do not use forced-collection ownership probes to estimate production GC costs.
[The recorded GC experiments](GC_EXPERIMENTS.md) retained defaults after all three candidates failed the objectives.

## Recorded measures

`report.json` records startup time, combined RSS/PSS, sampled peak RSS, and per-process high-water RSS and CPU ticks.
Startup ends when the terminal emits both `session` and `approval off` after ANSI control removal.
It does not represent cold-disk startup. A terminal marker is not a complete screen-equivalence check.

Input samples measure bulk ASCII insertion until its bytes appear in terminal output.
The report retains ten samples and their observed p95. This is an output-latency probe, not a screen emulator.
The scripted reply measure ends when the fixed final reply marker appears.
It measures a complete reply becoming visible, not remote token latency or a general streaming distribution.
Report each workload independently. Do not combine unlike fixtures into one passing result.

Peak RSS is sampled during the settling window. It can miss a short startup or generation peak.
Per-process high-water values need not occur together. Do not add them and call the sum a concurrent peak.
CPU ticks include all process work. They do not isolate garbage-collector CPU.
The raw samples remain available for independent aggregation and uncertainty analysis.
One run is a smoke check, not acceptance evidence. Use repeated paired runs for acceptance.

## Component benchmarks and profiles

```sh
GOMAXPROCS=4 CGO_ENABLED=0 go test -tags grammar_subset,grammar_subset_bash \
  ./internal/harness -run '^$' \
  -bench 'BenchmarkSessionResume|BenchmarkJournalFieldLookup' \
  -benchmem -benchtime=3x -count=5

GOMAXPROCS=4 CGO_ENABLED=0 go test -tags grammar_subset,grammar_subset_bash \
  ./internal/tui -run '^$' -bench 'BenchmarkViewportWarmFrame|BenchmarkComposerLayoutCached' \
  -benchmem -count=5
```

The resume benchmark creates each journal before timing. Every iteration verifies history and page counts.
Allocation bytes are cumulative allocation, not retained heap or process RSS.
Existing memory tests measure retained heap and sampled heap peaks. Their counters differ from process measurements.

Use Go's test profiling flags for opt-in CPU and allocation profiles:

```sh
umask 077
GOMAXPROCS=4 CGO_ENABLED=0 go test -tags grammar_subset,grammar_subset_bash \
  ./internal/harness -run '^$' -bench 'BenchmarkSessionResume/text$' \
  -cpuprofile .agent-work/todo-solver/results/resume.cpu \
  -memprofile .agent-work/todo-solver/results/resume.mem
```

Profiles can contain synthetic journal content and source paths. Keep their files private.
Use the existing 16 GiB wrapper for heavy checks. Keep fuzz concurrency at four workers or fewer.
Compare GC CPU with a dedicated CPU profile or runtime metrics before accepting GC settings.
The default comparison does not collect live heap, stack maps, or GC CPU from installed Rust binaries.
Record unavailable measures explicitly instead of inferring them from RSS or total CPU.

## Retained ownership probes

Use a new output directory for each run. These offline probes create private synthetic fixtures.
They make no provider requests and do not inspect real sessions.

```sh
SPORE_PERF_HEAP_DIR="$PWD/.agent-work/todo-solver/results/ownership-new" \
GOMAXPROCS=4 CGO_ENABLED=0 go test -tags grammar_subset,grammar_subset_bash \
  ./internal/harness -run '^TestPerformanceRetainedHeap$' -count=1

SPORE_PERF_HEAP_DIR="$PWD/.agent-work/todo-solver/results/image-new" \
GOMAXPROCS=4 CGO_ENABLED=0 go test -tags grammar_subset,grammar_subset_bash \
  ./internal/harness -run '^TestPerformanceRetainedImageHeap$' -count=1

SPORE_PERF_HEAP_DIR="$PWD/.agent-work/todo-solver/results/transcript-new" \
GOMAXPROCS=4 CGO_ENABLED=0 go test ./internal/protocol \
  -run '^TestPerformanceFinishedTranscriptHeap$' -count=1
```

The session probe records raw-record, cached-history, application, closed, and released stages.
It separates live heap, idle heap, released pages, stack bytes, cumulative allocation, and GC counters.
Heap profiles keep their roots alive through each sample.
The image probe checks retained data after deleting a cached file.
The transcript probe measures finished text while the caller still owns the original strings.

These probes force collections to measure retained objects. They do not measure production GC costs.
Their test-process RSS is not the combined RSS of the release server and TUI.
A closed session can still serve its existing history. Its records remain live until its owners release it.

## Production source inputs

Run `go generate ./internal` after adding, deleting, or renaming a production source file.
The Makefile build and Go test targets run this step automatically.
The source-manifest tests reject a stale generated list and any embedded test source.

The generated list selects files only. The runtime still hashes their compiled-in bytes.
The digest keeps the existing domain, sorted paths, and length framing.
Hashing uses one bounded buffer instead of a separate file-sized copy for each input.
Installed binaries do not read a source checkout.

Compare binary size, digest allocations, RSS, and PSS separately.
Removing embedded bytes does not imply an equal reduction in resident memory.

## Verification

```sh
python3 -m unittest discover -s benchmarks/tests -p test_runtime.py -v
GOMAXPROCS=4 CGO_ENABLED=0 go test -tags grammar_subset,grammar_subset_bash \
  ./internal/harness -run '^TestPerformanceFixturesRestoreExpectedHistory$'
```

The Python tests cover fixture boundaries, matched hashes, Unicode/tools, private files, missing binaries, timeout cleanup, and process counters.
They run without reference binaries or network access. Real-binary smoke checks remain necessary for terminal readiness and latency probes.
