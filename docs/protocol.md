# Protocol version 1

Use JSON-RPC 2.0 over newline-delimited UTF-8 JSON. Each request needs a nonempty string identifier of at most 128 bytes. Frames are limited to 1 MiB.

Initialize before other commands:

```json
{"jsonrpc":"2.0","id":"1","method":"initialize","params":{"version":1}}
```

Commands: `initialize`, `prompt`, `btw`, `request`, `cancel`, `compact`, `state`, `new_session`, `resume`, `list_sessions`, `list_models`, `add_model`, `select_model`, `login`, `login_complete`, `login_cancel`, `get_settings`, `apply_settings`, `read_interaction`, `set_favorite`, `read_favorite`, `jobs`, `answer_question`, `read_tasks`, `update_tasks`, `steer`, `approve`, and `shutdown`. Method names and parameter shapes are defined in `spore-protocol`.

## System prompt customization

System-prompt customization is a local server CLI operation (`spore-server prompt show|set|reset`), not a protocol command. It sends no frames and grants no execution. It reads or replaces `system_prompt.md` in the same private state directory the server uses. During composition the server also reads optional `agent/SYSTEM.md`, `agent/APPEND_SYSTEM.md`, and `agent/AGENT.md` overrides; `SYSTEM.md` can replace the native base text, while runtime policy and approvals remain fixed. Legacy customization and append text are supplemental, and delegated children inherit the effective text with child directives. A successful change applies the next time the server composes a prompt. Clients receive no customization event and must not treat the CLI as approval or policy configuration. See [system prompt customization](prompt.md).

## Interactive selection and authentication

`list_sessions` returns `sessions` with `id`, `preview`, `modified`, and `current` fields. Results contain at most 128 recent sessions from the current workspace.

`list_models` returns `models` with `provider`, `id`, `label`, and `current` fields. It includes the bundled chat catalogs for the four supported provider routes, the current selection, and up to 128 saved pairs. The current selection appears first. API and subscription catalogs are distinct. `add_model` takes `provider` and `model`. It durably saves a pair without selecting it, then returns `models` and an `added` pair. Repeated additions do not create duplicates.

`select_model` takes `provider` and `model`. When idle, its response contains the updated session snapshot. During a primary turn, `select_model` and `select_account` return `{ "deferred": true, "message": "..." }` and queue the selection for the next primary `prompt`. The current turn and its tool/model calls keep their existing selections. Finishing or cancelling a turn does not apply the queue. The connection holds at most 32 pending selections and applies them in order before the next prompt starts. A failed selection is reported against that prompt and prevents it from starting. Earlier successful selections remain applied and later entries stay queued. Pending selections are lost if the server connection closes. Applied changes emit `state` and `accounts_state` notifications. Model selections use the existing persistence path. Login, logout, and thinking changes still require an idle application. `apply_settings` is not blocked: during a turn or a compaction it saves the update, replies with the saved snapshot plus `{ "deferred": true, "message": "..." }`, and applies the values before the next prompt. Selection changes neither the session nor the policy. API routes explicitly use API billing.

`set_thinking` takes `effort`: a supported level string or null to restore the provider default. Idle writable sessions apply it live and save the matching default slot's `thinking` level, or legacy `reasoning_effort`, through the settings store. Unsupported levels fail without changing the active provider. The response is an updated snapshot; `reasoning_efforts` lists the current model's supported levels. Spore spells the disabled level `none`.

`apply_settings` accepts `default_models.primary`, `default_models.secondary`, `default_models.tertiary`, and `default_models.quaternary` as ordered route keys. Each value is `{ "provider": "codex", "model": "gpt-6.1-sol", "thinking": "high" }` or null to clear that slot. Thinking is optional/null for the provider default. Saving validates model support and requires the existing trusted startup-settings path. The snapshot's `default_models` describes the configured routes; `route_role` identifies the active slot. `set_fallback` updates Secondary when explicit defaults are configured and preserves its legacy meaning otherwise.

`login` takes `provider`: `codex`, `claude`, `openai`, or `anthropic`. Its response contains `provider`, `method`, `url`, `automatic`, and `notice`. The method is `oauth` or `api_key`. API-key login has a null URL. `automatic` is true when the Codex loopback callback listener is ready. A listener failure leaves manual completion available.

`login_complete` takes a string `input` with the OAuth completion or API key. The server returns a confirmation after durable credential storage. Input must not appear in diagnostics, transcripts, or session files. A login expires after ten minutes. Each completion attempt consumes the pending login.

Automatic callback completion emits notifications with method `login`. Parameters contain `login_id` (the initiating login request ID), `status`, and a safe `message`. Status is `completing`, `success`, `failed`, or `manual`. These are not sequenced agent-turn events. Clients must ignore notifications from dismissed or replaced login attempts. Credential storage precedes success. Manual `login_complete` requests retain their normal responses. Callback and manual completion share one single-use pending flow.

`login_cancel` discards a pending challenge and requests cancellation of an active login or turn. A pending login must finish or be cancelled before a prompt can start. During token exchange, state queries and cancellation remain available. Other commands must wait. Login does not change the selected model route.

## Settings and display history

The `settings` capability adds `get_settings` and `apply_settings` without changing protocol version 1. The `btw` capability adds a side turn that returns a normal turn event stream but stores a detached display page. `Page.detached` defaults to false for older payloads. `btw` accepts non-empty text up to 262,144 bytes and an optional `session`. Omitting `session` starts a new detached session seeded with a copy of the current main context. Providing `session` continues that detached session, including its earlier side questions and answers; it is rejected unless it names an existing detached session and may not name the main session. Its accepted response is unchanged for both forms: `{accepted, detached, session, turn_id}`. The side turn starts at once on its own turn id, because it runs on a detached application that owns its own session, so it never waits for a running turn. A continuation reuses or reopens that side application without reseeding the main context, so the main session and its page totals are untouched. Cancelling cancels the running turn and the side turn. Its events use the standard `turn_started`, `text_delta`, and `turn_finished` shapes. Session-scoped events of the detached session (`prompt_saved`, `context_archived`, `steering_*`) are not sent, so the client reading the main session never sees them; the one `page_state` it does send has `Page.detached: true` and carries the side conversation's single detached thread page, which follows the copied context, so the client can report both pages while they are written at the same time. All side exchanges in one detached session belong to that one page/thread: a continuation keeps the same `page_state` index and total while extending the page's content. `session` names the detached session that page belongs to. Each exchange is persisted as a `btw_message` record that has no top-level `message` field, so context restoration ignores it while page history renders every exchange in the thread page. Older clients can continue using existing commands. Clients must check capabilities before sending optional operations.

The `request` capability adds a detached document turn. It accepts non-empty text up to 262,144 bytes and uses the standard `turn_started`, `notice`, and `turn_finished` events. The accepted response includes `detached: true`. One call writes one owner-only Markdown file below `<state_dir>/requests/` and returns its path in the notice and finished text; it does not append a message or page, so later model context and snapshots remain unchanged. Clients must check capabilities before sending it.

`get_settings` returns a revision and bounded metadata entries: key, group, effective value, saved default, source, scope, application boundary, restriction, allowed choices, and optional privilege-review text. This text is not an authorization grant. Credential entries contain nonsecret status only. Custom endpoint details are redacted. Reads remain available during an agent turn through a cached snapshot.

`apply_settings` takes `revision` and `changes`. Changes use the closed schema in `spore-protocol/src/settings.rs`. Unknown, launch-only, invalid, and stale updates fail visibly. A valid update is saved even while a turn or a compaction owns the agent: the response carries the saved snapshot plus `deferred: true` and a `message`, the running configuration does not change, and the values reach the agent before the next prompt, announced by a `state` event. A changed key that needs a fresh process waits for the turn to end and then emits `restarting`, so the replacement starts between interactions. Successful responses follow locked atomic storage, file sync, and directory sync. A sync failure can leave a new durable value uncertain; reload state before retrying. The `/model` selection applies the primary provider/model live and writes it to the saved startup defaults through the settings store. Other backend, policy, and tool defaults take effect in a replacement server process: the response and a `state` event arrive first, then a `restarting` event names the saved keys, the process replaces its own image with the same streams, and the replacement emits `restarted` before reading input. Clients wait for `restarted`, then `initialize` again; the session was already resumed, the event sequence starts over, and no command is accepted in between. A client that ignores `restarted` simply stays idle. They never weaken an active environment. `state_dir` still requires a new trusted launch. Interface values apply after confirmation. No authentication input belongs in this operation.

`read_interaction` takes `index` (null selects latest), `direction` (-1, 0, or 1), and `offset` (character offset). Results contain `prompt_id`, `total`, `favorite`, nullable `archived`, nullable `elapsed_ms`, stable zero-based indices, adjacent indices, the latest index, text, structured blocks, and `next_offset`. One response contains at most 24,000 Unicode characters and 128 blocks. Read subsequent chunks to inspect retained content. These display-only reads do not change context, journals, or tool effects. During active work, reads use a cached journal view, including the newly confirmed prompt and archive checkpoints; active output arrives through events.

`set_favorite` takes `session`, positive `prompt_id`, and boolean `favorite`. Success includes `session_id` and the confirmed `page`. Identities are scoped to existing prompts in the active session. Repeated set/unset values are idempotent. One write can wait for the active turn owner; a second pending write is rejected. The session lock remains the sole-writer guard. `read_favorite` takes `session`, nullable `prompt_id`, and `direction` (-1 or 1), then reads a favorite with wrapping. Archived favorites remain readable but are not restored to context. Metadata cannot grant execution, alter usage, set duration, or trigger archive state. There is no archive or duration setter.

Optional structured `skill` events contain `name` and `content`. They permit display of known invocations, not skill discovery or execution. Tool and error labels come from structured events or saved message roles, not inferred body text.

## Active-turn steering

The `steer` command takes `session`, current `turn_id`, stable caller-selected `id`, and `text`. It is distinct from cancellation and queued follow-up prompts. The TUI queues plain Enter presses while a turn is running and sends them as the next prompt; Alt+Enter (or `/send-steer`) sends steering input to the running turn instead.

A response with `queued: true` confirms only mailbox admission. It does not confirm durable acceptance. The loop applies steering before its next model request, after all pending tool calls have outcomes. It does not interrupt a running mutation. If steering arrives during a final model response, the loop can continue with another model request.

`steering_applied` confirms the synced journal record and includes the input ID, text, and owning prompt ID. `steering_rejected` identifies queued input that was not applied before the turn ended. Cancellation can still stop execution after an applied input. A successful mailbox response is not proof that a model acted on it.

The active turn accepts at most eight inputs of 8,192 bytes each. Identical IDs and text are idempotent within the turn. Changed text under the same ID, stale turns, cross-session requests, and extra fields fail. No mailbox is resumed after restart. Applied records restore with their original prompt and never create extra interaction pages. Full-page archival excludes their original text with that interaction.

## Task state

`read_tasks` takes `session`. `update_tasks` takes `session`, `revision`, and a strict tagged `change`. Enabled task support accepts these metadata operations during active turns. It does not grant execution authority. Disabled support, stale sessions, and stale revisions fail explicitly.

`tasks_state` publishes the confirmed board after durable storage. Initialization publishes the current board. Events have no turn ID. Clients must retain the newest board revision for the selected session. Completed evidence remains in separate task storage through restart and conversation archival. See [tasks.md](tasks.md) for operations and limits.

## Structured questions

Enable the optional `ask_user_question` tool to request explicit choices or a free-form custom answer. A custom answer is always offered as the final choice; the `Question.allow_custom` wire field remains and is always true. A `question_state` event carries the session identity and an optional question. A null question closes the dialog. Question IDs are server-generated. Only one question can be pending. Questions expire after five minutes and close on cancellation, session change, or disconnect.

`answer_question` takes `question_id`, `session`, `selections`, `custom`, and `cancel`. Selections use zero-based option indices. A single-choice question accepts one selection or one custom answer. Multiple-choice questions accept distinct selections and an optional custom answer. Cancellation must have no selections or custom text. Invalid, repeated, stale, and cross-session answers fail.

Answers do not grant tool permission. Extra fields such as `approve` are rejected. The tool result records confirmed answer text through the normal tool-result path, not as an execution grant. Pending questions are not resumed after a server crash. Normal uncertain-tool recovery rules still apply.

## Managed jobs

The `jobs` command takes `session` and returns `session_id` plus saved job summaries. Reads are available during active turns. Unknown or stale sessions fail. Disabled job support fails explicitly. Enable the model-facing `jobs` tool and `bash` through trusted startup configuration to start work. `job_output` takes `session` and `id` and returns the saved stdout, stderr and error of one job in any session. A running job returns what it has written so far (the last 32 KiB per stream) on the `none` backend. Other backends return output only when the job finishes.

`jobs_state`, `job_completed`, and `job_storage_error` are sequenced events with no turn ID. A job summary contains session and job identity, status, completion sequence, exit code, output-truncation state, and pending cancellation. Status is `running`, `succeeded`, `failed`, `cancelled`, or `interrupted`.

Completion follows durable outcome storage. Each job completion is announced at most once, across connections and restarts: the server saves a `notified` mark in the job record. Reopening a session does not replay old completions. Finished jobs older than 24 hours are deleted when their session opens or when jobs are listed, and they are never announced. This limited job replay contract does not extend to agent-turn events. Commands and output are not included in notifications.

## Events

Responses acknowledge commands. Events are JSON-RPC notifications with method `event`. Events have a monotonic sequence and an optional turn identifier. A turn has one start and one terminal outcome. Cancellation is a request, not an immediate completion guarantee.

`page_state` follows a durable prompt record. Queued drafts and display metadata do not count as pages. `context_archived` follows a synced context checkpoint, not a summary estimate. Unknown legacy archive state stays null. `turn_elapsed` samples the server monotonic clock. `turn_finished` can include `prompt_id` and `elapsed_ms`; missing legacy duration stays null. Duration is saved before confirmation and appears in one atomic display block at the page end. Original journal messages are not rewritten.

`context_compaction` carries `{ "active": true }` before a summary call and `{ "active": false }` after success, failure, or cancellation. Automatic, recovery, and speculative activity carries its owning turn ID. Manual compaction has no turn ID. This is transient status, not an archived context transition or a transcript notice. Clients should show `Compacting context` during the activity and must not let a side turn overwrite primary status.

Native latency events accompany provider calls: `request_started` names a monotonic `request_id` and `purpose` (`main`, `continuation`, `context_retry`, or `side_complete`); `request_sent` reports elapsed milliseconds when the HTTP request leaves the harness, so the gap to first response is provider queueing and generation rather than local preparation; `request_headers` reports the final HTTP status, retry count, and an allowlist of diagnostic gateway headers such as `retry-after`, request IDs, rate-limit counters, and server timing, never authentication headers; `request_first_response` reports elapsed milliseconds to the first response bytes; `request_finished` reports total elapsed milliseconds, optional first-response milliseconds, and `completed`, `cancelled`, or `failed`. `tool_timing` reports `id`, `name`, and measured `duration_ms` after a tool result. These events contain no prompts, credentials, or provider payloads. Provider-exposed reasoning is sent separately as `reasoning_delta` with bounded `text`; it is display/trace data. When tracing is enabled and the route supports it, the harness may replay that reasoning to the same provider route to preserve plan continuity, but it is never added to durable summaries or visible history. Hosts may disable display, journaling, and replay with `--no-reasoning-trace`.

Text deltas are provisional. Final text replaces the accumulated turn text. Never append a final snapshot after its deltas.

Request identifiers cannot be reused during a connection. The server rejects further commands when its identifier budget is exhausted. Reconnect and obtain state; do not blindly retry a mutating request.

Use a bounded event queue. Slow consumers apply backpressure. The transport must cancel the session if it cannot deliver or collect work within its shutdown deadline.

Approvals are owned by the harness. Unknown, stale, disconnected, or cancelled approval requests never grant execution.

Stdout contains only protocol frames. Diagnostics go to stderr. Version 1 has no public RPC network listener or event replay guarantee. The temporary OAuth listener accepts only loopback callbacks. Resume restores durable session state, not a disconnected transport stream.
