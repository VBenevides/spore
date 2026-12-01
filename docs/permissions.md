# Approval policy, ASK/ACT, and the sandbox boundary

The execution sandbox is the only hard security boundary. Approval policy is a
separate usability layer that decides when an enabled tool call needs
confirmation before it runs inside that sandbox.

ASK/ACT is a tool-capability mode, not a security boundary. ASK permits
read-only tools and refuses mutating tools or shell execution. ACT permits the
enabled tools. Neither mode strengthens or weakens the sandbox.

## Approval policy modes

The persistent mode is stored as `approval-policy.json` in the private state
directory:

| Mode | Behavior |
|---|---|
| `off` | No approval decisions and no guard hard-denies. Enabled tools run without prompts inside the sandbox. |
| `lax` | Safe reads and safe writes run automatically. Dangerous writes ask. |
| `strict` | Lax plus asks for dangerous reads such as protected or secret paths, outside roots, and unknown or recursive read scopes. |

The default is `lax`. A missing state file loads `lax`. Invalid or unsafe state
fails closed to `strict`. Forced read-only host inspection always uses
`strict`, and the mode cannot be lowered while that posture is active.

Dangerous writes include opaque interpreter or script commands, protected paths,
writes outside the workspace, destructive deletes, forced git rewrites, and
unknown or unanalyzable mutation scopes.

## Guard decisions

The deterministic guard lives in `crates/spore-policy/src/guard.rs`. It
classifies shell commands and file-tool paths after resolving them.

- **Allow** runs the call without a prompt.
- **Ask** requests approval when the approval gate is attached. The request
  includes risk, reasons, operations, and the matched rule.
- **Deny** is not used as a security verdict by `lax` or `strict`; legacy
  denial rules become high-risk asks. The sandbox remains the hard boundary.

Under `lax`, shell commands and read-tool calls pass path checks first, so a
protected or outside-workspace read asks. Under `strict`, read asks remain
visible. Under `off`, every guard decision is Allow.

The legacy `bash_allow` list still validates for compatibility but is not a
safety source and does not create prompts. `bash_default` no longer produces
approval prompts. Hard `bash_deny` patterns become asks under lax/strict.

## Persistent grants

An allow-always reply stores one exact `workspace + tool + scope` grant: the
exact `bash` command, the exact `read`, `write`, or `edit` path, or the exact
serialized arguments for other tools. No trimming or normalization is applied.
A grant for a write path covers different content at that same path; a
different command, path, or argument set asks again.

Grants are owner-only in `state_dir/approval-grants.json`, with up to 256
entries and bounded tool and scope sizes. Writes are atomic with mode `0600`,
and the file and its directory are fsynced. Missing or invalid state starts
empty and prompts again; a persistence failure denies the call. Allow once and
deny never persist.

A grant auto-allows only a guard `Ask`. It never bypasses ASK/ACT, tool
enablement, the sandbox, or a guard or sandbox denial. Grants are
workspace-scoped and shared across sessions and branches in that workspace.
There is no grant-management UI yet; to revoke grants, stop Spore and delete
`approval-grants.json`.

## Legacy permission fields

`permission_mode`, `tool_approvals`, `bash_allow`, and `bash_default` remain in
configuration for compatibility and launch/UX behavior only. They do not add a
second security layer:

- `permission_mode` selects the approval policy for the launch through a preset
  mapping: `strict` selects `strict`, `guarded` selects `lax`, and `permissive`
  and `yolo` select `off`. It does not decide whether the guard is attached and
  does not change ASK/ACT.
- `tool_approvals` no longer controls approval-policy prompts. The gate is
  attached whenever the approval policy is not `off`.
- ASK/ACT still comes from `mode` and keeps its existing capability rules.

## Configuration

`--approval-policy off|lax|strict` selects the policy for one session and does
not write the state file. `--permission-mode` applies the legacy preset mapping
when that explicit flag is absent, and the persisted policy applies when neither
flag is present.

The approval policy is toggled through the protocol command
`SetApprovalPolicy` and persisted by the server. `None` reads the current mode;
`off`, `lax`, or `strict` sets it. A set requires an idle application and is
rejected on a read-only host, which is locked to `strict`.

`ApprovalProfile` reads the command profile. Each bash call is appended to
`approval-profile.jsonl` in the private state directory, shared by every session
there, and the newest 1,000 entries are kept. Every entry records the policy in
use plus what `lax` and `strict` would decide, so the history stays meaningful
while approvals are `off`. The file is owner-only, and recording never changes a
tool call.

The guard policy still comes from `permissions` and the workspace/backend
configuration. The example below shows these legacy guard inputs; it does not
add a second security layer. `bash_default` and `bash_allow` remain accepted for
compatibility and do not create approval prompts.

```yaml
permissions:
  outside_read: ask
  outside_write: deny
  outside_shell: ask
  bash_default: ask
  bash_allow:
    - pwd
    - git status*
    - cargo test*
  bash_deny:
    - sudo*
    - "rm -rf /"
  protected_read: ask
  protected_write: deny
  protected_paths:
    - ".git/**"
    - ".env"
    - "**/.ssh/**"
```

Each action is `allow`, `ask`, or `deny`. Omitted entries use the factory
values. The guard still validates glob patterns, rule counts, and pattern
lengths at launch.

## Runtime behavior

Application startup builds the guard and attaches it to the tool policy even
when legacy permission fields are absent. The approval gate is attached
whenever the approval policy is not `off`, regardless of `tool_approvals`.

Guard decisions run before a tool call is dispatched:

- **Allow** executes normally.
- **Ask** sends one approval request when the gate is attached and no exact
  grant matches. Allow once runs only that call; allow always also persists the
  exact grant. A denial stops the call; a request waits until answered, denied,
  or cancelled.
- **Deny** from a legacy rule is converted to a high-risk ask under lax/strict.

With `off`, no approval gate is attached and guard decisions are Allow. The
sandbox policy still applies.

Delegated children inherit the parent guard. Children have no approval UI, so
their asks fail closed. The sandbox and ASK/ACT capability rules still apply.

## Read-only host inspection

Forced read-only host inspection is a fixed profile. The application forces
the approval policy to `strict`, refuses lowering it, and keeps ASK mode. State
and credential paths remain protected and ask or deny according to the
inspection guard policy.

## Limitations

- The guard is deterministic; there is no model-based adjudication.
- Unknown or unparsable shell input asks rather than being guessed safe.
- A guard decision is a usability decision, not proof of safety. The sandbox
  and startup secret-path masking remain separate mechanisms.
- Internal check and MCP command paths, non-shell and non-file tools, and
  controls such as questions, tasks, jobs, resources, and delegation retain
  their existing capability and sandbox checks.
