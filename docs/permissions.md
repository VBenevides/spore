# Approval policy, PLAN/EXEC, and the sandbox boundary

The execution sandbox is the only hard security boundary. Approval policy is a
separate usability layer that decides when an enabled tool call needs
confirmation before it runs inside that sandbox.

PLAN/EXEC is a tool-capability mode, not a security boundary. PLAN permits
read-only tools. It also permits `write` and `edit` under `.agent-work/` in the
workspace, and refuses other mutations. EXEC permits the enabled tools. Neither mode strengthens or weakens the sandbox.

A PLAN write is refused when the path leaves `.agent-work/`, contains `..`, or
passes through a symlink or a hard-linked file. `write` creates the missing
folders. The guard and the approval policy still apply. Read-only host
inspection permits no write. The names `ask` and `act` still load, as do
`--ask` and `--act`.

## Approval policy modes

The persistent mode is stored as `approval-policy.json` in the private state
directory:

| Mode | Behavior |
|---|---|
| `off` | No approval decisions. Enabled tools run without prompts inside the sandbox. The hard path denial still applies, and a read outside the workspace and home is refused. |
| `lax` | Safe reads and safe writes run automatically. Dangerous writes ask. |
| `strict` | Lax plus asks for dangerous reads such as protected or secret paths, outside roots, and unknown or recursive read scopes. |

The default is `lax`. A missing state file loads `lax`. Invalid or unsafe state
fails closed to `strict`. Forced read-only host inspection always uses
`strict`, and the mode cannot be lowered while that posture is active.

Dangerous writes include opaque interpreter or script commands, protected paths,
writes outside the workspace, destructive deletes, forced git rewrites, and
unknown or unanalyzable mutation scopes.

## Autonomous work with approval off

When the effective approval policy is `off`, both presets receive autonomous-work guidance.
The agent must not wait for routine answers. It uses safe defaults for minor choices and verifies authorized work.
Missing credentials, destructive ambiguity, or a missing required target must produce a blocker instead of an invented answer.
The agent stops when the task is complete or blocked. Cancellation and later user instructions still apply.

This guidance grants no extra tool, path, network, billing, or sandbox authority.
PLAN and forced host inspection retain their limits.
Live policy changes and session switches determine the guidance for the next composed prompt.
Custom base prompts retain their content. Conditional host guidance remains separate from the base.
Prompt text does not prove that a model follows these rules.

## Guard decisions

The deterministic guard lives in `internal/policy/guard.go`. It
classifies shell commands and file-tool paths after resolving them.

- **Allow** runs the call without a prompt.
- **Ask** requests approval when the approval gate is attached. The request
  includes risk, reasons, operations, and the matched rule.
- **Deny** is not used as a security verdict by `lax` or `strict` for a legacy
  rule; a legacy denial rule becomes a high-risk ask. A match from the hard path
  lists is always a `Deny`, in every mode. The sandbox remains the final
  boundary.

Under `lax`, shell commands and read-tool calls pass path checks first, so a
protected or outside-workspace read asks. Under `strict`, read asks remain
visible. Under `off`, a hard path denial and a read outside the workspace and
home are refused.

The legacy `bash_allow` list still validates for compatibility but is not a
safety source and does not create prompts. `bash_default` no longer produces
approval prompts. Hard `bash_deny` patterns become asks under lax/strict.

## Path conflicts and automatic restart

The File Permissions menu marks tabs with conflicting rules in red.
A yellow row shows the rule that wins an overlap.
A light-red row shows the rule that loses that overlap.
Each row also names the controlling rule, so colors are not required.
A partial overlap does not make the whole writable root unusable.

The check expands `~/` and resolves existing filesystem aliases.
It reports uncertain glob intersections as `possible partial overlap` without scanning private files.
These warnings do not change access rules or remove saved paths.
Read exceptions do not override write denials.

A saved path change schedules an automatic restart of the current Spore server.
The server preserves the session identity and the client connection.
It waits for active interactions, side questions, and managed jobs to finish.
Launch-only settings use the same restart queue.
Rejected edits and unchanged path lists do not schedule a restart.
Other running Spore processes keep their existing sandbox until they restart.

## Managed job output

A sandboxed job captures stdout and stderr in a private directory under `/output`.
The host copies both streams to its job storage while the job runs.
Only the host opens the persistent destination files.
The sandbox does not receive their host paths or write access to the state directory.
The home can remain read-only, including `~/.spore`.

The host limits each copied stream to 8 MiB and retains the original source file handles.
Replacing a sandbox filename cannot redirect the host to another source file.
The final copy preserves available output on completion, timeout, or cancellation.
The private capture directory is removed when the operation ends.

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

A grant auto-allows only a guard `Ask`. It never bypasses PLAN/EXEC, tool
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
  does not change PLAN/EXEC. Settings shows an **Approval policy** row instead of
  this field. A policy saved there, or by `/approval-policy`, removes a saved
  `permission_mode`.
- `tool_approvals` no longer controls approval-policy prompts. The gate is
  attached whenever the approval policy is not `off`.
- PLAN/EXEC still comes from `mode` and keeps its existing capability rules.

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

With `off`, no approval gate is attached. A hard path denial still refuses the
call, because the hard list does not depend on the approval mode. A read outside
the workspace and home is also refused unless `outside_read` is `allow`. The
sandbox policy still applies.

## Hard path denial

`<state_dir>/path-permissions.json` holds three lists that stay closed in every
approval mode:

| List | Effect |
|---|---|
| `deny_read` | A read, a write, or an edit of a matching path is refused. |
| `deny_write` | A write or an edit is refused. A read stays available. |
| `allow_exceptions` | A matching path stays readable although `deny_read` matches it. It never opens a `deny_write` path. |

The file is owner-only, versioned, and bounded. A missing file loads the
built-in defaults. An unsafe, invalid, oversized, symlinked, or newer file fails
closed to the same defaults, never to an empty list.

The defaults deny the usual secret locations: `~/.ssh`, `~/.aws`, `~/.gnupg`,
`~/.kube`, `~/.docker/config.json`, `~/.config/gcloud`, `~/.azure`,
`~/.config/gh`,
`~/.config/op`, `~/.password-store`, the Spore account store, `~/.netrc`,
`~/.git-credentials`, `~/.pypirc`, `~/.npmrc`, the Cargo credentials, and a
matching `**/.env`, `**/.env.*`, `**/*.pem`, `**/id_rsa*`, or `**/id_ed25519*`
anywhere. The account store and the approval lists under the active state
directory are denied for writes. `.env.example` and `.env.sample` stay readable
through `allow_exceptions`, also in the sandbox. `**/*.pem` does not cover
`certifi/cacert.pem`, which holds public certificates.

The settings page edits the lists. Settings → Sandbox → **File Permissions**
holds one row per list: Blocked paths, Read-only paths, Allowed exceptions, and
Extra writable roots. It also holds one row for each guard list: Allowed
commands, Denied commands, and Protected paths. Each row opens the menu on its
list. The guard lists are saved in the configuration file.

The menu shows one tab per list on a fixed line at the top. The line does not
scroll with the rows. The open list is marked with brackets and a highlight.
`Tab` and `Shift+Tab` switch the list, and a click on a tab name switches it
too. `Up` and `Down` move inside the
open list and stop at its first or last row, so an arrow key never changes the
list. `A` adds a row, `E` edits the selected row, `D` deletes it, `R` resets
the four path lists to the built-in defaults, and `Esc` closes the prompt first and then
the menu. A change that widens access, such as a new writable root or a deleted
blocked row, asks for a confirmation that names the path. The change applies on
the next restart.

On a guard list tab, `R` resets that list only. A new or changed allow rule, a
changed or deleted deny rule or protected path, and each guard list reset ask for
a confirmation. A rule in both lists still needs an explicit approval. A guard
edit is refused when the settings changed after the menu opened.

The agent cannot edit the lists.

The file tools resolve a path once, check it, and then check the opened
descriptor again through `/proc/self/fd`. A symlink swapped between the two steps
is refused. A hard link inside the workspace to a denied file is not detected,
because the path is the workspace name.

## Credential flags

Three boolean settings in Settings → Sandbox → **Credentials** open one family
of key files on request. Every flag is off by default.

| Setting | Files that become readable |
|---|---|
| `credentials_aws` | `~/.aws/credentials` and `~/.aws/config` |
| `credentials_gcloud` | `~/.config/gcloud/application_default_credentials.json` and `~/.config/gcloud/credentials.db` |
| `credentials_kubernetes` | `~/.kube/config` |

A flag appends narrow rows to `allow_exceptions` when `Config.DenyPaths()`
builds the lists. The `deny_read` rows stay in place, so only the named files
open. A cached SSO token, the legacy gcloud database, and the Kubernetes HTTP
cache stay denied. No SSH and no GPG flag exists.

An enabled flag exposes the value to the agent and to every shell command it
runs. Turn the flag off when the work is done. A change applies on the restart
that Apply performs.

## Extra writable roots

`writable_roots` lists extra project directories that stay writable, so one
session can work across projects. Each root is mounted at its host path. The
list is refused at launch when a row is relative, missing, not a directory, or
a system or credential location such as `/`, `/etc`, `/usr`, `/var`, `/proc`,
`/dev`, `$HOME`, `~/.spore`, `~/.ssh`, `~/.aws`, or `~/.gnupg`. A root above 32
rows is refused. A symlink row is resolved first.

Inside a writable root, `.git/hooks`, `.git/config`, and `.spore` mount
read-only. The hard denial lists apply inside every root. A write outside every
root still follows `outside_write`. The `none` backend has no mount and keeps
the guard rules, so a write there depends on the approval policy.

## Downloads and uploads

`browser_use` blocks downloads unless **Browser downloads** is on. See
[browser downloads](browser.md#downloads).

A safe download is one `GET` that writes one file into the download folder.
`curl -L -o .agent-work/downloads/k6.tgz <github url>` runs in every mode.

The guard refuses these in every mode:

- a URL with a query string, a fragment, or user information;
- an output outside the download folder, or no output at all;
- a pipe or a substitution that hands the bytes to another command;
- a redirect (`-L`, `--location`) to a host outside the GitHub list;
- a wget redirect limit above five for a GitHub host.

An upload asks in `lax` and `strict`, and is refused in `off`. The upload forms
are `-d`, `--data`, `--data-binary`, `--data-raw`, `--data-urlencode`, `-F`,
`--form`, `-T`, `--upload-file`, `--json`, `-X POST`, `-X PUT`, `-X DELETE`,
`-XPOST`, `-XDELETE`, `--request=POST`, `--request=DELETE`, `wget --post-data`,
`wget --post-file`, and `wget --method=POST`. A loopback download keeps its
older exemption, because it never leaves the machine, except when it sends data.

An interpreter that runs a file from the download folder asks in `lax` and
`strict`, and is refused in `off`. The sandbox mounts the folder writable and
remounts it `noexec` before `bwrap` starts, so a direct execution fails. A
header such as `-H 'Authorization: ...'` is allowed, and a header can carry data
in principle. That limit stays recorded.

The folder is `.agent-work/downloads` when it exists, and
`<state_dir>/downloads` otherwise. It is created with owner-only rights and
pruned after 48 hours. A host that cannot make the `noexec` mount fails closed
with a named error instead of claiming the protection.

## Shell limits

The shell guard reads command text, not behavior. A literal path in the command
is denied, including a path inside `bash -c`, `sh -c`, a pipeline, a redirect, or
a program argument. A dynamic argument keeps a literal tail, so
`cat "$HOME/.ssh/id_rsa"` and `cat $(echo ~/.ssh/id_rsa)` are denied.

The guard cannot stop a path that a program builds at run time, such as
`python3 -c "open(os.path.join(home,'.ssh','id_rsa'))"`. A glob that hides the
whole denied name, such as `~/.s*/*`, is not expanded. In `off` mode these
commands run.

The `bubblewrap` backend closes this gap. It mounts each denied path over an
empty file or an empty directory, for the workspace, the extra roots, and
the visible home at its real path. A `deny_write` path mounts read-only, so a read still works. A
denied path that does not exist adds no mount. The mask list is built again for
each command, so a secret that a command creates in the workspace is hidden from
the next one. A
secret that appears while a command runs is visible to that command. A list
above 256 masks fails with a named error.

Delegated children inherit the parent guard. Children have no approval UI, so
their asks fail closed. The sandbox and PLAN/EXEC capability rules still apply.

## Read-only host inspection

Forced read-only host inspection is a fixed profile. The application forces
the approval policy to `strict`, refuses lowering it, and keeps PLAN mode. State
and credential paths remain protected and ask or deny according to the
inspection guard policy.

## Limitations

- The guard is deterministic; there is no model-based adjudication.
- Unknown or unparsable shell input asks rather than being guessed safe.
- A guard decision is a usability decision, not proof of safety. The sandbox
  and startup secret-path masking remain separate mechanisms.
- The shell guard reads text. A program that builds a secret path at run time is
  not detected. Use the `bubblewrap` backend when a program must not reach a
  secret path.
- Internal check and MCP command paths, non-shell and non-file tools, and
  controls such as questions, tasks, jobs, resources, and delegation retain
  their existing capability and sandbox checks.
