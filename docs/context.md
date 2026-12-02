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
- `compact_keep_recent_tokens` defaults to 20,000. It bounds the recent agent and tool context kept after a checkpoint.
- `compact_summary_tokens` defaults to 16,384. It caps one historical summary; a split interaction uses at most 8,000.

The trigger compares the context the provider measured for the last answered request against that limit. The measurement is the provider's prompt total (uncached input plus cache reads and writes) plus the output that request produced. The output reservation is not part of the trigger, so a large `max_output_tokens` no longer compacts a conversation that is still small. The local byte estimate is a conservative fallback (bytes/4 plus per-message overhead), calculated from the pruned model view. It excludes `provider_data`, so encrypted reasoning and duplicated replay items cannot count as prompt text. The trigger uses it only before the route reports usage and for the single request after a checkpoint. A reply that reports no prompt total does not count as a measurement. A larger reserve or a lower percent/absolute limit compacts earlier and leaves more room for the reply and summary transition. All five settings are available in the Compaction tab of `/settings` and apply to the running session. `compact_background` controls whether manual `/compact` runs in a spawned task; prompts submitted during that task wait for it to finish. Automatic preparation and compaction remain synchronous at the interaction boundaries.

The trigger and the footer meter share the same provider measurement. Cached prompt tokens are counted once: routes that include them in their input count (OpenAI chat and Responses) have the cached part subtracted, so `ctx` is uncached input plus cache reads and writes for every provider. The trigger also counts that request's output, so it measures the context the request left behind, while the meter shows the prompt alone. The footer can restore a previous prompt measurement from session history while the new context manager starts without a live route measurement. Until a new reply supplies one, the trigger uses the pruned estimate rather than treating opaque replay bytes as text. That estimate can differ from the footer because byte estimates and provider tokenizers differ.

Pruning runs before the pressure decision. If pruning brings the model view under the trigger, the turn skips compaction and keeps durable history unchanged. A request that remains above the trigger is compacted, but it is not refused locally for context size; the provider decides whether it fits. When nothing can be archived, the model view is reduced inside the running interaction instead.

While a summary request runs, the TUI displays `Compacting context`. A transient `context_compaction` event marks the start and end; after it ends, a running turn returns to `Waiting for model`. Automatic, forced-recovery, speculative, and manual summaries report activity. These status events do not add transcript entries, and side-agent activity does not overwrite the primary turn's status.

## Interaction boundaries

Compaction runs at both ends of an interaction:

- An interaction that starts over the limit has its older interactions summarized before its first request leaves. Every request repeats that check, so an interaction that starts under the limit and crosses it mid-way is compacted at its next request.
- An interaction that finishes over the limit takes the same pass before the turn reports completion, so the next interaction starts under the limit instead of paying for the summary on its first request. A skipped summary is silent, and a failed one never fails a completed interaction: it emits a fixed notice and the turn keeps its answer.

A checkpoint always keeps the complete interaction that owns the last prompt of the session, so an interaction that is the only one in the session has nothing to archive. In that case the model view shortens that interaction's own tool output: the newest four results stay verbatim, older ones are reduced to `context_prune.max_chars`, and the newest results are reduced as well only if they are still too large on their own. The allowance tightens at most three times and stops as soon as the context fits. This is view-only: journal records, restored history, and archive state are unchanged, and the marker still says that full output remains in saved session history.

## Forced recovery

Provider context-limit rejections are classified as `ModelError::ContextLimit`, including when the error wraps an exhausted retry. The agent emits a fixed notice and then calls the context pass recovery once, regardless of the normal trigger. Recovery summarizes an older interaction while keeping the complete current interaction and its tool-call and tool-result groups. If no older interaction exists, recovery returns no request and the turn ends with a typed recovery error.

Every summary request reuses the canonical model-facing request prefix: the same system prompt, tool schemas, message order, and provider replay data, with one final summary instruction. Providers can therefore reuse the cached prefix. The standalone bounded fallback remains for a prefix that does not fit the model window or a prefix reply that calls a tool. The fallback serializes only the covered messages and removes `provider_data`, because turning opaque replay data into prompt text would inflate the summary input. Provider metadata remains intact in saved history and normal requests. Pruning runs on the full request before the covered prefix is selected, so newer tool calls can supersede older results. Compaction does not bring back full tool results that the model view already shortened. The original session history and the complete current interaction remain unchanged. A summary failure propagates without additional section or merge requests, and no partial checkpoint is applied. Completed summary usage is retained.

Prepared summaries match both the original covered history and the effective summary request. If new messages change a pruning decision at the same history boundary, compaction discards the prepared summary and uses the current model view. The footer reports the previous normal request's measured usage, not the serialized summary request's input size. JSON encoding and summary instructions add overhead; identical source history does not imply an identical token count.

The agent records and emits recovery summary usage with source `compaction`, commits the checkpoint through the same transition helper as normal compaction, applies the model view, and caps the retry output reservation. It then persists a user message with the exact text `Continue the interrupted work`, appends it to durable history and as the last retry message, emits a second fixed notice instead of a page switch, and retries completion exactly once. A second context-limit is terminal `AgentError::ContextLimit` and contains no provider text. A missing older interaction, invalid or failed summary, or recovered request that fails local output or image validation is also terminal; none starts another summary or completion attempt.

[Speculative compaction](speculative-compaction.md) prepares a bounded summary before the compaction trigger and reuses it only for an unchanged input boundary. The synchronous summary remains the fallback, and forced recovery can consume a matching prepared summary without a duplicate request. Preparation still runs synchronously before the turn.
