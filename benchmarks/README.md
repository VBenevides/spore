# Benchmarks

Measure the Spore AI coding harness on the current machine with two complementary tools:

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

`benchmarks/baseline.py` runs the journal, composer, and viewport benchmarks three times. It records p50, p95, and `spore-tui --help` startup latency in one JSON report. Run `make build` first for the startup value.

```bash
python3 benchmarks/baseline.py --runs 3 --output /tmp/spore-baseline.json
```

The report includes the commit, host, per-run values, and the spread across runs. The output path must be outside the repository. A command timeout is reported and not retried. The harness does not control the operating-system page cache.

Results from the reference implementation used other workloads. Do not compare them with these values.

## Pi-Bolt comparison

`benchmarks/pi_bolt.py` compares Spore with an installed Pi-Bolt. It runs offline against `benchmarks/fake_model.py`, and each run uses a throwaway home, workspace, and state directory. It runs on Linux only and requires OpenSSL to generate a temporary loopback TLS certificate. The clients trust only that certificate for the benchmark; certificate verification remains enabled. TLS setup is outside the measured workloads, but request timings include TLS transport.

```bash
make build
python3 benchmarks/pi_bolt.py --spore build/go --output /tmp/pi-bolt-report
```

Add `--baseline DIR` to include an older Spore build. The report then judges memory against that build. The workloads are `oneshot`, `interactive`, `resume`, `long_answer`, `paced`, and `sandboxed`. `sandboxed` runs a one-shot with the default sandbox backend, for Spore builds only, because Pi-Bolt has no sandbox.

Both tools get a 2,000,000-token context window and an API key. Without the same window, one tool trims history and sends less. Without a key, Spore skips the work of redacting it from output. The fake model also answers a compaction request with a summary.

The command prints the median and p95 of each metric and names each missed target. `report.json` holds all samples, request sizes, binary hashes, and the load. A failed or interrupted run sets `status` to `failed`, and the command exits with status 1. The report also flags a workload when the request bytes of the two tools differ by more than `--size-limit`.

### Measured results

This historical comparison used Pi-Bolt 1.7.3 (Pi 1.11.0, JIT off), `--runs 15`, and an earlier harness build as the baseline.
It used one Linux x86-64 machine with 16 threads, state on Btrfs, and load 1.8 to 3.7.
Times are median / p95 in milliseconds. These results do not measure this release.

| Workload | Measure | Pi-Bolt | Spore | Baseline |
|---|---|---|---|---|
| oneshot | wall | 23.3 / 25.8 | 35.3 / 38.4 | 87.1 / 106.4 |
| interactive | startup | 13.3 / 14.9 | 17.0 / 17.5 | 26.9 / 30.5 |
| interactive | key echo | 0.15 / 0.68 | 0.46 / 0.85 | 1.76 / 2.18 |
| interactive | five prompts | 56.8 / 58.1 | 119.1 / 120.3 | 815.5 / 831.1 |
| resume | startup | 20.7 / 22.6 | 33.7 / 34.5 | 150.5 / 156.7 |
| resume | key echo | 0.16 / 0.47 | 0.79 / 1.05 | 2.75 / 3.25 |
| resume | prompt | 35.6 / 36.5 | 65.3 / 66.3 | 805.2 / 811.5 |
| long_answer | prompt | 25.6 / 27.6 | 52.5 / 55.7 | 185.0 / 187.1 |
| paced | prompt | 1308.0 / 1310.1 | 1304.2 / 1315.8 | 1374.2 / 1375.8 |
| sandboxed | wall | none | 92.6 / 96.3 | 160.2 / 163.5 |

| Workload | Median peak RSS, MiB (Pi-Bolt / Spore / baseline) | Median idle PSS, MiB |
|---|---|---|
| oneshot | 44.5 / 54.4 / 57.2 | not measured |
| interactive | 50.6 / 66.3 / 67.1 | 36.0 / 49.8 / 50.8 |
| resume | 58.4 / 91.7 / 106.4 | 46.9 / 60.2 / 62.7 |
| long_answer | 47.0 / 55.4 / 56.1 | not measured |
| paced | 48.6 / 58.7 / 59.1 | not measured |
| sandboxed | none / 78.5 / 82.5 | not measured |

Spore does not meet the time target. Its median is higher than Pi-Bolt in every workload that both run, except `paced`, which waits on the model. No Spore median of peak RSS or idle PSS is above the baseline shown here, and Spore uses more memory than Pi-Bolt.

The `resume` workload replays a short session. On longer sessions, alternating runs of earlier and later harness builds gave these medians of 9 runs. Times are in milliseconds, and each cell reads old to new.

| Turns in the session | Startup | First prompt | Peak memory, MiB |
|---|---|---|---|
| 1 | 22 to 19 | 63 to 24 | 64 to 57 |
| 20 | 79 to 34 | 434 to 64 | 97 to 90 |
| 100 | 314 to 92 | 315 to 78 | 165 to 151 |

The earlier build in this comparison is newer than the baseline in the tables above.

Limits of these numbers:

- All workloads except `sandboxed` run Spore with `--backend none`.
- In `long_answer`, Pi-Bolt sends 7.5 kB of requests and Spore sends 8.5 kB.
- CPU time has a resolution of 10 ms in the interactive workloads.
- One machine and one Pi-Bolt version. Run the command again after either changes.

Known costs that remain: a one-shot run starts two processes, a sandboxed tool call starts a new sandbox, a resume reads and checks the whole journal before the first frame, and each key draws the full frame.

A one-process one-shot mode was measured and not adopted. It saved 4.5% of wall time only when the benchmark started `spore-server` directly. Through `spore-tui`, which must not import server code, it saved none.

## Stage attribution

`benchmarks/trace_report.py` shows where Spore spends wall time. It sets `SPORE_TRACE` to a file, runs one-shot and interactive turns against the fake model, and ranks the stages of the `startup` and `turn` windows.

```bash
python3 benchmarks/trace_report.py --spore build/go --output /tmp/spore-trace
python3 benchmarks/trace_report.py --spore build/go --output /tmp/spore-trace-tmpfs --state-root /dev/shm
```

Stages of the two processes can overlap. The report gives each moment to one stage, so the stage times add up to the wall time. It reports CPU time per process apart from wall time. `SPORE_TRACE` is off by default. A trace holds process IDs, fixed stage names, and times only.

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
  --harness spore=$PWD/build/go/spore-tui \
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
make build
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
| `SPORE_BIN` | `build/go/spore-tui` | TUI binary to launch |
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

## Offline component benchmarks

Run the transcript frame, composer layout, and journal record benchmarks:

```sh
go test -tags grammar_subset,grammar_subset_bash -run '^$' -bench . -count 10 \
  ./internal/tui ./internal/agent
```

These are warm in-process measurements. They do not measure terminal-emulator
latency, allocations of the whole process, or provider performance.

### Profile-guided optimization

The product build does not use PGO. The rule is to add a profile only when a
median gains at least 5% and no other median loses more than 5%.

Profiles from one-shot, short interactive, and 8-turn resume runs were tested
with `pi_bolt.py`, 9 runs, against the same source without PGO. Most medians
moved less than 3%, including the `long_answer` and `paced` workloads that
training did not use. Resumed key echo gained 8.5% once. Two repeats gave 1.5%
and -1.7%. The two binaries grew by 0.6%. A profile from an older revision
still builds.

To compare command-line agents, use the startup and idle RSS probes with
absolute paths and explicit offline flags:

```sh
PI_OFFLINE=1 PI_TELEMETRY=0 python3 benchmarks/run.py --startup --idle --runs 7 --idle-seconds 5 \
  --harness "spore=$PWD/build/go/spore-tui --backend none --no-delegate --no-auto-resume" \
  --harness "micropi=$HOME/.local/bin/upi --offline --no-session" \
  --harness "pig-plugins=$HOME/.local/bin/pig-plugins --offline --no-session" \
  --json-out .agent-work/local-harness-comparison.json
```

This comparison measures `--version` wall time and one process-tree RSS sample.
It submits no prompt.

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
