# Accuracy and cost workflow

The target is equal verifier correctness with lower cost and less repeated work. Tool count alone is not the acceptance criterion.

## Changes and expected effects

| Change | Mechanism | Expected effect |
|---|---|---|
| Control inspection and failure scope | Edit once contract and callers are clear. Check baseline evidence before expanding scope for test failures; do not treat a failure as unrelated without evidence. Reuse the existing test runner/setup and retain regression tests. | Fewer unrelated exploration turns and test-bootstrap failures; requires benchmark validation. |
| Plan API semantics before edits | Default guidance names missing objects, missing fields, falsy values, and callers. | Fewer partial fixes and regression-driven test loops. |
| Batch independent inspection | Group related searches and batch independent reads with relevant ranges. Existing read-only scheduling enforces mutation barriers. | Fewer model round trips and smaller results. |
| Reuse verified read ranges | Backend edit results map unchanged inspected lines to the committed version, including line-count changes. | Fewer rereads without authorizing external changes. |
| Batch related edits | Optional `files[]` preflights up to 16 files and 64 hunks before ordered commits. | Fewer model round trips for one change-set. |
| Prefer native search | Search is enabled and eager in factory defaults. Exact old factory lists migrate, while custom restrictions stay intact. | Avoid missing-rg retries and discovery overhead. |
| Bound known command output | Mocha spec/dot output retains totals. Failed commands and large stderr use bounded previews with raw recovery. | Less log output accumulates in later requests without losing failure evidence. |
| Separate test outcomes | Reports count jobs start commands and preserve tool, process, and detected runner outcomes separately. | Avoid false zero-test counts and false success claims from pipelines. |
| Retain compaction evidence | Sequential summaries retain decisions, rejected alternatives, inspected ranges, changed files, tests, environment limits, and the next action. | Less reconstruction after compaction. This is not a proven reduction in rework. |
| Reuse only valid verification | Existing guidance requires relevant changes or failures before another verification pass. Summaries identify invalidated evidence. | Fewer repeated suites without treating stale results as current. |
| Preserve search status | Only an unambiguous simple search with empty stderr treats exit 1 as no-match. | Avoid false failure recovery without hiding failures in compound commands. |
| Remember environment limits | After a missing tool, use an available fallback until the environment changes. | Fewer repeated missing-command calls. |
| Preserve process lifetimes | Jobs block in their turn. Services persist across turns and end with the session. Dependencies stop tests when their provider fails. | Avoid process-related stalls and lost database dependencies. |
| Limit instruction growth | Shorter base guidance and a shorter bash description offset the concrete workflow guidance. Source-byte and prompt-size tests guard instruction growth. | Lower repeated static overhead for these changed instructions. |
| Compare reasoning settings explicitly | Use a separate lower-reasoning experiment without changing the default. | Measure whether output savings outweigh extra errors or rework. |

These are expected effects, not measured improvements against Pi. Prompt tests verify the guidance contract, not model adherence.

## Output and safety boundaries

Reduction changes presentation, not execution. It never rewrites a command or installs a missing test runner. The caller chooses whether to use `npx`.

1. Prefer an available local test runner.
2. Use the raw-capture reference to recover reduced output.
3. Preserve stderr and inspect failures.
4. Use `reduce_output: false` when exact visible output is needed.

Recognized simple test commands use an 8 KiB stdout preview and 120 head/tail lines, with up to 100 additional diagnostic lines before the byte bound. Other recognized commands retain their 32 KiB/400-line budgets. These are presentation limits, not execution limits; full captures retain stdout, stderr, and exit status. Long diagnostics can still require reading the capture.

Unknown shell syntax, other compounds, pipelines, and already truncated output stay outside reduction. Failed commands retain diagnostics within output bounds and keep raw evidence. Quotes remain unsupported, while simple Mocha file globs are eligible. This presentation classifier does not grant permissions or parse arbitrary shell syntax.

A search wrapped in unsupported syntax may remain a tool failure even when its exit code means no-match. This conservative result is preferable to hiding another command's failure.

Read-range guards, exact-version checks, cancellation, and backend permissions remain enforced. Legacy single-file edits still work. Multi-file batches do not promise cross-file atomicity. Interrupted batches can require a reread to establish actual file state. A historical summary does not authorize a new edit. Do not add blanket bans on rereads or hard tool-call caps.

## Timing counters

Set `SPORE_UI_TIMING=1` to record timings. Profiling is off by default. The client prints the interface timings when it exits, followed by one server line:

```text
server timing: loop_longest_ms=1.2 secret_scans=5 secret_scan_total_ms=11.2 secret_scan_longest_ms=10.2 content_cache_hits=0
```

| Field | Meaning |
| --- | --- |
| `loop_longest_ms` | The longest time the server loop worked before it could wait for events again. A high value means that requests and cancellation waited. |
| `secret_scans` | The number of secret scans of the workspace. |
| `secret_scan_total_ms`, `secret_scan_longest_ms` | The total and the longest scan time. |
| `content_cache_hits` | The number of search file reads served from the content cache in the server process. Searches in a separate sandbox process are not counted. |

The line holds fixed names and numbers only. It holds no path, command or file content. A server that is stopped forcibly prints no line.

## CommandCode transport

The `commandcode` API-key identity defaults to `https://api.commandcode.ai/provider/v1/chat/completions`, matching the Pi reference transport. An explicit native endpoint retains the Generate protocol. The separate `commandcode-sub` identity still defaults to `/v1/generate`; credentials and billing identities are not merged or retried across routes. Chat preserves tool calls, reasoning replay (unless disabled), model reasoning effort, usage, and bearer authentication.

Earlier smoke runs used Generate for Spore and Chat Completions for Pi. Matching model and reasoning labels alone did not match transports. Do not attribute cross-transport cost differences solely to prompts or tools.

Malformed streamed JSON remains rejected with the same bounded recovery budget. Session failure diagnostics retain only numeric framing evidence: argument byte length, JSON error position/category, complete leading JSON value count, Chat fragment/index counts, and ID/name/argument field counts. No argument text, call IDs, tool names, credentials, or raw provider error messages are added. This instrumentation does not repair JSON or change stream assembly.

## Controlled comparison

Paid trials need user authorization, credentials, and recorded experiment limits. The current cost work uses user-authorized Spore-only smoke runs with two attempts per task and a one-hour job deadline; it is not a general accuracy evaluation.

1. Freeze the baseline and candidate binaries, adapters, configuration, and output directories.
2. Record binary hashes, revisions, dirty patches, prompt/schema identity where available, and test results.
3. Keep tasks, attempts, provider, model, reasoning, prices, and lane count equal for the primary comparison.
4. Use at least three attempts per cell and retain failed, timed-out, and ungraded attempts.
5. Report verifier outcomes, total cost, cached/uncached input, output, median/max wall time, tools, tests, and repeated-read signals.
6. Label source-character estimates and heuristic counts explicitly.
7. Compare cost only after checking correctness and infrastructure validity.

Use a new output directory for every run. Preserve raw traces. Do not overwrite old results or treat historical runs as controlled evidence for the current patch.

## Optional lower-reasoning arm

The existing model setting and benchmark `--reasoning` override already support this experiment. Keep the product default unchanged.

Prepare two configurations from the same frozen candidate configuration: the current reasoning level and the next lower level supported by that provider/model. Change only reasoning between these arms. Keep lane count, task order, attempts, binaries, prices, and resource limits equal. Do not silently map unsupported levels.

The companion benchmark can print a candidate configuration offline:

```sh
python3 -m benchmark.config --config PATH/experiment.json --reasoning low
```

`low` is an example, not a universal provider setting. Inspect the generated configuration before execution. The print command does not launch trials.

Compare candidate reasoning arms separately from the Pi-versus-Spore comparison. Retain the current default unless the lower level preserves correctness and reduces total cost without unacceptable tail latency. This small task set cannot establish general accuracy parity.
