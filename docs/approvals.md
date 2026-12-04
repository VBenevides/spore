# Approval prompts

Approval prompts are part of the persistent approval policy, not a second
security boundary. The execution sandbox remains the hard boundary. Approvals
decide whether one enabled tool call may run inside that boundary. A prompt
offers deny, allow once, and allow always.

In the TUI the prompt takes the composer and shows the tool name, its
arguments, and the three choices. Up and Left move the highlight back, Down,
Right, and Tab move it forward, and Enter answers the highlighted choice. The
key shortcuts still work: `Ctrl+Y` allows once, `Ctrl+A` or `Ctrl+Shift+Y`
allows always, and `Ctrl+N`, `Ctrl+C`, or `Escape` denies. The highlight starts
on `Allow once` for every new request.

## When approvals appear

The approval gate stays attached in every mode, independently of `tool_approvals`.
Download tools (`curl`, `wget`, `aria2c`, and httpie `http`/`https`) require approval in `lax` and `strict`, unless a matching Always allow grant exists.
Allow once applies only to that call; Always allow saves the same scoped grant used for other tools.

- `off` blocks download tools without prompting and allows other enabled tools inside the sandbox.
- `lax` asks for dangerous writes such as protected paths, writes outside the
  workspace, destructive deletes, forced git rewrites, and opaque interpreter or
  script commands (`python script.py`, `node script.js`, or shell script
  operands). Safe reads and writes run automatically.
- `strict` also asks for dangerous reads such as protected or secret paths,
  outside roots, and unknown or recursive read scopes.
- Forced read-only host inspection always runs `strict`; it cannot be lowered.

ASK/ACT is a separate tool-capability mode. ASK still refuses mutating tools and
shell execution. ACT permits enabled tools. Neither mode changes the sandbox or
the approval policy.

## Request and reply

When the guard returns Ask and no matching persistent grant exists, the server
emits `tool_approval_requested` with the tool name, bounded arguments, risk,
reasons, operations, matched rule, request ID, digest, the choices `deny`,
`allow_once`, and `allow_always`, and the default `deny`.
The client replies with `approve_tool` carrying the session, request ID, digest,
an explicit boolean `allow`, and an optional boolean `remember`. `remember`
defaults to false and is honored only when `allow` is true. The reply is
`{"answered":true,"single_use":!remember,"remembered":allow && remember}`.

A reply is consumed once and is bound to the session, request ID, digest,
policy revision, and pending request. Wrong, duplicate, stale, cancelled,
cross-session, or disconnected replies are refused. The prompt waits
indefinitely until the client replies, denies, cancels, or disconnects. The
default is deny.

Allow once runs only that call and never persists. Allow always persists an
exact grant and then runs the call. Deny never persists.

Approval does not switch ASK to ACT, enable another tool, change the approval
policy, or change the sandbox backend.

## Persistent grants

An always grant matches one exact `workspace + tool + scope`: the exact `bash`
command, the exact `read`, `write`, or `edit` path, or the exact serialized
arguments for other tools. No trimming or normalization is applied. Different
content at the same write path is covered by the path grant; a different
command, path, or argument set asks again.

Grants are owner-only in `state_dir/approval-grants.json`, limited to 256
entries, a 2 MiB file, a 128-byte tool name, and an 8192-byte scope. Insertion
is atomic with mode `0600`, and the file and its directory are fsynced. Missing
or invalid state starts empty and prompts again. A persistence failure denies
the call; the in-memory grant changes only after the file is durable.

A grant auto-allows only a guard `Ask`. It never bypasses ASK/ACT, tool
enablement, the sandbox, or a guard or sandbox denial. Grants are
workspace-scoped and shared across sessions and branches in that workspace.
There is no grant-management UI yet. To revoke grants, stop Spore and delete
`approval-grants.json`.

## Legacy settings

`permission_mode` remains for compatibility and now selects the approval policy
for one launch. `strict` selects `strict`, `guarded` selects `lax`, and
`permissive` and `yolo` select `off`. An explicit `--approval-policy` flag wins
over the preset. `tool_approvals` is legacy and does not gate approval-policy
prompts. `bash_allow` and `bash_default` do not create approval prompts. See
[approval policy](permissions.md).
