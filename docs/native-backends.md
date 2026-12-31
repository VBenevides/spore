# Composable Spore backends (experimental)

`--agent-backend` selects agent components. It is independent of `--backend`,
which continues to select the execution sandbox. The default is `spore-regular`;
neither preset requires Node or an installed Pi SDK.

## Direct implementation

`spore-slim` is a Spore backend derived from Pi **1.10.0**, not the actual Pi SDK.
Prompts, schemas, truncation, the loop, compaction, and Chat Completions formatting
run inside the Spore binary. Neither Node nor an installed Pi package is required.
The backend does not load SDK code or install packages.

The agent identifies as **Spore**. Its documentation hints use installed Spore
help or a source checkout that the user provides. The hints do not assume that
the current project contains Spore source files. They do not direct the agent to
Pi documentation, configuration, extensions, or environment variables.

The pinned upstream prompt/tool/summary contract and source-file hashes are in
`internal/agent/data/pi_contract.json`. `pi-native/package-lock.json` is an
optional development reference for actual-Pi comparisons, not a runtime input.
`--pi-sdk` remains accepted for old launch scripts but is deprecated and ignored.
Metadata reports `pi_sdk_ignored` when supplied. Spore does not execute code at
that path. The reference filenames, source hashes, and license notice retain
upstream attribution.
See [Pi attribution](pi-native-NOTICE.md).

## Select a preset or individual components

In `/settings`, open **AI Capabilities → General → Backend**. Select
`spore-slim` or `spore-regular`. The choice persists in the private user
`config.yml` across sessions. Selecting a preset clears individual component
overrides. Spore restarts in place after active turns and jobs finish, keeping
the current session and conversation. This restart replaces old backend CLI
overrides. Explicit launch flags still override the saved default on a new launch.
Backend changes preserve the selected provider, model, credential identity, and reasoning settings.
The execution sandbox, approvals, and credentials do not change.

These flags work with `spore` and `spore-server`:

```sh
spore --agent-backend spore-regular
spore --agent-backend spore-slim
spore --agent-backend spore-regular \
  --system-prompt-source spore-slim --instructions-source spore-slim
spore --agent-backend spore-slim \
  --agent-loop-source spore-regular --context-source spore-regular
```

Keep the same explicit provider, model, reasoning effort, permission mode,
approvals, sandbox, and workspace flags for comparisons. Presets do not select
those settings. Both presets support every registered provider: `claude`,
`anthropic`, `codex`, `openai`, `openai-compatible`, `commandcode`,
`commandcode-sub`, `opencode`, and `opencode-go`. The selected route keeps its
API-key or subscription authentication. No transport override is required.
Backend changes do not select another provider or billing route.

| CLI selector | Selected component |
| --- | --- |
| `--system-prompt-source` | Select the base prompt. The rewrite omits the project snapshot. |
| `--instructions-source` | Select workflow/tool guidance. The rewrite omits the native workflow, dynamic tool prompt, skill-name list, and ADHD instructions. |
| `--tools-source` | Tool implementations and tool set |
| `--tool-schemas-source` | Tool names, descriptions and parameter schemas |
| `--tool-output-source` | Model-visible tool output formatting |
| `--agent-loop-source` | Agent loop implementation |
| `--context-source` | Context cut points and summarization |
| `--transport-source` | Provider HTTP/stream implementation |

Every selector accepts `spore-regular` or `spore-slim`. Legacy names remain input
aliases: `spore-native` selects `spore-regular`, and `pi-rewrite` or `pi-native`
selects `spore-slim`. JSON/YAML configurations and saved settings accept these
aliases. New saves, state snapshots, and journal metadata use the canonical names.
The default remains `spore-regular`.

Unset selectors inherit the preset, except tool output. Both presets use regular
output by default, including bounded changed-line previews and recovery metadata.
Tool schemas inherit an explicit tools source unless individually overridden.
An explicit `--tool-output-source spore-slim` or saved output override retains the
legacy format. Output selection does not change the loop or context policy.
The host still controls explicit system/custom prompt overrides and reviewed
project reference text. Shared host guidance directs both presets to use supplied
facts for dates, versions, paths, and data. It requires reports of conflicting or
missing facts. Task evidence cannot override host policy. The pinned upstream
prompt remains unchanged. Actual model compliance is not measured by prompt tests.

Slim provides `read`, `bash`, `edit`, and `write` within the configured allowlist.
Regular is a superset of this shared core: both accept camelCase edit batches and
second-based shell timeouts. Regular retains multi-file editing, millisecond
timeouts, native output metadata, and its extended tools. Legacy snake_case edit
calls remain accepted. See the [shared tool interface](tool-interface.md).

Slim schema/output overrides affect only the four shared tools. Other regular
tools keep their native interfaces. Search, jobs, services, discovery, and optional
delegation do not need to be removed. Selecting slim tool implementations still
selects the four-tool subset and never grants new execution permissions.

For example, keep regular's capabilities with slim core schemas:

```sh
spore --agent-backend spore-regular --tool-schemas-source spore-slim
```

## Rewrite loop and host boundary

The rewrite loop is model → guarded tools → model, without native completion
reminders or the text-continuation loop. It forwards steering between completions.
Spore validates and journals calls before execution. Duplicate IDs, truncated tool
arguments, and authorization failures cannot execute tools.

The rewrite loop owns one retry budget (`provider_retries`) with exponential
backoff. Transport retries do not multiply it. Summaries run without reasoning
or tools. Main-turn reasoning is unchanged. Cancellation interrupts HTTP, tools,
and retry backoff. Usage includes each successful summary request.

Slim context keeps its Pi cut points, structured summary prompts, and
deterministic file lists for forced and manual compaction. Automatic threshold
compaction summarizes an immutable snapshot of earlier interactions in the
background while the current interaction continues, then merges the compacted
older prefix with the complete current interaction when it finishes. This
applies to both presets and mixed loop/context selections. Both presets use the
same live host compaction trigger: the lowest enabled percentage,
absolute-token, or window-minus-reserve limit. Provider-measured prompt tokens,
including cached input, plus the reply output control the trigger. The full
request estimate is only a fallback until normal usage is available, or
immediately after a projection changes the context level.

The configured recent-token budget also applies to slim context. Runtime changes
apply without rebuilding its context wrapper. These rules also cover mixed loop
and context selections. A context-limit rejection still permits one
compact-and-retry recovery. Partial, empty, or tool-calling summaries cannot
replace context.

Manual `/compact` in a slim session summarizes the active provider view, not the
full journal, and writes a new projection checkpoint. Archived journal pages
stay unchanged. Slim compaction is an ephemeral provider projection, journaled
with the exact composition and durable-history-prefix hash. It is restored only
if both match.
A change of model, context window, output limit, or retry budget keeps it.
Legacy SDK projections cannot be mistaken for native projections. History,
permissions and edit grants are never reconstructed from a summary.

### Intentional differences from standalone Pi

- Host authorization, approvals, sandboxing, credentials and reviewed instruction
  loading remain Spore-owned. No automatic discovery of arbitrary Pi extensions,
  skills, templates, global auth or project executable code.
- Text-only tools. Conversation attachments use the selected provider's image
  support and the existing image validation and limits. Raw UTF-8 snapshots are
  bounded to 1 MiB. Pi-style reads show plain text with 2,000-line / 50 KiB caps.
  Only fully visible lines authorize edits. Invalid/nonpositive range values
  are rejected rather than applying JavaScript slice coercions.
- Edits use Pi's exact replacement schema but host version/read-range checks.
  Hidden host post-edit previews grant no fresh receipt. Reread before editing.
  A successful `write` records a receipt for the text that the model supplied,
  unless the file is over 50 KiB or 2,000 lines or holds a NUL byte.
- Bash uses host execution/timeout/process policy and retained captures. Errors
  preserve stderr and status. Pi's no-default-timeout behavior is not adopted.
- Truncation cannot retain edit rights to hidden content. Truncated shell output
  conservatively revokes receipts, including shell-generated receipts.
- Transport shares the pooled HTTP/SSE implementation. Chat Completions
  uses Pi text parts, null empty assistant content, reasoning replay, token-limit
  spelling, usage streaming, and no Spore cache-routing key. OpenCode retains
  its accepted `max_tokens` field. CommandCode payload parity has an offline
  fixture captured from actual Pi. Messages, Responses, and Generate use their
  provider-specific adapters. Responses replay data stays in the journal and
  provider requests, not in summary text. Subscription refresh, account headers,
  credential isolation, and cancellation remain unchanged.
- Model-facing identity and documentation hints describe Spore, not Pi.
  The rewrite omits unavailable process-local `PI_*` environment hints.
  The pinned upstream contract remains unchanged for reference comparisons.
- This is a supported-subset port, not a byte-identical standalone Pi runtime.
  Keep actual Pi as the external behavioral and cost reference.

## Comparison metadata and offline validation

The initialization/state snapshot contains `agent_backend`; new session headers
also contain `agent_backend` metadata, without adding a record or changing prompt
IDs. Resuming an existing journal does not rewrite it; use the snapshot for the
current composition. These include resolved component sources,
Spore and pinned-reference versions, the embedded-contract and implementation
hashes, `implementation: go-pi-v1` (slim compositions), `node_required: false`, host adapters, and
session/retry/context ownership. The implementation ID and `pi_*` provenance
fields remain stable. The contract lists upstream source-file hashes. These
provide provenance, not a complete dependency-tree integrity attestation.

A legacy component label alone does not invalidate a saved native projection.
Restore normalizes only the known component names in its composition identity.
Prompts, tools, and the durable history prefix must still match.
A real component or prompt change still invalidates the projection without
removing conversation history. Pi provenance fields and reference paths retain
their existing names.

Label new benchmarks as `spore-slim` or `spore-regular`. Preserve historical
`pi-rewrite`, `pi-native`, and `spore-native` results under their original labels.
Do not treat the rename as evidence of a speed or cost improvement.
Keep the installed binary hash alongside benchmark results.

All integration tests are offline and enabled by default:

```sh
go test -tags grammar_subset,grammar_subset_bash ./internal/agent ./internal/tools ./internal/harness ./internal/models
```

These use offline mock providers and a loopback HTTP fixture, not paid provider
requests. Compare complete benchmark runs only after the desired fidelity boundary
has been validated; do not substitute this experimental composition for saved Pi
results without disclosing the host adapters.
