# Durable task tracking

Enable `todo` explicitly in the trusted host `tools` list. It is disabled by default. Task metadata does not grant execution authority or change model billing routes.

Each session has one phased board with a revision. There is at most one active task. The next pending task becomes active when no task is active. Completed and dropped tasks retain evidence. Restart and conversation archival do not remove the board.

## Model and headless updates

1. Read the board with the `todo` tool using `session`, or with the `read_tasks` RPC command.
2. Supply the current session and revision for each update. Use `update_tasks` for RPC updates.
3. Choose one change: `init`, `append`, `start`, `complete`, or `drop`. Identify phases and tasks by their exact names, not numeric IDs.
4. Include evidence when completing a task. Include a reason when dropping a task.
5. Read the current board after a stale-revision error. Do not repeat completed effects.

`init` accepts `phases`, each with a `name` and a list of task titles. It cannot overwrite saved work. `append` accepts `phase` and `tasks`. `start` selects an open `task`. `complete` accepts the active `task` and `evidence`. `drop` accepts an open `task` and `reason`.

The most recent identical update can be retried with its original revision. It returns the saved board without another effect. A different stale update fails. Earlier receipts are not kept indefinitely.

## Terminal panel

Use Ctrl+T in chat to open or close the task panel. Up and Down scroll saved titles, status, and evidence. Esc closes the panel. While the panel is open, keys and paste do not edit the chat draft. A question dialog has priority over the task panel.

## Storage and limits

Boards use separate locked storage under `state_dir/tasks/<session>/board.json`. They never open a second conversation-journal writer. Updates use an owner-only temporary file, file sync, rename, and directory sync. Confirmation follows durable storage. A storage failure stops further updates until the session is reopened and inspected.

Limits allow 16 phases, 128 uniquely titled tasks, 200-byte titles, and 2,000-byte evidence fields. Requests and saved files also have byte limits. Invalid states, unknown fields, stale sessions, and duplicate identities fail. Symlinked or world-readable saved state is rejected. Platforms without verified private-storage support reject activation.

Task records stay outside model messages and summaries unless the model explicitly requests them through the tool. Evidence records what the caller supplied. The board does not independently prove that a test ran.
