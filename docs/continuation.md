# Truncated-answer continuation

A provider can stop a response because the model reached its output-token limit. For a text-only answer, Spore continues the same turn automatically with a small, fixed budget. Tool turns are never continued this way.

## Detection

- Chat Completions (`openai`, `opencode`, `opencode-go`): `choices[0].finish_reason == "length"`. A compatible server's `"max_tokens"` is treated the same way.
- Anthropic Messages (`anthropic`, `claude`): `message_delta.delta.stop_reason == "max_tokens"`.
- Responses (`openai` Responses and `codex`): a terminal `response.incomplete` event, or a completed response with `status == "incomplete"`, where `incomplete_details.reason == "max_output_tokens"`. Other incomplete reasons, such as content filtering, remain terminal errors.

The stream adapter records the condition in the typed `Reply.truncated` flag while preserving the provider's stop reason. Provider bodies and text are not copied into errors or session metadata.

## Agent behavior

Main provider replies have no fixed 1 MiB text ceiling or 16-tool-call ceiling in the agent. The request still uses the model's output-token limit. Tool authorization, cancellation, transport limits, and separate side-completion budgets remain unchanged. Only explicitly parallel-safe read-only tools can run concurrently. Larger replies and tool-call groups can use more memory and other resources.

- At most two continuation requests are made per user turn, so one user prompt can produce three provider calls including the original completion. This bound is a constant, not a user-facing setting.
- Before each continuation, the agent adds an ephemeral assistant message containing the text accepted so far and a short user instruction to continue exactly where the answer stopped. These messages exist only in that request. The saved session receives one combined assistant message, so visible history never contains the continuation instruction.
- Usage is recorded and emitted for every provider attempt. Session totals therefore include the original completion and all continuations.
- Empty replies with no tool calls use the normal request retry budget. Empty or repeated segments stop continuation safely.
- A truncated reply that contains tool calls does not execute any of them. Each call receives an error result that asks the model to send complete arguments. The next model request can reissue the calls. The agent does not request text continuation for that reply. This also applies when a continuation attempt returns truncated tool calls.
- Tools wait for the final stop reason, including read-only tools that support early starts. Parseable streamed arguments do not prove that a token-limited response contains complete arguments. Non-truncated replies retain ordered results and parallel-safe execution.
- Cancellation is checked before each continuation and is passed to every provider request.
- If the answer is still truncated when the budget is exhausted or no progress is possible, the harness appends one metadata record:

```json
{"type":"truncated","continuations":2,"exhausted":true,"stop_reason":"length"}
```

The record contains no provider text. The journal retains the partial answer.
An exhausted or stalled continuation reports a failed turn with an explicit incomplete-answer reason, not successful completion.

## Transient failures and terminal reasons

Credential-store lock contention and empty replies use the configured request retry budget.
Each retry emits a notice with its attempt number and a safe reason.
These retries do not replay completed tools or create another retry budget after exhaustion.
Cancellation interrupts the retry delay, including cancellation requested through ESC.
Steering keeps its existing delivery at the next safe boundary.

A valid final answer completes the interaction.
Retry exhaustion reports the final failure instead of ending silently.
Permanent authentication, invalid configuration, storage-integrity failures, and security denials retain their existing fail-closed behavior.
The client shows an explicit fallback diagnostic if a failed-turn event has no reason.
