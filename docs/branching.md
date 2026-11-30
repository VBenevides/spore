# Branch, rewind, and the session tree

A branch is a new append-only session file. It copies only the selected journal prefix; the source file is never rewritten, truncated, or deleted. Copied tools are never replayed.

## TUI

| Command | Behavior |
|---|---|
| `/branch [NAME]` | Fork at the confirmed current page, optionally label the branch, and switch to the new session. |
| `/rewind [PAGE]` | Open a page picker, or rewind directly to a 1-based page, then fork there and switch. The new branch is labelled `rewind`. |
| `/tree` | Open a bounded overlay listing related branches and the current session's pages. Enter resumes a branch or rewinds to a page; Esc closes. |
| Ctrl+G | Shortcut for `/tree`. |

`/branch` and `/rewind` may ask for confirmation when a turn is active, follow-ups are queued, or attachments are pending. Confirmation is explicit: Enter or `y` continues; Esc or `n` keeps the current session unchanged. The server still refuses branch and rewind while a turn or authentication exchange is active. `/tree` is read-only and can show an active turn, but switching still requires an idle session.

The tree overlay keeps the conversation behind it. Rows are width-safe and bounded to 64 branches and 128 pages. Branch rows show a current marker, label, session identity, status, page count, creation time, and the last model when recorded. Page rows show the page number, a short prompt preview, prompt identity, and favorite/archive markers. The current branch or page closes the overlay when selected. Enter on another branch resumes it; Enter on another page creates a rewind branch.

## CLI equivalence

Stop the source server before using the host command. It takes the source journal's exclusive lock and never starts a provider or tool. Confirm the complete source record count first; each durable JSONL line is one record.

```text
spore-server branch SOURCE_SESSION --state-dir STATE_DIR --expected-records N
spore-server branch SOURCE_SESSION --state-dir STATE_DIR --expected-records N --page PAGE [--name LABEL]
```

Without `--page`, the command branches the complete current journal. With `--page`, it copies only the prefix through that completed 1-based page. `--expected-records` always describes the total source record count, so a changed journal fails instead of silently selecting another boundary. The command prints JSON with `session`, `source`, and `tools_replayed: false`; page branches also include `page`, `prompt_id`, `records`, and `label`. Use the returned identity with normal `--resume`.

The TUI uses the same harness operation through `branch_session`, `rewind_session`, and `session_tree`. Successful branch and rewind responses include the new snapshot and a `branch` object, and the server emits a `state` event with the new snapshot so the client switches to it.

## Page boundary and copied records

A page starts at a durable user message. Branching at page N copies the session header and records through the end of that page's interaction, stopping before the next user prompt. The selected interaction must have a terminal `interaction_timing` record with `completed`, `failed`, or `cancelled` status. An active or incomplete interaction is not a branch boundary.

The prefix keeps complete tool groups, interaction identities, terminal timings, favorites, archive checkpoints, summaries, steering, reconciliations, and usage records inside that prefix. A source branch's internal `branch_ready` marker is transport metadata and is not copied into a nested fork. The new header records parent identity, copied record count, a SHA-256 digest of the source prefix, and ancestry limited to sixteen generations. A durable completion marker follows the copied prefix. A failed or interrupted copy has no valid completion marker and cannot resume as a complete session.

Favorites and archive markers are preserved only when their records fall inside the copied prefix. A favorite saved later, after the branch point, is not copied. Pages keep their append-only prompt identities in the new file; no page is renumbered or rewritten. Usage attribution is copied with the prefix, and later usage belongs only to the branch that generated it.

## Session tree metadata

`session_tree` returns bounded JSON with `current`, `root`, `label`, `branches`, `pages`, `truncated`, `max_branches`, and `max_pages`. Branch metadata includes `session`, `label`, `parent`, `created`, `model`, `status`, `pages`, `preview`, and `current`. The current session is `active` or `idle`; related saved sessions are `saved`. Page metadata includes `page`, `prompt_id`, `archived`, `favorite`, `current`, and a short preview.

Previews are sanitized and limited to 80 characters. The response never includes owner paths, workspace paths, credentials, full transcripts, or tool arguments. Journal scans reject symlinks and non-private files, stop after bounded limits, and skip malformed or unrelated workspace sessions. `truncated` is true when the branch, page, directory, or per-file scan bound was reached.

## Fail-closed cases

Branch, rewind, and tree fail without modifying the source when:

- the session identity is missing, invalid, or stale for the current connection;
- the page does not exist or no longer resolves to a user prompt;
- the selected interaction has no terminal timing, or the prefix has unresolved tool effects;
- the source is incomplete, malformed, exceeds the record limit, or has a symlink/non-private journal;
- branch ancestry would exceed sixteen generations;
- the label is empty, longer than 80 characters, contains control characters, or contains a path separator;
- a turn or authentication exchange is active;
- the expected record count changed before a stopped-server copy.

The original session remains resumable in every rejection case. Rewind is not an in-place undo and does not delete later messages; it creates a new branch and leaves the original intact.

## Limitations

A branch is conversation history, not a workspace snapshot. Both sessions still refer to the same configured workspace unless the host separately provisions isolation. Concurrent external effects are not rolled back by copying conversation history.

Jobs, questions, task storage, loaded schemas, read receipts, browser state, and external effects are not cloned. Their old conversation references remain historical text and confer no authority in the new session. Persistent approval grants are workspace-scoped and shared across sessions and branches; they are not copied into a branch journal or used as branch authority. New prompts use new session-owned state. Queued TUI follow-ups are confirmed before branching and then continue in the new branch. The tree is a bounded point-in-time view; it does not live-refresh other processes or detect another process's active turn, so those sessions are reported as `saved`.
