# State directory

Spore keeps session journals, credentials, settings, goals, tasks, jobs, and agent records in one private state directory. On Linux the default is `~/.spore`.

## Resolution order

When no more specific value is configured, the state directory is chosen without creating, copying, moving, or deleting anything:

1. `SPORE_STATE_DIR`, when set to a non-empty value.
2. An existing `~/.spore`.
3. An existing `$XDG_DATA_HOME/spore`, when `XDG_DATA_HOME` is set.
4. An existing `~/.local/share/spore`.
5. The new default, `~/.spore`.

An existing legacy directory is used in place. Spore does not move its contents to another directory automatically, so existing credentials and sessions remain readable in place. If both an old and a new directory exist, the order above selects one directory; it does not merge them.

`--state-dir DIR` on `spore-server` overrides both the environment and discovery. A `state_dir` value in an explicit `--config FILE` also overrides the environment default, while `--state-dir` remains the final override.

## Layout

The default `~/.spore` layout is:

- `config.yml` — the seeded YAML configuration used when no explicit `--config` file is selected. A fresh file has no provider or model (`provider` and `model` are null); select them with `/login` and `/model` or explicit launch flags.
- `sessions/` — new session journals.
- `sessions/<session>/command-output.json` — bounded local command-result blocks written by the TUI, separate from the journal and model context.
- `sessions/<session>/images/` — images stored for one session. Journals reference them as `spore-session://<session>/<name>` instead of embedding base64 payloads.
- `shell/` — the state-owned default HOME and TMPDIR for shell commands under `backend: none`. It is created with owner-only permissions (`0700`). `--shell-home` or `shell_home` selects a different absolute directory; an explicitly configured shell home is not automatically session-owned. Session scratch under `shell/<session-id>/` is deleted with its session. See [shell environment](shell-environment.md).
- `agent/` — optional persistent prompt overrides: `SYSTEM.md` replaces the native base prompt, `APPEND_SYSTEM.md` appends after the effective base, and `AGENT.md` replaces reviewed project instruction text. All three are optional. When present, each must be a real owner-only regular file in the owner-only `agent/` directory, with UTF-8 text, no NUL bytes, and at most 16 KiB. Symbolic links, unsafe permissions, nonregular files, invalid encoding, and oversized files stop prompt composition instead of being ignored. See [system prompt customization](prompt.md) and [reviewed project instructions](instructions.md).
- `skills/` — global native skill root shared by every workspace.
- `auth/` — private credential directory. `auth/auth.json` holds the logged-in account store. The directory must be owner-only (`0700`) and the file owner-only (`0600`).
- `requests/` — generated `/request` documents named `YYYY-MM-DD-HHh-MMm_[FEAT|BUG]_NAME.md`. The directory must be owner-only (`0700`) and each file owner-only (`0600`). Request documents never enter session history or model context.
- `approval-policy.json` — owner-only persistent approval mode (`off`, `lax`, or `strict`). A missing file loads `lax`; invalid or unsafe state fails closed to `strict`.
- `approval-grants.json` — owner-only persistent allow-always grants. Each entry is an exact `workspace + tool + scope`: the exact `bash` command, the exact `read`, `write`, or `edit` path, or the exact serialized arguments for other tools. Missing or invalid state starts empty and prompts again. Stop Spore and delete the file to revoke grants.
- `model-catalog.json` — private additions to the bundled model catalog, from the public Pi catalogs. It holds model names, limits, level maps, the last check time for each source, and an ETag. It holds no credential and no endpoint. A missing, oversized, or corrupt file is ignored. Delete it to drop every addition. See [model discovery](model-discovery.md#bundled-and-refreshed-catalog).

`skills/` contains global skills discoverable from `skills/SKILL.md` and `skills/<child>/SKILL.md`, one level deep, alongside `<workspace>/skills`. The state directory and `skills/` must remain non-symlink, owner-only directories; every skill file must be a non-symlink regular owner-only file, UTF-8 with no NUL, at most 16,000 bytes. Global files are re-verified and hashed on each discovery or load and never require `project_trust`. A symlinked or non-directory `skills/` fails discovery closed, while a missing `skills/` directory is fine. Identical duplicate skill files in the workspace and global roots are deduplicated; conflicting duplicate names or kinds fail the catalog closed. See [Skills, prompts, and user resources](resources.md).

Other state files, including settings, goals, tasks, jobs, and agent records, remain directly below the state directory.

A legacy credential file directly below the state directory (`auth.json`) remains readable. On the first credential read, Spore copies it to `auth/auth.json` under the canonical lock and leaves the legacy file unchanged. If both files exist, `auth/auth.json` wins, and new writes only update `auth/auth.json`.

New session journals are always written under `sessions/`. Legacy journals directly below the state directory remain readable, listable, and resumable. Spore does not migrate these journals. Storage cleanup can delete expired canonical or legacy journals. New sessions and branches never use the legacy root while `sessions/` is available.

Session images are stored next to their journal: `sessions/<session>/images/` for a canonical journal and `<session>/images/` for a legacy root journal. At startup, after preparing the state layout and before loading history, Spore deletes regular image files under `sessions/*/images/` whose modification time is at least three days old, removes empty image directories, and evicts least-recently-used images while retained session images exceed 256 MiB. Symlinks are never followed, non-image files are kept, and per-file failures are ignored. Journal records keep the `spore-session://<session>/<name>` reference and reload the bytes when present; a pruned or missing file drops that image part without failing the session.

Application snapshots include the absolute `state_dir` so a client can create and write the session image directory. The state directory is created with owner-only permissions (`0700`), and the session and `images/` directories must also remain real owner-only directories.

## Local command display state

The TUI writes command results to `sessions/<session>/command-output.json` using the snapshot's `state_dir` and session identity. This JSON file is display state, not a session journal. It does not change the server's ownership of journals or enter a provider request.

Each block stores its result text, an optional command header, page identity, submission counter, and position anchor. Old blocks without a header remain readable. The TUI reloads blocks when it changes session identity. Results that arrive before a page exists attach to the saved interaction once its page is confirmed.

The store retains at most 128 blocks and 1 MiB of serialized JSON. Result text is bounded to 64 KiB, and command text to 16 KiB. Writes use owner-only atomic replacement through the TUI persistence layer. Invalid session IDs and symlink targets are refused. Automatic notices remain transient and are not written to this file.

| Component | Responsibility | Interface and ownership |
| --- | --- | --- |
| [Command routing](../internal/tui/commands_core.go) | Associate results with explicit commands | Local calls and matched JSON-RPC response IDs |
| [Command output store](../internal/tui/command_output.go) | Bound, anchor, save, and reload blocks | TUI-owned `command-output.json` |
| [Persistence helpers](../internal/tui/persistence.go) | Validate private reads and atomic writes | Local filesystem, separate from server journals |
| [Transcript rendering](../internal/tui/client_render.go) | Insert visible blocks on their owning page | Display-only sections and cache signatures |

See [command results and automatic notices](tui.md#command-results-and-automatic-notices) for the visible behavior.

## Storage retention

Startup runs storage cleanup asynchronously. `/storage clean` runs the same policy immediately. Configure both bounds in `/settings` → General → Storage:

| Key | Default | Behavior |
| --- | --- | --- |
| `session_retention_days` | `7` | Delete journals untouched for this many days, with their canonical image directory, saved jobs, and session scratch |
| `archived_tool_limit_kb` | `32` | Shorten stored tool output before the latest context checkpoint or slim projection without changing active model context |

Slim sessions keep only the newest full `pi_session` projection payload; older snapshots are compacted to identity, header, and context-size metadata. Storage cleanup applies that compaction as well as archived tool-output pruning even when the tool-output bound is `0`. Set a bound to `0` to disable it. Favorite pages do not protect their session. Open journals and the current session are kept. Shared caches such as `shell/.cargo` are not removed. Old `shell/spore-*` directories and expired session scratch roots without journals are eligible for cleanup. Arbitrary copied repositories are not automatically session-owned.

Storage cleanup also runs every 30 minutes while the server is active. Each pass checks `<host tmp>/spore/sandbox_*` across all sessions and `<state>/shell/tmp/sandbox_*`. Live owners and the current session stay protected. A dead owner's directory is eligible immediately. A directory without a known owner expires after 12 hours. Other names in `<host tmp>/spore` stay untouched.

Each startup, periodic, or `/storage clean` pass also checks `.agent-work/tmp` in the current workspace, when that directory exists. Files of any name, including hidden files and nested files, expire when their modification time is at least 12 hours old. Directories and newer files remain. This project temporary area has no session-owner protection. Do not store durable reports, checkpoints, or long-lived inputs there. Cleanup does not follow symbolic links or change permissions. Old links are unlinked without touching their targets. The rest of `.agent-work` stays untouched.

The independent image-age and image-size cleanup described above still applies. Disabling session retention does not disable image cleanup or temporary-file cleanup.

Each journal has a 64 MiB cap. Before appending a record that would cross it, Spore rolls the journal over in the same session: old records become small tombstones that preserve record positions and prompt identities, recent complete pages stay readable, and the newest record is kept. Model, thinking, mode, and yolo selections stay in place. No new session is created; the rollover drops old message content from the journal so the interaction can continue.

`/session delete` soft-deletes the current session using a private `trash/<session>.json` tombstone and switches to a fresh session. The journal and session-owned payloads stay in place, excluded from normal retention and image pruning while in trash. `/session trash` lists restorable sessions from the current project; selecting one removes its tombstone and refreshes journal idle retention without switching sessions. Deleted sessions cannot be explicitly or automatically resumed until restored. The restore window ends exactly seven days after deletion. The next startup or `/storage clean` pass permanently removes expired journals (including shadowed legacy copies), images, saved jobs, and scratch, even if normal session retention is disabled. Locked journals are deferred until a later pass.

Storage cleanup does not parse an idle journal. It takes the writer lock and reads the first line to check the workspace. Pruning streams the journal once and rewrites only a journal that has an output over the limit or an older full projection snapshot. A pruned text keeps its original size in a notice, so a later pass does not cut it again. Slim projection pruning also refreshes the latest projection's history digest for the shortened archived prefix. See [memory use](memory.md).

Implementation: [storage policy](../internal/harness/storage.go) and [journal maintenance](../internal/harness/sessions.go).

## Journal durability

Outside a turn, each journal record is synced before the append returns. During a turn, the records share a sync. The server syncs the journal before it starts a tool that can change state, and at turn end. A tool can change state if it is not read-only or does not support parallel calls. A stopped process loses no appended record. A power loss can lose the records after the last sync, but never a record before it. At most about 256 KiB wait for a sync. The next open removes a damaged tail of that size.

## Privacy and validation

At startup Spore creates a missing state directory with owner-only permissions (`0700`). It validates an existing directory instead of changing it: if group or other users have any access, launch fails. Set the permissions correctly yourself before retrying. A non-directory at the state path is also rejected.

The state directory must be outside the workspace and every `--read-only` root. This prevents credentials and journals from being exposed through mounted project paths.

No automatic state-directory migration is performed; the only in-place compatibility copy is the credential migration described above. To move other existing data, stop all Spore processes, move the complete directory yourself while preserving owner-only permissions, then launch with `--state-dir` pointing at the new location or with `SPORE_STATE_DIR` set. Verify the result before deleting anything. Never copy credentials into a project directory.
