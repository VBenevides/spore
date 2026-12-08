# Speculative compaction

Speculative compaction prepares a history summary before the context window is full. It reuses the result only when the exact input boundary still matches. The synchronous path stays available and unchanged.

## When preparation runs

Before each turn, the context pass may prepare one summary. Preparation runs only when the measured context is above 60 percent of the model context window and at or below the configured compaction trigger. The measured context is the last answered request's provider usage, prompt plus its output. The conservative byte estimate stands in until the route reports usage. The trigger is the lowest enabled limit from `compact_threshold_percent` (default 80), `compact_after_tokens` (default disabled), and the reserve-aware window. Below 60 percent the request has enough room and preparation is not useful. Above the trigger the turn compacts immediately, so a preparation would waste a request.

The agent calls preparation as best effort. A failed, cancelled, or skipped preparation never fails the turn.

## Boundary and identity

The boundary is the position of the last user message. The summary covers the messages before it. The current interaction and its tool-call and tool-result groups stay complete.

The preparation stores one record with three fields: the boundary index, a SHA-256 digest of the covered messages, and the summary text. The digest binds the summary to its input.

## Reuse rules

At the compaction trigger, the context pass recomputes the boundary and the digest.

- Both match: the stored summary is applied with no provider request.
- Either differs: the stored summary is discarded and the synchronous summary runs.
- No stored summary, or an explicit discard: the synchronous summary runs.

A prepared summary is used once. It is removed when applied and when it is found stale. At most one summary is stored.

New messages appended after the boundary keep the digest valid, provided the covered prefix does not change. A change to any covered message, an edit to an earlier user constraint, or a different route invalidates the summary.

## Forced recovery after a context-limit rejection

A provider can reject a request even when the measured context is under the trigger, for example when the remote tokenizer or model metadata differs. `ModelError::ContextLimit` is the typed rejection. A `RetryExhausted` that wraps it keeps the same classification. The error carries no provider-controlled text.

The agent calls the context pass `recover` once:

- The normal threshold is ignored. If an older user interaction exists, it is summarized and replaced by one assistant summary message. The complete current interaction and every tool-call and tool-result group in it stay in order.
- A matching prepared summary is consumed instead of generating a second one. Otherwise one synchronous summary request runs.
- If no older interaction exists, recovery returns no request and the turn ends with a typed recovery error.

The agent records recovery summary usage as source `compaction` and emits it as a usage event. Recovery usage is billed context and is never hidden. The checkpoint is committed through the same helper as normal compaction before the retry. The agent then applies the non-durable model view, caps the retry output reservation, validates local output and image limits, persists a `Continue the interrupted work` continuation (durable user-role context that opens no page), and retries the completion exactly once.

The retry is the only retry. A second context-limit reply becomes `AgentError::ContextLimit`, which contains no provider text. A missing older interaction, an invalid or failed summary, or a recovered request that fails local output or image validation also ends the turn with a typed `AgentError::ContextRecovery` reason. None of these cases starts another summary or completion attempt.

## Cost and visibility

Preparation performs one provider request. The usage of that request is recorded as a `usage` record with source `speculation` and is emitted as an event. Summary usage from normal compaction and forced recovery is recorded with source `compaction`. All summary usage is part of billed context. It is never hidden.

The summary request reuses the session's system prompt, tool schemas, message prefix, and model output cap. It adds one final instruction and does not execute tools. A prefix reply that calls a tool is rejected; the bounded standalone fallback has no tools and serializes only the covered messages. The validator rejects empty summaries, summaries with tool calls, and summaries whose generation stopped at the model output limit. The preparation request must pass local output and image validation; context size is the provider's decision. It is not truncated to fit.

## Parallel preparation

Automatic preparation starts one owned summary task per session near the trigger and returns before the task finishes, so the primary request continues. `compact_parallel_prepare` is enabled by default; set it to `false` to restore synchronous preparation. A blocking checkpoint waits for the owned task, applies it once, and falls back to a synchronous summary only when the result is stale or invalid. Cancellation and session changes discard the task. Manual `/compact` still uses `compact_background` as a separate explicit path.

## Failure rules

- Cancellation ends preparation or recovery and stores nothing.
- A provider error in preparation stores nothing and is not retried there.
- A failed or invalid forced recovery is terminal for the turn. It is not retried.
- A stale record is removed, not reused.
- A rejected summary never replaces durable history. Journals and archives are unchanged by preparation.

## Defaults

Preparation is enabled in this version because it is bounded to one request per distinct boundary and the reuse path removes a synchronous request. Measure token cost and latency on your route before you rely on the saving. The settings do not yet include a switch for automatic preparation. Manual `/compact` and the compaction limits are configurable.

## Verification gaps

- The measurements in the test suite use the scripted provider with a 32000 token window. Real provider latency and summary quality are unverified.
- Unused preparation is visible only through the recorded usage, not through a separate counter.
- Provider context-limit classification is heuristic: bounded status and body markers decide the typed error. A false negative appears as a normal provider failure and does not trigger forced recovery. No live provider test is claimed.
- Forced recovery is verified with deterministic providers for one retry, the no-loop second rejection, missing history, invalid summaries, local validation failure, oversized recovered requests being sent, retry output caps, and pruning-relieved pressure. Retry behavior after a partially streamed continuation is not separately covered.
