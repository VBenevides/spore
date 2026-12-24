# Benchmarks

Measure Spore on the current machine with two complementary tools:

- `benchmarks/run.py` compares Spore with other installed coding-agent
  harnesses. It measures CLI startup, idle process-tree RSS, and hidden-verifier
  coding tasks.
- `benchmarks/benchmark-startup.sh` and `benchmarks/benchmark-idle.sh` launch
  the real Spore TUI in a pseudo-terminal and measure startup and idle resource
  use.

The harness comparison only measures harnesses that are installed and
accessible. Missing harnesses are skipped; nothing is installed automatically.
The TUI scripts require release binaries built from this checkout.

## Critical-path baseline

`benchmarks/baseline.py` runs the release-mode session listing, journal append, and TUI render microbenchmarks three times. It records p50, p95, peak RSS, and `spore-tui --help` startup latency in one JSON report.

```bash
python3 benchmarks/baseline.py --runs 3 --output /tmp/spore-baseline.json
```

The report includes the commit, host, profile, per-run values, and the spread across runs. `--profile debug` selects the debug profile. The output path must be outside the repository. A command timeout is reported and not retried. The harness does not control the operating-system page cache, so cold and warm cache runs are not separated.

Reference result at `125d19c` on 2026-12-18, release profile:

| Workload | p50 spread | p95 range |
| --- | --- | --- |
| Session listing, 300 journals | 0.34 ms | 9.54 to 10.65 ms |
| Journal append, 200 records | 3.23 ms | 144.0 to 184.6 ms |
| TUI frame, 10,000 lines, streaming | 0.01 ms | 1.83 to 1.94 ms |
| `spore-tui --help` startup | not applicable | 1.46 ms |

Peak RSS for the harness process was 11,828 KiB. These are local measurements, not a portable performance guarantee.

## Harness comparison

`benchmarks/run.py` compares Spore with other coding-agent harnesses that are
installed and accessible. Missing harnesses are skipped; nothing is installed
automatically.

### Quick start

```bash
python3 benchmarks/run.py --list
python3 benchmarks/run.py --startup --idle
python3 benchmarks/run.py --all --model provider/model
```

`--model` defaults to `commandcode/deepseek/deepseek-v4.1-flash` and is passed
to the measured harnesses. A task run calls a real model and can cost money.
`--thinking-level` defaults to `low`; see [Reasoning level](#reasoning-level).

### Compare two Spore versions

`--baseline-commit` extracts that commit with `git archive`, builds its
`spore-tui` and `spore-server` in a temporary directory, and measures it as a
second harness. The working copy stays clean.

```bash
python3 benchmarks/run.py --tasks \
  --harness spore=$PWD/target/debug/spore-tui \
  --baseline-commit df2fa592 \
  --json-out /tmp/tokens.json
```

The baseline harness name is `baseline-<short commit>`. With two or more
harnesses, the run prints a `Tokens per harness` table. `per_solved` is the token
cost of one solved task, and `vs` is its change against the first harness. Use
`per_solved` when the two versions solve a different share of the tasks. A
version that solves nothing shows `-`, because it has no cost per solved task.

20 tasks ship with the repository, so `--reps 1` gives 20 runs per harness.
Raise `--reps` for a larger sample. A task is one directory in
`benchmarks/tasks/` with `prompt.md`, `repo/`, and `verify.py`.

### What is measured

#### Startup

Default probe (`--startup`): runs each detected command's `--help` or
`--version` several times and reports median/min wall time. This is CLI startup,
not full TUI time-to-interactive. See the caveat below.

#### Idle memory

`--idle` launches the harness in a pseudo-terminal, waits (default 3 seconds),
and samples RSS for the process and its children from Linux `/proc`. On other
platforms this check is skipped. Spore runs with `--backend none --no-delegate`
and a temporary `SPORE_STATE_DIR` so the benchmark does not touch the user's
sessions and does not require an isolated backend for delegation.

#### Coding tasks

`--tasks` runs each task in a fresh copy of its `repo/`, then runs the hidden
`verify.py`. Accuracy is the fraction of tasks whose hidden verifier exits 0.

Measured per task:

- wall time
- input/output/cache tokens when the harness exposes them
- solved/not solved
- verifier output and harness error

### Tasks

| Task | What it checks |
|---|---|
| `fix_bug` | Find and fix a one-line arithmetic bug; visible tests must pass |
| `implement_spec` | Implement `slugify` from a written specification and hidden cases |
| `refactor` | Rename a function across modules, tests, and docs without leaving the old name |

Tasks live under `benchmarks/tasks/` and intentionally fit in a few files so the
benchmark measures harness behavior rather than repository size.

### Harness detection

Without `--harness`, the runner checks `PATH` for:

- `spore` — Spore TUI / server
- `upi`, `pi`, `pig` — Pi-family JSON harnesses
- `opencode` — detected for startup/idle; task adapter is not implemented yet

You can supply a command explicitly:

```bash
python3 benchmarks/run.py --harness spore=/path/to/spore \
  --harness pi='node /path/to/pi' --startup --idle
```

Use `--adapter name=spore|pi|opencode` when a custom command name does not
identify its protocol.

### Adapters

- **Spore**: starts `spore-server`, sends JSON-RPC `initialize` and `prompt`,
  sums `usage` events, and reads `turn_finished`. It uses a temporary state
  directory and copies `~/.spore/auth/auth.json` when present. The server runs
  with `--backend bubblewrap --approval-policy off --no-delegate`. Commands stay
  in the sandbox, and no approval waits for an answer. Bubblewrap is required.
  The runner does not fall back to `--backend none`. A `turn_finished` status
  other than `completed`, an unanswered `tool_approval_requested`, and a server
  exit are recorded as the row `error`. Each row also holds `event_trail`: event
  names and counts only, never prompts, arguments, or file contents.
- **Pi family**: runs
  `<command> --mode json --no-session -ne -ns -np -nc --no-mcp --model MODEL "<prompt>"`
  and reads assistant `message_end` usage events.
- **OpenCode**: startup and idle only; add a task adapter before comparing
  problem-solving metrics.

## Reasoning level

`--thinking-level` requests an explicit reasoning level for coding-task runs.
It defaults to `low`. Each harness receives its own native flag:

- **Spore**: `--thinking-level LEVEL`
- **Pi family**: `--thinking LEVEL`

```bash
python3 benchmarks/run.py --tasks
```

That command uses the default route: `commandcode/deepseek/deepseek-v4.1-flash`
at `low`. Pass both flags to measure another route.

The first `/` separates the provider from the model. A model id that holds its
own `/` stays whole: `commandcode/deepseek/deepseek-v4.1-flash` sends provider
`commandcode` and model `deepseek/deepseek-v4.1-flash`.

The level is passed through verbatim. A model/level combination that a harness
or provider does not support must fail clearly and be recorded as a task error;
the runner does not clamp, downgrade, or substitute another level.

`requested_reasoning` is the CLI label sent to the harness. `effective_reasoning`
echoes that label only when the harness run reports no error; otherwise it is
`None`. Neither field proves server-side enforcement: both record what was
requested, not what the provider applied.

Supported levels differ between harnesses and models. OpenCode Go model metadata
for `deepseek-v4.1-flash` advertises `low`, `high`, and `max`, but an
authenticated smoke confirmed the endpoint also accepts `medium`; Spore carries
a reviewed override for `low`, `medium`, `high`, and `max`. Pi calls its off
state `off`, so `--thinking-level none` may be rejected by Pi and recorded as a
task error.

The results JSON records `thinking_level` at the top level and
`requested_reasoning` / `effective_reasoning` on every task row.

## TUI startup and idle benchmarks

These scripts launch the real TUI in a pseudo-terminal, wait for the ready
footer, and then measure or exit.

Build the release binaries first:

```sh
cargo build --release --locked -p spore-tui -p spore-server
```

Both binaries are needed: the TUI spawns `spore-server` from its own directory.

### Startup

```sh
benchmarks/benchmark-startup.sh .
benchmarks/benchmark-startup.sh ~/Projects/app -- --backend none --no-delegate
```

The script reports the time from process start to the first frame that shows
`Ready`. It repeats `RUNS` times (default 5) and prints the median, mean, min,
and max. Use extra arguments after `--` for the provider, backend, or sandbox
options that your launch needs.

### Idle

```sh
benchmarks/benchmark-idle.sh .
benchmarks/benchmark-idle.sh ~/Projects/app -- --backend none --no-delegate
```

The script waits for the ready frame, lets the app settle for 2 seconds, then
samples CPU and resident memory once per second for `SECONDS` (default 30). It
reports both the TUI and its server child:

- `cpu avg` and `peak`: percent of one core during the window.
- `rss` and `peak`: resident set size in MiB.
- `total rss`: the two processes together.

Idle means connected with no active turn or queued prompt. Run it before and
after turns to see growth; a steady `peak` that keeps rising across turns can
indicate a leak.

### Environment

| Variable | Default | Purpose |
| --- | --- | --- |
| `SPORE_BIN` | `target/release/spore-tui` | TUI binary to launch |
| `RUNS` | `5` | Startup launches |
| `SECONDS` | `30` | Idle sampling window |
| `TIMEOUT` | `20` | Startup limit per launch |

The terminal is a 120x30 pseudo-terminal with `TERM=xterm-256color`. Inline
image memory stays in the terminal and is not counted.

## Results

The harness comparison writes a JSON report to
`benchmarks/results/<timestamp>.json` (or `--json-out PATH`). It includes harness
commands, startup samples, idle RSS, and every task run. The report records the
requested `thinking_level` at the top level and `requested_reasoning` /
`effective_reasoning` for each task. The runner prints startup, idle memory,
per-task, and accuracy tables to standard output.

The TUI scripts print their startup and idle statistics directly; they do not
write result files.

## Verification-efficiency experiment

Keep this experiment separate from environment or provider fixes so the effect is
measurable. Run it only after the shell environment and reasoning contract are
stable, with a fresh state directory and a pinned binary hash per trial.

- After a cohesive change, run the targeted test for the changed component.
- Finish with one broader validation pass instead of expanding the patch while
  tests are still being discovered.
- Do not skip a meaningful check merely to reduce model calls.
- Record request count, cached and uncached input, output, tool calls, failed
  calls, tool execution time, agent time, final diff, and the independent
  verifier result.
- Compare the fixed-environment run against the historical default-reasoning run
  without mixing the two changes.

## Offline transcript frame benchmark

Run the synthetic TUI benchmark in release mode:

```sh
env -u NO_COLOR TMPDIR=/tmp cargo test -p spore-tui --release --locked --offline \
  --test performance -- --ignored --nocapture
```

The benchmark uses a 120x40 Ratatui `TestBackend`, 100/1,000/10,000 input
lines, and 50 lines per assistant block. Each case has five warmup frames and
30 measured frames. It reports median, p95, minimum, and maximum frame time
for unchanged and growing output, both at the latest output and scrolled back.
Fixture construction and stream-event application are outside frame timing;
cache invalidation and layout work inside drawing are included. Geometry is
cached separately and only visible blocks are painted. These are warm-frame
measurements; a cold layout still measures the transcript. The live transcript
window holds 128 entries by default, so the 10,000-input-line fixture can retain
fewer than 10,000 lines. Keep that window identical for before/after comparisons.

The run also reports accounted cache payload sizes and includes a 160-block
cache-pressure case. Rendered output has a 16 MiB budget and a 128-entry cap;
geometry has a 4 MiB budget and a 4,096-entry cap. Oversized entries are not
retained. Accounting includes owned text/span/image buffers and keys, not
allocator overhead, live frame handles, or total process RSS.

This is a Spore internal benchmark, not terminal-emulator latency or an
allocation profiler. It cannot run against micropi or pig-plugins without
harness-specific instrumentation. Compare those CLIs with the same startup
and idle RSS probes instead, using absolute paths and explicit offline flags:

```sh
PI_OFFLINE=1 PI_TELEMETRY=0 python3 benchmarks/run.py --startup --idle --runs 7 --idle-seconds 5 \
  --harness "spore=$PWD/target/release/spore-tui --backend none --no-delegate --no-auto-resume" \
  --harness "micropi=$HOME/.local/bin/upi --offline --no-session" \
  --harness "pig-plugins=$HOME/.local/bin/pig-plugins --offline --no-session" \
  --json-out .agent-work/local-harness-comparison.json
```

Build both Spore release binaries first. This comparison measures `--version`
wall time and one process-tree RSS sample after the selected wait, not frame
latency or full TUI readiness. Pi-family agents retain their installed extension
configuration; record that configuration when interpreting differences. No
prompt is submitted. No cross-harness internal-rendering claim is supported.

## Offline context, YAML, and model-switch benchmarks

```sh
env -u NO_COLOR TMPDIR=/tmp cargo test -p spore-harness --release --locked --offline \
  --test performance -- --ignored --nocapture --test-threads=1
env -u NO_COLOR TMPDIR=/tmp cargo test -p spore-harness --release --locked --offline \
  --test model_switch_requests -- --ignored --nocapture
```

Context preparation measures in-memory reconstruction and token estimation for
32 KiB, 1 MiB, and 48 MiB of message text, with and without a checkpoint. It does
not include journal disk reads or image hydration. YAML cases load legal files
with 1, 16, and 32 reference roots; file reads are included. Both use three warmup
iterations and 15 samples and report median and p95 time. They do not measure
allocations or prove that a revision-keyed history cache would be beneficial.

The model-switch benchmark uses a loopback HTTP fixture, not a live model. It
asserts that the outgoing replacement-model request contains prior messages,
the previous reply, and the checkpoint summary when present. Timing covers model
replacement and the next prompt through the local HTTP response and journal
writes, excluding fixture creation and the first prompt. There are two warmup
runs and ten samples for raw-history and checkpoint cases. This is a correctness
regression with local round-trip timing, not a provider performance comparison.

## Caveats

- CLI startup via `--version`/`--help` is not the same as interactive
  time-to-interactive. Use the Pi-family `benchmark.py` for TUI TTI comparisons.
- Idle RSS includes the process tree; Spore's TUI and server are counted
  together. A harness that exits before the sample is reported as unavailable.
- Token counts depend on the harness exposing JSON usage. Missing counts are
  reported as zero by the current adapters, so check the raw JSON when comparing.
- `thinking_level`, `requested_reasoning`, and `effective_reasoning` are request
  labels. `effective_reasoning` only means the harness run reported no error; it
  does not confirm that the provider enforced that level.
- Task results are one repetition by default; use `--reps` for medians.
- The harness comparison does not install, log in, or configure any harness.
- TUI startup timing is measured to the first `Ready` frame in a pseudo-terminal,
  not to full interactive readiness under a real terminal emulator.
- Inline image memory stays in the terminal and is not counted by the idle
  script.
