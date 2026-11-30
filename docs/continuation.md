# Truncated-answer continuation

A provider can stop a response because the model reached its output-token limit. For a text-only answer, Spore continues the same turn automatically with a small, fixed budget. Tool turns are never continued this way.

## Detection

- Chat Completions (`openai`, `opencode`, `opencode-go`): `choices[0].finish_reason == "length"`. A compatible server's `"max_tokens"` is treated the same way.
- Anthropic Messages (`anthropic`, `claude`): `message_delta.delta.stop_reason == "max_tokens"`.
- Responses (`openai` Responses and `codex`): a terminal `response.incomplete` event, or a completed response with `status == "incomplete"`, where `incomplete_details.reason == "max_output_tokens"`. Other incomplete reasons, such as content filtering, remain terminal errors.

The stream adapter records the condition in the typed `Reply.truncated` flag while preserving the provider's stop reason. Provider bodies and text are not copied into errors or session metadata.

## Agent behavior

- At most two continuation requests are made per user turn, so one user prompt can produce three provider calls including the original completion. This bound is a constant, not a user-facing setting.
- Before each continuation, the agent adds an ephemeral assistant message containing the text accepted so far and a short user instruction to continue exactly where the answer stopped. These messages exist only in that request. The saved session receives one combined assistant message, so visible history never contains the continuation instruction.
- Usage is recorded and emitted for every provider attempt. Session totals therefore include the original completion and all continuations.
- The loop stops without using the full budget when the continuation has empty output, repeats an earlier segment exactly, or would exceed the response size limit.
- A truncated turn that contains tool calls is not continued. Tool authorization and execution proceed normally. If a continuation attempt itself returns tool calls, the tool turn is handled normally and no further text continuation is requested.
- Cancellation is checked before each continuation and is passed to every provider request.
- If the answer is still truncated when the budget is exhausted or no progress is possible, the harness appends one metadata record:

```json
{"type":"truncated","continuations":2,"exhausted":true,"stop_reason":"length"}
```

The record contains no provider text. The turn still completes and returns the partial answer rather than looping. A later user prompt can ask for the rest.
