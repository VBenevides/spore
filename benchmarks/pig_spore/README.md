# Pig-plugins minimal vs Spore minimal

This directory is a thin, durable wrapper around an external
`harness-benchmark` checkout. It compares two harnesses on a small SWE-bench Pro
pilot and produces run artifacts plus an analysis report:

- `pig-plugins (minimal)` — the pig-plugins CLI with `--profile minimal`
- `spore` — the Spore AI coding harness with minimal tools, running unattended inside Harbor's task
  sandbox

The checked-in configuration is a **smoke-sized throughput comparison**, not a
statistically powered benchmark: 2 tasks × 2 harnesses × 1 attempt = **4
scheduled attempts**. Do not quote its result as a general harness ranking.

## Cost and safety

`check`, `plan`, and `analyze` make no model calls and cost nothing. Only these
two command forms start real, billable model calls:

```sh
python3 -m benchmarks.pig_spore run ... --execute --confirm-paid-run
python3 -m benchmarks.pig_spore resume ... --execute --confirm-paid-run
```

`--execute` without `--confirm-paid-run` is an error (exit 2). There is no
interactive confirmation prompt; the two flags are the acknowledgement.

> **Run only in a disposable environment.** The external runner gives Spore
> `--profile yolo`, `--permission-mode yolo`, `--tools-profile minimal`, and
> `--backend none`. There is no nested Spore sandbox. Harbor's disposable task
> container and its network policy are the security boundary. The task
> containers must be disposable, and the benchmark should not be pointed at a
> workstation or any environment whose files or credentials you care about.

## Quick start

From the Spore repository root:

```sh
# Inventory and preflight without a paid run. `plan` warns if no auth is supplied.
python3 -m benchmarks.pig_spore plan

# Full preflight gate. `check` requires an auth file.
python3 -m benchmarks.pig_spore check \
  --auth-file ~/.pi/agent/auth.json
```

The auth path can instead come from the environment variable named in
`benchmark.json` (`SPORE_BENCH_AUTH_FILE` by default):

```sh
export SPORE_BENCH_AUTH_FILE=~/.pi/agent/auth.json
python3 -m benchmarks.pig_spore check
```

Start a paid run only after `check` reports `ready: yes`:

```sh
python3 -m benchmarks.pig_spore run \
  --auth-file ~/.pi/agent/auth.json \
  --execute --confirm-paid-run
```

Resume an interrupted or incomplete run:

```sh
python3 -m benchmarks.pig_spore resume \
  --run-dir benchmarks/pig_spore/runs/<run-id> \
  --auth-file ~/.pi/agent/auth.json \
  --execute --confirm-paid-run
```

Analyze a run at any time, including while it is incomplete:

```sh
python3 -m benchmarks.pig_spore analyze \
  benchmarks/pig_spore/runs/<run-id>
```

`check`, `plan`, `run`, and `resume` accept `--config PATH`; the default is
[`benchmark.json`](benchmark.json). They also accept `--external-repo PATH` to
override the external checkout. `analyze` does not read the benchmark config; it
reads the run's saved artifacts.

## Preflight: `check`

`check` is read-only. It validates, in order:

- The benchmark config loads and satisfies the schema: provider
  `opencode-go`, a known reasoning level, exactly the two required harnesses,
  valid attempts/batching values, a pinned dataset revision, and non-empty
  unique pilot tasks.
- An auth file is supplied and exists. For `check`, supplying no auth path or
  naming a path that does not exist is an error. Group/other-readable
  permissions produce a warning and a suggestion to use `chmod 600`.
- The external repository and its `benchmark/config.json` exist and are
  readable.
- The external checkout's git commit and dirty state are recorded when it is a
  readable git checkout. A dirty checkout is a warning, not a hard failure; the
  run records a content fingerprint as well (see below).
- The external config requires concurrency 1, allows the benchmark provider,
  and allows `opencode.ai` as an agent host for `opencode-go`.
- The external source fingerprint can be computed. Required runner and adapter
  files must be present; `benchmark/adapters/spore_bridge.py` must still contain
  the expected minimal / yolo / no-delegate flags, and the pig adapter and pilot
  must still select the minimal agent.
- Required binaries and assets are present, and pins are compared when the
  external config provides them:
  - the Spore binary and its SHA-256 from `versions.spore_binary` /
    `versions.spore_sha256` (both pins are required);
  - `~/.local/bin/pig-plugins` (required; compared to
    `versions.pig_plugins_sha256` only when that pin is present);
  - the external Node runtime at `benchmark/tooling/runtime/node` (required;
    no hash-pin comparison);
  - the pig-plugins prompt/skill assets (required; digest compared to
    `versions.pig_plugins_assets_sha256` only when that pin is present).
- The dataset is a readable git checkout at exactly the pinned revision, is
  clean, and contains a `task.toml` for every pilot task.
- Unless `--no-tools-check` is given, `harbor` and `docker` are on `PATH`. A
  failing `harbor --version` or an output that does not contain the external
  config's `versions.harbor` pin is a warning; missing tools are errors.
- Host Python and platform are recorded as facts.

`check` exits 0 only when `ready: yes` (no errors). Warnings do not make it
unready. Use `--json` for a machine-readable `ready` / `errors` / `warnings` /
`facts` object. The text output shows the external commit, dirty flag, source
fingerprint, dataset revision, Spore and pig-plugins SHA-256 values, whether
auth was supplied, and the Harbor/Docker paths or versions.

`--no-tools-check` skips only the Harbor/Docker lookup. It is an escape hatch for
environments that manage those tools elsewhere; it does not make a paid run
safe or verify that containers can start.

## Plan: `plan`

`plan` performs the same read-only preflight but treats *no auth path supplied*
as a warning instead of an error. An explicitly supplied path that does not
exist is still an error, matching `check`. It then prints the experiment, model,
reasoning, harnesses, task count, attempts, expected attempts, resolved paths,
and the batch/task breakdown.

```sh
python3 -m benchmarks.pig_spore plan
python3 -m benchmarks.pig_spore plan --json
```

It exits 0 even when the preflight is not ready, so always read the reported
errors. Its JSON includes `"paid_run_started": false`, and the text output ends
with:

```text
Plan only. No model calls were made and no paid run was started.
```

With the checked-in config, the plan is two batches (`001`, `002`) of one task
each; each batch expects two attempts, one per harness.

## Paid run: `run`

A plain `run` does not start anything. It prints the plan and tells you to add
`--execute --confirm-paid-run` and supply the auth file. A paid run starts only
when both flags are present **and** a fresh preflight with auth is ready.

Useful run options:

- `--run-dir PATH` — use an explicit run directory. It may be new or already
  exist, but must be empty except for a leftover `.runner.lock`; any other entry
  is rejected. Even without `--run-id`, the final directory name must be a valid
  run id.
- `--run-id ID` — choose the run directory name under the configured output
  root. The directory must not already exist. An id must start with a letter or
  digit and contain only letters, digits, `.`, `_`, or `-`. This option is
  accepted by `run` only. If both `--run-dir` and `--run-id` are given, the id
  must equal the resolved directory name.
- `--no-tools-check` — skip the Harbor/Docker lookup in preflight.

Without either `--run-dir` or `--run-id`, the run directory is
`<output_root>/<UTC timestamp>-<experiment>` (with a numeric suffix if needed);
with `--run-id`, it is `<output_root>/<id>`. The default output root is
`benchmarks/pig_spore/runs`, which is gitignored. A run directory may not be
inside the external benchmark repository or the task dataset.

The wrapper runs batches sequentially. For each batch it stages an external
config with this benchmark's provider, model, reasoning, harnesses, attempts,
experiment name, and that batch's tasks; the staged file is kept at
`batches/<batch>/inputs/external-config.json` and is not overwritten on resume.
It then invokes the external runner from the external checkout, roughly:

```sh
python -m benchmark.parallel \
  --config <run>/batches/NNN/inputs/external-config.json \
  --output <run>/batches/NNN/external \
  --dataset <dataset path> \
  --workers-per-harness <N> \
  --auth-file <auth path> \
  --min-login-hours <H> \
  [--resume]
```

Harbor job output and external state live under that batch's `external/`
directory; the wrapper appends the external process output to
`batches/NNN/logs/stdout.log` and `stderr.log`. It polls the external
`state.json`, updates the checkpoint and milestone journal, and stops early on
a blocked, failed, interrupted, or (by default) rate-limited batch.

A paid run (`--execute`) exits 0 only if the final checkpoint status is
`complete`. Any other status exits 1, and configuration/preflight/checkpoint
errors exit 2. The no-cost `run` preview exits 0 even when its preflight report
contains errors; read that report rather than relying on the exit status.

## Resume: `resume`

`--run-dir` is required. Without `--execute`, `resume` only prints a preview;
it does not read or modify the run and exits 0. With `--execute
--confirm-paid-run` it re-runs preflight (including auth) and then resumes.

Resume is allowed only if all of these are unchanged:

- the benchmark config digest;
- the external source fingerprint;
- the pinned dataset revision;
- the **path** to the auth file (not its contents or validity).

It also refuses to continue if a non-pending batch has no external `state.json`.
Completed and `exhausted` batches are skipped, not revalidated: resume trusts
their checkpoint phase and does not re-read their external state, expected
attempts, or artifacts. Blocked batches stop the resume for inspection. A batch
that recorded a rate-limit event additionally requires `--retry-rate-limited`;
use that only after verifying the account is safe. The external runner is passed
`--resume` when a batch has durable state.

Relative paths in the config are resolved from the selected config file's
directory for `external.repo` and `output_root`; `dataset.path` is resolved from
the external repo.

`run` and `resume` take an advisory `flock` on `<run>/.runner.lock`; a second
wrapper process using the same lock fails with exit 2. The lock file is left on
disk, so its presence does not mean a run is active, and the lock does not stop
other tools from reading or changing the directory. Previews and `analyze` do
not take the lock. If the checkpoint already says the run is complete, `resume`
reports that and exits 0 without revalidating batch artifacts.

Auth expiry is enforced by the external runner using
`auth.min_login_hours` (default 12). If the login is too close to expiry, the
external runner refuses to start. Refreshing inside a container is unsafe for
the rotating token; sign in again on the host instead.

## Analysis: `analyze`

`analyze` reads recorded artifacts only; it makes no model calls and needs no
network. It accepts either:

- a managed run directory containing `checkpoint.json` and
  `inputs/config.json`; or
- an external results directory or `state.json` written by
  `benchmark.parallel`.

For a managed run the default output is `<run>/analysis/`. For an external
input it is `benchmarks/pig_spore/runs/analysis-<name>-<UTC timestamp>/`. Use
`--output PATH` to choose another directory.

Each analysis writes:

- `summary.json` — structured results, including expected/observed/graded
  counts, `scheduled_complete` and `graded_complete`, per-harness summaries,
  paired comparisons, per-attempt rows, milestones, sources, warnings, and
  integrity errors. The saved config is passed through a small fixed key
  denylist (`auth_file`, `api_key`, `access`, `refresh`, `credential`), not a
  general secret scanner.
- `report.md` — the human-readable tables, including an efficiency-observations
  table for requests, thinking characters, failure classes, and product/test
  files changed. Its title includes `INTERIM` unless the analysis is
  graded-complete (all expected attempts graded, with no integrity errors).
- `attempts.csv` — one row per expected attempt, including missing attempts,
  with outcome, reward, rate-limit counts, timing, token metrics, metric source,
  exception type, and evidence path. Available traces also add provider request
  counts, thinking characters/events, failed-tool classes (`no_match`,
  `sigpipe`, `range_denied`, `real_failure`, `timeout`), and product/test file
  lists from the captured diff.
- `tools.csv` — tool counters and success rates per harness/task/attempt/tool.

Exit behavior:

- 0 on a normal analysis, including an interim analysis;
- 1 with `--require-complete` when not every expected attempt is graded;
- 2 if integrity errors are found, or if the input cannot be analyzed.

`--require-complete` requires a graded-complete analysis: every expected attempt
has a verifier reward and there are no integrity errors. It does **not** require
every task to pass; a verifier failure is still graded.

The report deliberately does not invent outcomes:

- Missing, running, interrupted, blocked, and rate-limited attempts are reported
  as such and are not counted as passes or failures.
- Token sums cover only attempts with complete usage records. Missing counters
  stay `n/a`; they are not replaced with zero.
- The metrics fallback chain is normalized trace, Spore raw protocol log,
  `metrics.json`, then Harbor result statistics. Fallback sources can emit
  warnings and may leave cache write or other fields unknown.
- Cache read/write counters are cumulative per-request counters, not unique
  context, and the report is not a dollar estimate.
- Tool success means the harness reported completion, not that a change was
  correct.

For a managed run, the batch-coverage check compares the checkpoint's batch
task lists with the config snapshot; it does not require every batch to have a
readable external `state.json`, validate checkpoint phases, or prove that each
batch's expected attempts were all recorded. Missing batch state is a warning,
and its attempts are reported as missing. For an external `state.json`, even
that batch-coverage check and the milestone journal are unavailable; the report
says so instead of fabricating a timeline.

## External harness-benchmark dependency

The dependency is **not vendored** and is not installed automatically. It is a
separate checkout configured by `external.repo` and `external.config` in
[`benchmark.json`](benchmark.json). The default `external.repo` is
`../../../harness-benchmark`, resolved relative to this directory; in this
repository layout that is a `harness-benchmark` checkout beside the Spore
checkout. Point `--external-repo` at another location if needed.

The external checkout must provide the runner, adapters, auth helpers, model
metadata, and runner config. Preflight requires these files:

```text
benchmark/parallel.py
benchmark/pilot.py
benchmark/config.py
benchmark/config.json
benchmark/metrics.py
benchmark/trace.py
benchmark/subscription_smoke.py
benchmark/opencode_auth.py
benchmark/provider_models.py
benchmark/adapters/base_cli.py
benchmark/adapters/install.py
benchmark/adapters/spore.py
benchmark/adapters/spore_bridge.py
benchmark/adapters/pig_plugins.py
benchmark/adapters/pig.py
```

Its `benchmark/config.json` supplies the allowed providers and agent hosts, the
Harbor version pin (warning-only), and the binary/asset pins. The Spore SHA-256
pin is required; the pig-plugins SHA-256 and asset-digest pins are compared only
when present. It also supplies the source path for the pig-plugins prompt/skill
assets. The asset digest is computed over `prompts/agent/*.md` and all files
under `skills/`, using each relative path and file contents. The benchmark
config here remains authoritative for the experiment's model, reasoning,
harness list, attempts, and pilot tasks; the wrapper overwrites those fields in
the staged external config.

The external `benchmark/adapters/spore_bridge.py` must still contain the
integration markers `--workspace`, `--backend none`, `--profile yolo`,
`--permission-mode yolo`, `--tools-profile minimal`, `--no-auto-resume`,
`--no-delegate`, and `--act`. The check is a literal substring check for each
token (`--backend` and `none` are checked separately), not a semantic flag
parser. The pig adapter must still select `PigPluginsMinimalAgent` with
`--profile minimal`, and the pilot must select the Spore agent and the minimal
pig agent. Preflight fails if those markers disappear, because the safety and
comparison assumptions would no longer hold.

### Dirty checkouts and the source fingerprint

A dirty external checkout is allowed, but it is not reproducible from its git
commit alone. Preflight therefore computes a SHA-256 source fingerprint over the
relative path and bytes of every required runner/adapter file, the Node runtime
when present, and the pig-plugins prompt/skill assets. It records the
runner/adapter per-file hashes, the asset digest, and the combined fingerprint
in the preflight facts and the run manifest, alongside the external git commit
and dirty flag. The git facts include the dirty path list (capped at 200
entries, with a truncation flag).

Consequences:

- A dirty checkout produces a warning, not a failure.
- `resume` requires the exact same source fingerprint. Editing any fingerprinted
  runner, adapter, runtime, or asset file blocks resume; use a new run directory
  (or restore the recorded source).
- The fingerprint only covers the listed files, the Node runtime, and the pig
  assets. Other files in the external checkout, and the host's Docker/Harbor
  installation, are outside it.
- The external config's SHA-256 is also recorded in the manifest. Starting a new
  run after changing external pins is expected; resuming an old run with changed
  source is not.

The external runner has its own durable state and its own fingerprint checks.
The wrapper's `checkpoint.json`, manifest, and milestone journal are the
authoritative wrapper-level record of what was observed.

## Credentials safety

The wrapper accepts an auth file path via `--auth-file` or the configured
environment variable (`SPORE_BENCH_AUTH_FILE`). The explicit flag wins. If a
path is supplied, the wrapper requires it to exist and warns if group/other
permissions are set; use `chmod 600`. `check` and paid runs also require that
some auth path was supplied.

The wrapper **never copies or reads the auth file's contents**. It passes the
path to the external runner, and the staged external config has its
`auth_file` field removed. The wrapper records only:

- whether auth was supplied;
- the file mode;
- a SHA-256 of the path string, in the manifest and checkpoint.

The external runner is responsible for reading the credential store and for
providing credentials to the disposable container. The external Spore adapter
uploads a derived access credential into the container and intentionally does
not forward the rotating refresh token. Review the external checkout if you
need to audit that path; the source fingerprint identifies which checkout was
used.

New run directories are created with owner-only permissions; JSON artifacts and
`report.md` use mode `0600`, but the run directory is still sensitive: external
`state.json`, logs, agent traces, and job output may contain host paths, task
content, and agent transcripts, but they are not a complete prompt or
transcript record. The managed analysis applies a small fixed key-name denylist
(`auth_file`, `api_key`, `access`, `refresh`, `credential`) only to its saved
config snapshot; it does not scan values or other keys, and raw external
artifacts remain as produced. Do not commit or publish a run directory. The
local `runs/` directory is gitignored, but an explicit `--run-dir` elsewhere is
your responsibility.

Changing the auth file path between run and resume is treated as a different
run and is blocked. Changing the file contents does not invalidate the run
identity, but the external runner still performs its own credential and expiry
checks.

## Harbor, containers, and no nested sandbox

The wrapper never starts Harbor jobs or Docker containers itself. Its only
direct Harbor invocation is a read-only `harbor --version` probe during
preflight (unless `--no-tools-check` is given); it never invokes `docker`, and
the probe does not start a job or container. Otherwise it invokes the external
`benchmark.parallel` runner, which calls `harbor run` for every task/harness
attempt. Harbor creates the disposable task container, copies/handles the task
workspace, runs the installed agent, and enforces the external config's agent
host allowlist. For this provider, `opencode.ai` must be allowed.

Requirements and limits:

- `harbor` and `docker` must be on `PATH` for a normal preflight and a live run.
  Preflight only verifies their presence (and attempts `harbor --version`); it
  does not prove that the Docker daemon can start a container.
- The external config's Harbor version pin is a warning-only check. A missing or
  incompatible Harbor can still fail at run time.
- Preflight requires the external config to declare concurrency 1, and the
  wrapper stages concurrency 1. The external runner still creates one lane per
  harness/worker; `workers_per_harness` changes actual overlap, latency, and
  token counts.
- Spore deliberately runs with `--backend none`, `--profile yolo`,
  `--permission-mode yolo`, `--tools-profile minimal`, `--no-auto-resume`,
  `--no-delegate`, and `--act`. **No nested sandbox is created.** This is safe
  only inside the disposable Harbor task container.
- The pig-plugins baseline uses its `minimal` profile and does not get a
  different container policy.
- Harbor owns container and network policy, not this wrapper. If you point
  `--external-repo` at modified code or bypass Harbor, the safety assumptions
  in this document no longer apply.

## Model settings and configuration

[`benchmark.json`](benchmark.json) is validated before every `check`, `plan`,
`run`, or `resume`. The provider must be `opencode-go` because the external
Spore adapter supports only that provider. The current settings are:

| Setting | Current value | Notes |
|---|---|---|
| `model` | `deepseek-v4.1-flash` | Passed through to both harnesses |
| `reasoning` | `medium` | One of `default`, `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max` |
| `harnesses` | `pig-plugins (minimal)`, `spore` | Must be exactly these two |
| `attempts` | `1` | Per task/harness; allowed range 1–20 |
| `batching.task_batch_size` | `1` | Tasks per wrapper batch, 1–100 |
| `batching.workers_per_harness` | `1` | External lanes per harness, 1–3 |
| `batching.poll_seconds` | `5` | Checkpoint polling interval |
| `batching.stop_on_rate_limit` | `true` | Stop the run on a rate-limited batch |
| `batching.batch_timeout_seconds` | `null` | No per-batch timeout by default |
| `dataset.revision` | `66f92766...` | Exact external dataset checkout |
| `auth.min_login_hours` | `12` | Passed to the external runner's login check |
| `output_root` | `runs` | Relative to this directory |

The model and reasoning are **requested settings**, not proof of server-side
enforcement. The external adapters pass them to each harness:

- Spore receives `--model <model>` and, unless reasoning is `default`,
  `--thinking-level <level>`; `off` is translated to Spore's `none`.
- Pig receives `<provider>/<model>` and, unless reasoning is `default`,
  `--thinking <level>`; `off` is passed as `off`.

The wrapper does not clamp, downgrade, or substitute an unsupported level. A
model/level combination that the harness or provider rejects is recorded as a
failed or ungraded attempt. Treat the recorded reasoning as the label that was
requested, not as proof that the provider applied it.

`batch_timeout_seconds` defaults to `null`, so a stuck external batch can wait
indefinitely. Set a finite timeout if you need a hard upper bound; on timeout the
wrapper terminates the external process group and marks the batch failed.

## Outputs

A managed run is laid out as follows (the exact external subdirectories are
owned by the external runner):

```text
benchmarks/pig_spore/runs/<run-id>/
  .runner.lock                 # advisory flock for run/resume; stale file is not a live run
  checkpoint.json              # durable status, digests, batches, progress
  milestones.jsonl             # append-only observed events (deduplicated)
  inputs/
    config.json                # snapshot of benchmark.json
    manifest.json              # external source fingerprint, pins, auth facts
  batches/001/
    inputs/
      external-config.json     # staged config for this batch
      batch.json               # tasks and expected attempt count
    logs/
      stdout.log               # appended external process output
      stderr.log
    external/
      state.json               # external runner's durable attempt state
      workers/                 # per-lane state and logs
      jobs/                    # Harbor job output and result.json
  analysis/                    # created by `analyze`
    summary.json
    report.md
    attempts.csv
    tools.csv
```

The manifest records the config path and digest, external repo and config SHA,
source fingerprint and per-file hashes, pig asset digest, external git state,
dataset facts, binary/tool checks, host facts, auth metadata, and preflight
warnings. It is a record of the start of the run; the external checkout can
change afterward, which is why resume revalidates the source fingerprint.

Batch phases are `pending`, `running`, `complete`, `exhausted`, `rate_limited`,
`blocked`, `failed`, and `interrupted`. `exhausted` means every attempt reached
a final external state but at least one has no graded reward. `resume` skips
`complete` and `exhausted` batches; it does not retry them or re-read their
saved state or artifacts.

Possible final checkpoint statuses:

| Status | Meaning |
|---|---|
| `complete` | Every batch completed and every expected attempt is graded |
| `incomplete` | A batch is still pending or running |
| `rate_limited` | At least one batch recorded a rate-limit event |
| `blocked` | At least one batch needs operator inspection: missing state, unexpected records, or a clean exit without complete results |
| `failed` | A batch failed or timed out |
| `interrupted` | The wrapper received an interrupt |
| `ungraded` | All batches are final, but not every attempt is graded |

`graded` includes verifier failures (reward 0); `ungraded` means no verifier
reward was recorded. A completed run can therefore contain failing tasks.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | `check` ready; `plan` completed; `run`/`resume` preview without `--execute`; paid `run`/`resume` status `complete`; `analyze` succeeded |
| 1 | `check` not ready; paid `run`/`resume` not complete; `analyze --require-complete` found ungraded attempts |
| 2 | Config, preflight, external, checkpoint, resume, or analysis error; also `--execute` without `--confirm-paid-run` and analysis integrity errors |
| 130 | Keyboard interrupt. If checkpoint state exists, the run can usually be resumed; a batch interrupted mid-execution is recorded as `interrupted`. An interrupt before the checkpoint is written (for example during config loading or preflight) leaves no run to resume and may leave a partial run directory. |

## Limitations

- **Small sample, no statistical power.** Two tasks and one attempt are a smoke
  test. They cannot establish a general harness ranking; the two tasks are a
  smoke-sized sample from an existing experiment, not a powered sample.
- **External dependency drift.** Declared pins and required files are checked,
  but the external checkout, Harbor, Docker, provider service, and model
  behavior can still change. Use `check` again before every paid run.
- **Dirty fingerprint scope.** The source fingerprint covers the required files,
  Node runtime, and pig assets only. Other untracked checkout files or host tool
  versions are not covered, and a dirty checkout cannot be recreated from git
  alone.
- **No nested sandbox.** Spore's yolo/minimal settings assume the outer Harbor
  container is disposable and correctly isolated. Do not run outside that
  boundary.
- **Requested, not enforced, model settings.** Reasoning and model labels are
  passed through. The benchmark does not prove provider-side enforcement.
- **Batching changes measurements.** Parallel lanes, task batching, retries, and
  rate limits affect latency and token counts. Token totals are only comparable
  across attempts with complete metrics.
- **Token and cache accounting is partial.** Cache counters are cumulative
  per-request values, not unique context, and there is no dollar estimate.
  Missing values remain `n/a`; fallback sources may not provide cache write at
  all. The available artifacts do not include the full input prompt or a
  complete model transcript (Spore does not expose them), so no input-token
  source breakdown is fabricated.
- **Ungraded is not a failure or a pass.** Missing, running, interrupted,
  blocked, and rate-limited attempts are reported separately. An interim report
  is not a final result.
- **No wrapper-level retries or cleanup.** The wrapper stops on blocked, failed,
  and (by default) rate-limited batches. The external runner has its own bounded
  retry behavior; the wrapper does not add one. `resume` requires an operator,
  and `--retry-rate-limited` is a deliberate override. Harbor containers are
  disposable, but run artifacts remain on disk until you delete them.
- **External-state analysis is weaker.** Analyzing a raw external `state.json`
  has no managed milestone journal or batch-coverage integrity checks.
- **Task outcomes only.** A passing verifier is evidence for one task, not a
  measure of code quality, maintainability, or production throughput.
