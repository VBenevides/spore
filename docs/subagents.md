# Isolated workspace subagents

This page describes the isolated workspace helper used by [agent delegation](delegation.md) when `spawn` has `isolated: true`. In that mode a subagent works in a private copy of the workspace. Its edits reach the parent only through one explicit apply that detects concurrent parent edits.

Delegation defaults to sharing the parent's workspace instead. Shared children still have independent conversations, journals, and execution environments, with unchanged context and policy restrictions, but their edits are visible immediately. No copy is made, so the 2000-file/64-MiB copy caps do not apply. Shared mode provides no attributed changed-path list: `inspect` returns `shared_workspace: true`, `changes: null`, and an explicit note that edits are not tracked. `read` and `apply` refuse shared results and direct the orchestrator to normal tools to review files or `git diff`. Failed or cancelled shared children may already have edited files; cancellation does not undo those edits. Shared `discard` forgets the record only, without filesystem rollback or deletion. The copy, change tracking, apply, and copy deletion behavior below applies only to isolated mode.

## Prepare

`Subagent::prepare(state_dir, parent)` copies the parent workspace into `state_dir/agents/agent-<hex>`.

- Directories and the copy root are created with owner-only permissions.
- Regular files are copied. The loader records a SHA-256 digest for each copied file.
- Symbolic links are skipped. Special files are skipped.
- Secret-like names are skipped. The list covers `.env` and `.env.*`, `.netrc`, `.npmrc`, `.pgpass`, `.aws`, `.ssh`, `.gnupg`, `.git`, `id_rsa*`, `id_ed25519*`, `credentials*`, `*.pem`, `*.key`, `*.p12`, and this tool's own state files.
- The copy stops at 2000 files or 64 MiB and removes the partial copy.

A child process must run with `workspace()` as its workspace, so the existing execution policy applies to the copy. Child permissions cannot exceed the parent authority because the child uses the same tool policy and execution backend.

## Changes

`changed()` compares the copy with the recorded digests and returns sorted changes with the kind `added`, `modified`, or `deleted`. A symbolic link inside the copy is an error. A removed copy is an error, not an empty result.

## Apply

`apply(parent)` is the explicit review step.

1. It reads every change and refuses more than 64 changes.
2. It checks every target before writing anything. A parent file that changed after the copy started refuses the whole apply. A parent file that disappeared, or a new parent file that collides with a child addition, also refuses the whole apply. A symbolic-link target is refused.
3. It writes the changes and syncs each file.
4. It writes `result.json` in the child copy with the id, the time, the base digests, and the applied change list.

Nothing is applied unless every change passes. A second apply is refused. An empty change set is refused.

## Cancellation and crashes

- `discard()` removes the child copy.
- A dropped subagent keeps its copy, so an operator can inspect it.
- A crash during prepare leaves at most a partial private copy. It never touches the parent.
- A crash during apply can leave a partially applied set. Review the parent state before another apply.

## Limits of this contract

- The copy is a plain directory, not a filesystem snapshot. A child process can still read any host path allowed by the execution backend, so use a sandboxed backend for untrusted work.
- The apply is not atomic across files. It checks conflicts first and then writes.
- The copy helper has no scheduling or budget of its own. [Agent delegation](delegation.md) adds a bounded child-agent event pool with independent contexts. Explicit apply is used only for optional isolated children, not shared-workspace children.
- The console has no dedicated subagent panel. Delegation uses tool calls and terminal events.

## Verification

`crates/spore-harness/tests/subagents.rs` covers secret exclusion, base digests, private permissions, child edits staying local, apply, provenance, a parent edit after the copy, a removed or new parent file, an empty result, the change bound, a symbolic link in the copy, a symbolic link in the parent, discard, and a removed copy.
