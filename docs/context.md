# Context pruning, reserve, and compaction

## Stale tool results

Pruning is enabled by default. It applies the pig-plugins pruning algorithm to the provider view. The newest eight messages and the newest ten tool-call groups stay verbatim. Older results are reduced in two passes: per-tool rules turn superseded reads, edits, searches, and todos into a one-line notice and keep the head and tail of oversized `bash` bodies, then two accumulated budgets bound what is left — failures fit 32,768 characters and successful results fit 65,536, with a 3,072 or 128 character excerpt kept respectively. A pass rewrites nothing until it would save at least 32,000 characters, or unless the request already exceeded the compaction limit. `context_prune.max_chars` remains the explicit ceiling for `bash` bodies. Set `context_prune.enabled` to `false` to preserve the whole model view. `max_chars` accepts 256 through 16,384.

`stale_tool_chars` is the explicit compatibility override. When it is set, its value wins over `context_prune`, including when pruning is disabled; it caps `bash` result bodies to that many characters, keeping their head and tail, and applies on every request. When it is `null`, the `context_prune` setting decides. The host applies this order for startup and runtime model switches.

Pruning keeps call identities, arguments, group structure, user constraints, incomplete groups, and opaque provider payloads. A reduced body names the tool, its original byte count, and the fact that the session journal keeps the full output. It does not change journal records, restored history, archive state, or compaction summaries.

## Compaction limits

Compaction uses the lowest enabled limit:

- `compact_reserve_tokens` defaults to 16,384. The reserve-aware limit is the model context window minus this reserve.
- `compact_threshold_percent` defaults to 80. It limits the trigger to that percentage of the model context window.
- `compact_after_tokens` defaults to 128,000. A positive value is an absolute prompt-token trigger; `0` disables it.
- `compact_keep_recent_tokens` defaults to 20,000. A long active interaction can be split at a complete assistant/tool-result group boundary. The recent tail targets this budget; a single indivisible group can exceed it.
- `compact_summary_tokens` defaults to 16,384. It caps one historical summary. A summary of a prefix inside the active interaction is capped at 8,000 tokens, further limited by the model output limit.

The trigger activates when the context the provider measured for the last answered request reaches or exceeds that limit. For a 500,000-token window, 80 percent, a 512,000-token absolute limit and a 16,384-token reserve, the effective trigger is 400,000. Snapshots include the live compaction policy so the TUI can recompute the hint immediately after a route changes; a client without that policy removes the old hint instead of displaying it next to a different window. The measurement is the provider's prompt total (uncached input plus cache reads and writes) plus the output that request produced. The output reservation is not part of the trigger, so a large `max_output_tokens` no longer compacts a conversation that is still small. The local byte estimate is a conservative fallback (bytes/4 plus per-message overhead), calculated from the pruned model view. It excludes `provider_data`, so encrypted reasoning and duplicated replay items cannot count as prompt text. The trigger uses it only before the route reports usage and for the single request after a checkpoint. A reply that reports no prompt total does not count as a measurement. A larger reserve or a lower percent/absolute limit compacts earlier and leaves more room for the reply and summary transition. All six settings are available in the Compaction tab of `/settings` and apply to the running session. `compact_background` controls whether manual `/compact` runs in a spawned task; prompts submitted during that task wait for it to finish. `compact_parallel_prepare` defaults to `true` and lets automatic preparation run in one owned task while the primary request continues. A blocking checkpoint waits for that task, applies it once, and uses a synchronous summary only when the prepared result is stale or invalid.

The trigger and the footer meter share the same provider measurement. Cached prompt tokens are counted once: routes that include them in their input count (OpenAI chat and Responses) have the cached part subtracted, so `ctx` is uncached input plus cache reads and writes for every provider. The trigger also counts that request's output, so it measures the context the request left behind, while the meter shows the prompt alone. The footer can restore a previous prompt measurement from session history while the new context manager starts without a live route measurement. Until a new reply supplies one, the trigger uses the pruned estimate rather than treating opaque replay bytes as text. That estimate can differ from the footer because byte estimates and provider tokenizers differ.

Pruning runs before the pressure decision. If pruning brings the model view under the trigger, the turn skips compaction and keeps durable history unchanged. A request that remains above the trigger is compacted, but it is not refused locally for context size; the provider decides whether it fits. When nothing can be archived, the model view is reduced inside the running interaction instead.

While a summary request runs, the TUI displays `Compacting Context` with the reported stage: `preparing`, `waiting for prepared summary`, `applying`, or a final outcome. A transient `context_compaction` event carries the active flag and optional stage; after it ends, a running turn returns to `Waiting for model`. A `compaction_report` event records elapsed summary time, reported input/output/cache tokens, bounded fallback use, and whether a prepared summary was applied. These status events do not add transcript entries, and side-agent activity does not overwrite the primary turn's status. The `~` context estimate remains until the next regular provider response supplies measured usage.

## Interaction boundaries

Compaction runs at both ends of an interaction:

- An interaction that starts over the limit has its older interactions summarized before its first request leaves. Every request repeats that check, so an interaction that starts under the limit and crosses it mid-way is compacted at its next request.
- An interaction that finishes over the limit takes the same pass before the turn reports completion, so the next interaction starts under the limit instead of paying for the summary on its first request. A skipped summary is silent, and a failed one never fails a completed interaction: it emits a fixed notice and the turn keeps its answer.

A short active interaction stays complete. A long one can archive its older prefix even when it is the only interaction in the session. The next request contains the summary, every removed user message verbatim in chronological order, and an exact recent suffix. Original instructions and steering inputs are not reissued as a new task or duplicated. The summary wrapper asks for continuation without restarting or repeating confirmed actions; actual protection against replay remains the persisted tool outcomes and the execution loop. Neither the system instructions nor tool schemas change.

The checkpoint stores `preserved_users` alongside `through`, `active_from` and `summary`. `active_from` can identify an assistant message inside an interaction, but never a tool result or an incomplete group. `through` still identifies the last fully archived prompt; it is zero when a cut only shortens the first interaction, so that active page is not marked fully archived. Replay validates preserved user text, steering and complete groups against the original journal, and resumes the suffix without replaying already applied steering. Repeated cuts advance the record boundary, and display history remains intact. Old checkpoints without `preserved_users` retain their original user-boundary semantics. Older binaries that reject unknown checkpoint fields cannot open journals with the new field; do not downgrade a session after creating a record-level checkpoint.

Compaction waits until the current model/tool step has completed, before the next normal model request. It does not stop a running tool. Failed or cancelled summaries never replace durable context. Before committing, the rebuilt request must fit the active model window, including literal instructions, system and tool schemas, summary, tail, and the requested output reservation. An oversized preserved user prompt therefore produces an error instead of silent truncation. A single oversized group that cannot be split does not trigger an endless summary loop. When nothing can be archived, the model view shortens that interaction's own tool output: the newest four results stay verbatim, older ones are reduced to `context_prune.max_chars`, and the newest results are reduced as well only if they are still too large on their own. The allowance tightens at most three times and stops as soon as the context fits. This is view-only: journal records, restored history, and archive state are unchanged, and the marker still says that full output remains in saved session history.

## Invalid checkpoint fallback

Opening a writable session or starting a prompt detects an invalid checkpoint.
If the original messages and tool groups validate, Spore appends a
`context_checkpoint_reset` record and a new user interaction for continuation.
It ignores all earlier checkpoints and restores the original conversation,
including recorded tool outcomes and steering. The journal prefix stays intact.
A later valid checkpoint can compact the restored context again.

The first request after recovery skips automatic compaction and uses the restored
context. Spore emits a notice when that prompt starts. The fallback does not
execute saved tool calls or grant new permissions. Output, image, and provider
limits still apply. A provider context-limit rejection follows the existing
bounded recovery path below, so full history does not guarantee that it fits.

Reopening the session does not add another reset or continuation for the same
failure. Read-only complete-journal inspection remains strict. Invalid messages,
metadata, reset records, or incomplete tool groups still fail validation.
Older binaries do not support this reset behavior. Use an updated binary to
resume a recovered session.

## Forced recovery

Provider context-limit rejections are classified as `ModelError::ContextLimit`, including when the error wraps an exhausted retry. The agent emits a fixed notice and then calls the context pass recovery once, regardless of the normal trigger. Recovery uses the same complete-group boundary selection, including cuts inside a long current interaction. If no prefix can be removed safely, recovery returns no request and the turn ends with a typed recovery error.

The initial summary request reuses the canonical model-facing request prefix: the same system prompt, tool schemas, message order, and provider replay data, with one final summary instruction. Providers can therefore reuse the cached prefix. The standalone bounded fallback remains for a prefix that does not fit the model window or a prefix reply that calls a tool. The fallback serializes only the covered messages and removes `provider_data`, because turning opaque replay data into prompt text would inflate the summary input. Provider metadata remains intact in saved history and normal requests. Pruning runs on the full request before the covered prefix is selected, so newer tool calls can supersede older results. Compaction does not bring back full tool results that the model view already shortened. The raw session journal remains unchanged. Only a validated checkpoint changes effective model history; literal user instructions and complete retained tool groups remain available. A provider context-limit rejection retries with the standalone format. If that also exceeds context (for example, after a checkpoint reset restores a large journal), recovery processes the serialized transcript in UTF-8-safe sections, carrying a validated rolling summary forward. Rejected sections are halved without advancing the source position. This fallback permits at most 64 section requests and stops rather than shrinking below a 1,024-byte section size. Invalid summaries and other provider failures remain terminal. No source bytes are skipped, no partial checkpoint is applied, and completed summary usage is retained even on failure.

Prepared summaries match both the original covered history and the effective summary request. If new messages change a pruning decision at the same history boundary, compaction discards the prepared summary and uses the current model view. The footer reports the previous normal request's measured usage, not the serialized summary request's input size. JSON encoding and summary instructions add overhead; identical source history does not imply an identical token count.

The agent records and emits recovery summary usage with source `compaction`, commits the checkpoint through the same transition helper as normal compaction, applies the model view, and caps the retry output reservation. It then persists a user message with the exact text `Continue the interrupted work`, appends it to durable history and as the last retry message, emits a second fixed notice instead of a page switch, and retries completion exactly once. A second context-limit is terminal `AgentError::ContextLimit` and contains no provider text. A missing older interaction, invalid or failed summary, or recovered request that fails local output or image validation is also terminal; none starts another summary or completion attempt.

[Speculative compaction](speculative-compaction.md) prepares a bounded summary before the compaction trigger and reuses it only for an unchanged input boundary. The synchronous summary remains the fallback, and forced recovery can consume a matching prepared summary without a duplicate request. Preparation still runs synchronously before the turn.
