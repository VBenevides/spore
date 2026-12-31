# OPPI-inspired upgrade results

## Result and limits

All five offline contract tasks completed before and after the upgrades. Shared
core fixtures pass in regular, slim, and supported mixed compositions. Regular
retains its additional tools, batch operations, millisecond timeouts, and metadata.

These are local contract measurements, not an OPPI runtime comparison or a model
quality evaluation. No paid provider, live model, or external benchmark ran.
Provider usage and cost remain `null`. Token estimates are not billed usage.

## Provenance

- Baseline: the historical harness build before the upgrades.
- Combined run: the upgraded harness plus the pending comparison
  tests and refreshed production-source manifest. The run preceded the final
  test-only CLI correction and output-byte instrumentation.
- Baseline source fingerprint:
  `b9ecad9537ce6cf892474d498ba0bd921a1175a6e51d2911e71a9b98867ec39f`.
- Combined source fingerprint:
  `ec0cb2809bc765d40a281baefabe6ef9a8a7a61d31d9737b6193be432701404d`.
- Toolchain: `go1.27.5-X:nodwarf5 linux/amd64`, `CGO_ENABLED=0`,
  tags `grammar_subset,grammar_subset_bash`.
- Pinned Pi contract: version `1.10.0`, contract SHA-256
  `1deef7e313bdd0bbfa8a2e37098448d580df876aba8769213050451d2cd39a9b`.
- OPPI was inspected, not executed. Its published results are not Spore results.

The benchmark fingerprints the revision and tracked and nonignored untracked
files. Its resume identity also includes settings and task definitions. It does
not independently fingerprint the compiler executable. Keep the recorded
compiler and build settings fixed when reproducing the comparison. Changes to
source, prompts, schemas, settings, binaries, or an evaluated OPPI extension
invalidate a comparison; do not reuse old figures after such changes.

Private JSON artifacts are in `.agent-work/todo-solver/results/`:
`oppi-baseline.json`, `oppi-combined.json`, and `oppi-final-checks.json`.
Report files have mode `0600`. The existing results directory has mode `0755`;
filenames are not private. Its permissions were not changed. Reports store output
sizes and hashes, not raw subprocess output or credentials. Raw tool captures
remain host-managed private evidence.

## Combined offline contract tasks

Run with a new artifact path after a source change:

```sh
CGO_ENABLED=0 python3 -B scripts/coding_benchmark.py --output .agent-work/todo-solver/results/oppi-reproduction.json
```

| Task | Before status | After status | Before seconds | After seconds | Runner output bytes, before/after |
| --- | --- | --- | ---: | ---: | ---: |
| Search boundary | completed | completed | 0.313953 | 0.414389 | 152 / 152 |
| Read/write/edit | completed | completed | 0.313655 | 0.414500 | 158 / 158 |
| Diagnostics | completed | completed | 0.463735 | 0.564437 | 172 / 172 |
| Recovery | completed | completed | 0.413624 | 0.564225 | 140 / 140 |
| Context pressure | completed | completed | 0.413615 | 0.563868 | 194 / 194 |

These are single samples of test-command latency, including runner overhead. Every
after sample is slower. Cache and host conditions were not controlled, so the
samples establish neither a speed gain nor a causal performance regression.
Runner output bytes are test summaries, not model-visible tool output.

## Request overhead: isolated and combined changes

`TestOfflineRequestBudgetMatrix` captures complete requests at the provider
boundary with normalized workspace/state paths. Counts are deterministic JSON
bytes, not provider wire bytes. Every row uses one scripted reply. Regular core
schemas remain 2295 bytes; slim schemas remain 2650 bytes.

| Fixture | Before FEAT-05 | After FEAT-05 | Final, including factual guidance |
| --- | ---: | ---: | ---: |
| Empty | 5440 | 5329 | 5552 |
| Small | 5468 | 5357 | 5580 |
| Large | 7521 | 7410 | 7633 |
| Slim | 4470 | 4470 | 4693 |
| Mixed, slim instructions | 4415 | 4415 | 4638 |
| PLAN | 4560 | 4449 | 4672 |
| Deferred web tool | 7251 | 7140 | 7363 |
| Loaded web tool | 7736 | 7625 | 7848 |
| Custom base | 4057 | 3946 | 4169 |
| Unicode path | 5456 | 5345 | 5568 |
| Reviewed reference | 5918 | 5807 | 6030 |
| Skills | 5527 | 5416 | 5639 |
| Child prompt | 5796 | 5685 | 5908 |

The isolated presentation edit saved 111 bytes in eleven rows. Later factual
guidance added 223 bytes to every row. Final requests are therefore larger than
the pre-FEAT-05 baseline. This is a measured tradeoff, not a net cost-saving claim.
See [request overhead](request-overhead.md) for the isolated method.

## Scripted edit/recovery traces

`TestOfflineEditRecoveryComparison` executes two edits through the real agent and
tool boundary. It asserts the final file, exact read/call counts, and absence of
tool errors. The legacy control explicitly inserts a recovery read. The scripts
prescribe these choices; they do not measure a model deciding whether to reread.

| Composition | Cumulative request JSON bytes | Tool text bytes | Model calls | Repair calls | Recovery reads | Fixture microseconds |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Regular default | 17946 | 531 | 4 | 0 | 0 | 4559 |
| Slim default | 14186 | 531 | 4 | 0 | 0 | 2963 |
| Slim, explicit legacy output | 17351 | 84 | 5 | 0 | 1 | 3033 |
| Regular, slim schemas | 19366 | 531 | 4 | 0 | 0 | 3331 |

Cumulative request bytes include repeated conversation history. Tool text counts
each tool message once. Regular previews add tool bytes but permit the scripted
trace without an explicit recovery read. Tiny fixture timings are not provider
latency and are not statistically meaningful. Different schemas and loops make
regular/slim byte totals unsuitable as isolated output-format comparisons.

## Behavior evidence by upgrade

| Upgrade | Evidence and measurement limit |
| --- | --- |
| Foreground capture | Both-end, stream, boundary, failure, raw-recovery, and memory-bound fixtures pass. The preview budget stays 50 KiB / 2000 lines. |
| Argument errors and aliases | Both presets pass malformed, missing, falsy, conflict, duplicate-key, and policy tests. Invalid calls have no effects. Real-model repair rates are unmeasured. |
| Approval-off guidance | Prompt, resume, and policy-change fixtures pass. No additional sandbox or tool authority is granted. Autonomous model compliance is unmeasured. |
| Direct web retrieval | Local/injected transport fixtures cover URL routing, admission, DNS pinning, redirects, TLS, proxies, body limits, cancellation, and private diagnostics. No live egress ran. |
| Shared output | Default and explicit legacy formats, hidden-range receipts, saved settings, resume, and mixed composition pass. CLI initialization now tests the same contract. |
| Presentation and factual guidance | Request-byte deltas appear above. Exact shared guidance and untrusted-evidence fixtures pass. Task quality and factual compliance are unmeasured. |
| Headless progress | 10000 redraws produce one bounded terminal output event in each preset; raw and durable results remain exact. A slow subscriber keeps one latest state. No production coalescer was needed. |
| Image identity | Chat, messages, Generate, and Codex payload fixtures preserve bytes and order with bounded untrusted source labels. Provider interpretation is unmeasured. |
| Write counts | Empty, newline, Unicode, CRLF, large, failed, denied, canceled, and explicit legacy cases pass. Counts require no additional file read. |

`TestRegularKeepsMultiFileEditsAndSubsecondTimeout`,
`TestRegularAdvertisesSlimCoreAndExtensions`, and
`TestCoreOverridesRetainRegularExtensions` pass beside the shared fixtures.
Managed-service comparisons make two HTTP requests to one service, confirm that
shutdown closes its listener, and retain an explicit missing-executable failure.
No unmanaged shell daemon or readiness sleep-poll is used by these new fixtures.

## Verification and exclusions

- All harness packages passed with `CGO_ENABLED=0` and the grammar tags. Sandbox ran
  with inherited `TMPDIR`; other packages used `TMPDIR=/tmp` for socket limits.
- The first full run found one outdated CLI assertion about slim's output
  default. It was corrected to the accepted shared default, an explicit legacy
  override test was added, and the affected server/tools package checks passed.
- `go vet`, `make build-go`, the generated source-list check, and
  `git diff --check` passed. Source generation now includes all five new
  production files in host identity.
- Twelve focused Python benchmark tests passed. System `python3 -m pytest` was
  unavailable; the installed `pytest` executable was the successful fallback.
- A race run was not performed because this verification kept `CGO_ENABLED=0`.
  No separate lint or Python coverage run was performed.
- Optional reference-oracle, retained-heap, and live persistent-shell checks remain
  subject to their existing gates. Their execution is not claimed here.
- SEC-01 remains deferred. The exact secret-scan notice, version, and backend
  are still missing. No scan limits, masks, or refusal controls were weakened.
