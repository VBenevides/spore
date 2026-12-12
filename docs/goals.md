# Bounded persistent goals

A goal is one durable objective with explicit limits. It stops before a loop can run away, and it needs durable output before it can report success.

## Command

TUI commands:

```text
/goal set OBJECTIVE
/goal select [NAME]
/goal save NAME
/goal update NAME OBJECTIVE
/goal delete NAME
/goal list
/goal status
/goal pause
/goal resume
/goal clear
```

`set` creates the durable goal and submits its objective as a new turn with the goal-controller instructions. `select` opens the goal-template menu; with `NAME`, it starts that template. `save` stores the current session goal as a custom template; a built-in or existing name is refused. `update` replaces the objective of an existing custom template; built-ins cannot be edited. `delete` removes one custom template; built-ins cannot be deleted. `list` prints every template. `status` prints the current record, `resume` re-arms a paused or normally stopped goal, and `clear` removes it. The `/goal` commands must be sent alone. The server schedules the turns: see [Continuation](#continuation).

Server commands:

```text
spore-server goal start "objective" --session SESSION [--tokens 50000000] [--retries 1]
spore-server goal status --session SESSION
spore-server goal complete docs/goals.md --session SESSION
spore-server goal pause --session SESSION
spore-server goal resume --session SESSION
spore-server goal stop "reason" --session SESSION
```

Every command prints one JSON object. `goal status` prints `null` when no goal is recorded. Every command needs `--state-dir DIR` and `--session SESSION`, like the other server commands.

Only one goal is open per session. Starting, pausing, resuming, completing, or clearing a goal in one session does not change another session's goal. `goal start` is refused while a goal is active or paused in that session. A completed or stopped goal can be replaced by a new one.

## TUI completion and results

Type `/goal ` to show subcommands. After `/goal select `, the Options popup lists built-in and custom template names. Prefix text filters those names. Tab inserts the selected name without submitting the command, and Enter sends the typed text. `/goal update ` and `/goal delete ` suggest only custom templates. `/goal save ` accepts a new name instead of a fixed choice.

The existing template picker still opens when you submit bare `/goal select`.

`/goal set OBJECTIVE` and `/goal select NAME` replace the session goal, including an active or paused record, between turns. Selecting a template in the picker uses the same replacement path. A running turn must finish or be cancelled first. The new goal has a new identity and fresh progress counters. Invalid input leaves the previous goal unchanged. The standalone `spore-server goal start` command retains its refusal to overwrite an active or paused goal.

A successful replacement shows `Previous goal (STATUS)` with the previous objective, followed by `New goal:` and the new active goal. The previous status comes from the stored record, not the client's cached goal. The response includes `previous_goal` beside the new goal fields. That field is `null` when there was no previous record.

Goal command results appear as blue output blocks. Each captured invocation starts with `$ /goal ...` on its own first line. `/goal status` with no record shows `No goal is recorded.` below that header. A rejected goal command also keeps its matched invocation above the error. Automatic notices stay above the composer. See [TUI command results](tui.md#command-results-and-automatic-notices).

## Built-in templates

The `AI Capabilities` settings group includes a `Goals` row. Enter opens the template menu; `Enter` selects, `Space` expands the selected objective, `a` saves the current goal, `e` edits a custom objective, and `d` deletes a custom template after confirmation. The same menu opens with bare `/goal select`. Four templates are built in and read-only:

| Name | Purpose |
|---|---|
| `solve` | Complete the active TODO, record decisions and reasons in it, and continue until done or blocked. |
| `quality` | Use `/skill:engineering-audit-skill focus=all depth=deep` and save its timestamped report under `.agent-work/enginnering-audit/`. Report loading failures and unresolved findings. Also run the existing Ouro deep quality gate. Require 0 bugs, 0 vulnerabilities, and 0 security issues. Code smells do not block completion. |
| `review` | Use `/skill:engineering-audit-skill depth=deep`, with the user's focus or `focus=all`. Map entry-point flows, then review every file and applicable check. Reuse the map and compact checkpoints. Use read-only delegated reviewers only when enabled and available, otherwise one sequential reviewer. Publish complete pass reports. After initial coverage, implement authorized optimizations and validate them. Repeat complete confirmation passes until no new findings appear. Code smells do not block completion. |
| `document` | Run `update-changelog` and `update-docs` and update the required documentation. |

Custom templates are stored in `goal_templates.json` in the private state directory. A custom name must use 1-64 letters, digits, `-`, or `_`. `/goal save` copies the current objective and token/retry budget; it does not copy turn progress.

## Storage

The record is `goals/<session>.json` in the private state directory. It has owner-only permissions and is written with an atomic rename. The file holds one goal with these fields:

| Field | Meaning |
| --- | --- |
| `id` | `goal-` plus 16 hexadecimal characters |
| `objective` | trimmed text, 1 to 2000 characters |
| `status` | `active`, `paused`, `completed`, or `stopped` |
| `budget` | token and retry limits |
| `turns`, `tokens`, `retries` | consumed amounts |
| `started_at` | UNIX seconds |
| `task_digest` | optional digest of the task board at the start |
| `outputs` | durable outputs that prove the result |
| `stop_reason` | fixed reason text, at most 200 characters |
| `resume_forbidden` | true after an uncertain effect |

A corrupt, oversized, unknown-version, or non-owner-only file is an error. It is never silently replaced.

## Bounds

Defaults are 50,000,000 tokens and 1 retry. Maximums are 50,000,000 tokens and 3 retries. A zero or oversized value is refused. Goals have no turn limit and no wall-clock limit. Older goal files that contain `max_turns` or `max_seconds` are still read; those fields are ignored, and the old 2,000,000-token default is raised to 50,000,000.

`record_turn` increments the turn count for status and adds the token count. It stops the goal with a fixed reason when the token limit is reached. The stop is durable, so a restart resumes nothing. Resume never resets a token or retry budget. For a budget-stopped goal, `/goal set <objective>` starts a new bounded run.

`record_retry` is separate from the turn budget. When the retry budget is exhausted, the goal stops.

## Continuation

A user can ask the agent to pause in an ordinary message, including steering during a turn. The agent answers the message and saves a checkpoint. It ends with `GOAL_PAUSED: <reason>` on the final nonempty line. The host persists `paused` and starts no further goal turn. `/goal resume` continues the same goal without resetting its budget. Quoted examples and requests to continue are not pause requests.

Skills invoked by the user or selected goal arrive as activated definitions with references. `disable-model-invocation` blocks autonomous loading, not use of that supplied definition. The activation does not grant additional tool or commit authority.

The host, not the model, keeps the goal moving. While a goal is `active`, every finished turn is accounted for before the run settles:

1. The finished turn's text is scanned for a terminal marker of its own: a line starting with `GOAL_COMPLETE:` or `GOAL_BLOCKED:`. A marker quoted inside prose does not count.
2. `GOAL_COMPLETE: <result>` completes the goal with `<result>` as its output; `GOAL_BLOCKED: <reason>` stops it with that reason.
3. Without a marker, a failed or cancelled turn pauses the goal instead of retrying it, so a failure cannot loop.
4. Otherwise the turn is recorded with the output tokens it used, the budget is enforced, and the host starts the next goal turn with a continuation prompt that names the objective and asks for a terminal marker.

Context-window pressure, a large scope, and unfinished coverage are not goal blockers. The host compacts context automatically at configured thresholds and retries a provider context-limit rejection once after forced compaction. This does not require a model-callable compaction tool. The agent must save progress, evidence, and the next step in a durable checkpoint. After compaction, it resumes that checkpoint. If a turn ends with work pending, it emits neither terminal marker so the host can continue the active goal. The context window is separate from the cumulative goal token budget. An actual compaction failure must retain its observed error. Goal budgets, cancellation, permissions, and security controls still apply.

These continuation rules apply to `solve`, `quality`, `review`, `document`, and custom goals. A blocked subtask does not block independent work. Record its blocker and continue other authorized steps. Emit `GOAL_BLOCKED` only when no further authorized progress is possible. The `solve` workflow must continue independent TODO items before reporting unresolved blockers.

A turn the host retries by itself after a quota switch is not counted and does not pause the goal, because its work runs again. Only an explicit marker in it settles the goal, and a settled goal means there is nothing to retry.

The token budget therefore binds across turns, not within one turn. The host keeps starting goal turns until a marker, failure, cancellation, or token limit stops it. `/goal resume` reopens a paused or normally stopped goal and sends `Continue your goal`. It preserves progress and token/retry usage. Completed goals, exhausted token or retry budgets, uncertain effects, and changed task lists cannot be resumed. If a turn is already running, that turn continues the goal instead; resume never starts a second concurrent turn. During login or compaction, resume is refused without changing the goal; retry once that operation finishes. `/goal clear` ends the goal. An active goal drives every turn a user starts while it is active, so pause or clear it before unrelated work.

## Completion

`goal complete` needs at least one output and accepts up to 32 outputs. An output must be non-empty, at most 512 characters, and free of line breaks. Completion records the outputs and sets the status to `completed`.

- Completion of a non-active goal is refused. A second completion fails.
- A completed goal accepts no further turn, retry, or stop.
- An empty output list is refused. A goal cannot report success without evidence.
- Nothing completes a goal automatically. Finishing the task board is not completion.

## Uncertain effects and changed tasks

`stop_uncertain` stops the goal and sets `resume_forbidden`. `resume` then fails with "a decision is required". No automatic continuation runs after an uncertain mutation.

A goal can record the task-board digest at the start. `check_tasks` compares the current digest. A change stops the goal with "task list changed". The controller never edits tasks and never restarts itself.

Cancellation uses `stop` with a reason. The stop and the reason are durable.

## Limits of this controller

- The controller itself schedules nothing. The server schedules the next goal turn; see [Continuation](#continuation).
- The console does not show the goal. Only the `goal` command reads it.
- The server reports the output tokens of each finished turn. Nothing else measures usage.
- `stop_uncertain` persists the stopped status, reason, and resume guard together in one atomic replacement.
