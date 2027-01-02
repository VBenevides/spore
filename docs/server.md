# Headless server

`spore-server` runs the Spore AI coding harness without a terminal. It owns model requests, tool execution, credentials, and session state.

Build with `make build`. Run `build/go/spore-server --help` for launch options.

A fresh configuration selects no provider and no model. A prompt in that state fails with `No model is selected. Connect a provider with /login, then select a model with /model.` In the TUI, run `/login` and then `/model`. Headless launches can use `--provider PROVIDER` and optionally `--model ID`; `--provider` alone uses that provider's built-in model default, while a bare `--model` without a provider leaves the route unselected.

The default backend is Bubblewrap and the default policy is EXEC with approval policy `lax`: safe enabled write, edit, and shell calls run without prompts, while dangerous writes ask. `--exec` remains accepted but is redundant on a fresh configuration; select `--plan` to restrict mutations and shell execution. Delegation is off by default. Enable it with `--delegate` or `delegation_enabled: true`. Children use the selected backend. With explicit `--backend none`, children run with host-user privileges and no OS isolation.

## Authentication

```text
spore-server login codex
spore-server login claude
spore-server logout claude
spore-server accounts codex
spore-server accounts codex --select account-0123456789abcdef
spore-server accounts codex --remove account-0123456789abcdef
```

Login prints a browser URL to stderr and reads manual completion from stdin. Use a terminal, not the JSON-RPC connection, for authentication commands.

API keys can come from `OPENAI_API_KEY` or `ANTHROPIC_API_KEY`. To store a key, run `spore-server key openai` or `spore-server key anthropic` and supply the key on stdin. The key is not a command argument. Terminal input is not hidden in this initial version; prefer a secure pipe or the provider environment variable.

Credentials default to `~/.spore`; new session journals are written under `~/.spore/sessions/`. An existing `$XDG_DATA_HOME/spore` or `~/.local/share/spore` is used in place instead, so legacy data is never moved automatically. Legacy session journals stored directly below the state directory remain readable and resumable; mixed canonical and legacy journals can coexist. `SPORE_STATE_DIR` changes the default; `--state-dir` overrides it. The directory must be private and outside all mounted project roots. Existing public permissions are rejected, not changed silently. See [state directory](state.md).

## System prompt customization

Headless commands inspect and change the optional user system-prompt section without starting a provider or a JSON-RPC connection:

```text
spore-server prompt show [--state-dir DIR]
spore-server prompt set FILE [--state-dir DIR]
spore-server prompt reset [--state-dir DIR]
```

`show` writes the redacted effective main-agent prompt to stdout. `set` reads one regular UTF-8 file of at most 16 KiB and atomically stores it with owner-only permissions in `system_prompt.md` below the state directory. Empty input is equivalent to `reset`. `reset` removes the file and succeeds when it is already absent. Validation, permission, and read errors exit nonzero with a diagnostic on stderr; customization content is not echoed.

The fixed base safety text is always first and cannot be removed. User customization is supplemental, reviewed project instructions follow it, and delegated children inherit the same sections plus child directives. Run `spore-server prompt show` to see the exact composition. See [system prompt customization](prompt.md) for the security contract.

## Launch examples

```text
spore-server --provider codex --workspace /path/to/project --exec
spore-server --provider claude --workspace /path/to/project --exec
spore-server --provider anthropic --backend none --exec
```

Select agent components separately from the execution sandbox:

```sh
spore-server --agent-backend spore-slim --backend bubblewrap
spore-server --agent-backend spore-regular --tool-schemas-source spore-slim
```

`--agent-backend` accepts `spore-regular` and `spore-slim`. Use `--backend bubblewrap`, `--backend none`, or `--backend docker` to select an execution backend.

Both presets support all registered provider routes. See [backend composition](native-backends.md) for all eight component selectors and legacy aliases.

`--thinking-level` selects a supported reasoning effort. `--no-reasoning-trace` disables streaming and journaling of provider-exposed reasoning without changing that effort.

Use `--config FILE` only for trusted YAML or JSON configuration. Explicit CLI settings override that file. No repository configuration is discovered automatically.

Add `--read-only DIR` for each reference root.

Host execution (`--backend none`) inherits a filtered launching environment by default. `--shell-env KEY=VALUE` adds an allowlisted override and can be repeated.

`--shell-home PATH` overrides both HOME and TMPDIR. Without it, host commands preserve the launching shell's HOME and TMPDIR, with a private fallback for each missing value.

`--clean-env` disables inheritance and uses `state_dir/shell` for the default HOME and TMPDIR. Sandbox backends keep a private environment and home.

`--sandbox-ssh-agent` and `--no-sandbox-ssh-agent` control SSH-agent forwarding. See [shell environment](shell-environment.md) for the exact filtering and permission rules.

## Read-only host inspection

`--read-only-host` forces backend `none`, a locked PLAN tool mode with no EXEC, and the `strict` approval policy, which cannot be lowered. Only the `read` and `inspect` tools are advertised; edits, shell, jobs, and delegation are unavailable, along with web and sandbox networking. A guard covers the Spore state directory and common credential locations. Auto-resume is disabled. The `state` snapshot reports `read_only_host`, `mode_locked`, `read_only_reason`, and `inspection_tools`. Settings stay editable so the local configuration can still be corrected; credential and model writes are rejected, and the API proxy listener cannot be started.

The server may enter read-only host mode automatically when startup fails because the state directory is inside the inspected workspace or the sandbox secret-path scan exceeds its entry limit; `read_only_reason` records the trigger. Unsupported startup failures remain errors.

## Sessions and auto-resume

`list_sessions` returns only journals whose session header names the configured workspace. Each row contains `id`, `workspace`, `path`, `label`, `preview`, `modified`, `messages`, and `current`. The listing scans the canonical `state_dir/sessions/` directory first, then legacy `state_dir/*.jsonl` journals, deduplicating by session identifier in favor of canonical. It reads at most 64 KiB from each of at most 10,000 directory entries and returns at most 128 rows, newest first. Invalid, unreadable, non-private, and symlinked journal files are skipped rather than failing the list.

`--auto-resume` resumes the newest eligible session when startup has no explicit `--resume`, no `--script`, and no command such as `login`, `prompt`, `goal`, `inspect`, `reconcile`, or `branch`. Candidates come from `state_dir/sessions/` first and legacy root journals second. The configured `workspace` must equal the session header's workspace, and the first 4 MiB of the journal must contain at least one `message` record. The launch directory or an explicit `--workspace DIR` selects the workspace; a `workspace` saved in the default `config.yml` is ignored for this purpose. At most the 20 newest journal files are candidates, ordered by modification time and then identifier. Symlinks, non-owner-only files, invalid headers, unreadable files, and sessions with incomplete tool effects are skipped. No eligible candidate starts a new empty session; startup never fails because one candidate is bad.

The initial `state` snapshot reports `auto_resumed: true` when startup selected a session this way, and `false` otherwise. A client should show `Session auto resumed. Use /new for a fresh session.` A `/resume` command run by the user is explicit and does not set the flag. `new_session` (or `/new`) starts an empty session without deleting the old journal and writes the new journal under `state_dir/sessions/`. Legacy root journals remain resumable but are never moved automatically. `--no-auto-resume` suppresses the behavior for a launch even when trusted configuration sets `"auto_resume": true`. There is no cross-workspace auto-resume.

The server reads JSON-RPC from stdin and writes only protocol frames to stdout. Start with the version-1 initialize request in `docs/protocol.md`.

A prompt response acknowledges acceptance. Turn events report progress and the final outcome. `cancel` requests cancellation; wait for the terminal event. `new_session` and `resume` require an idle agent. Session identifiers cannot contain path separators.

`compact` requests immediate compaction of older interactions. A successful transition removes complete older interactions from active model requests, including their original prompts, answers, and tool content. The current interaction and its tool-call/result groups remain intact. Required constraints and work state are carried in a bounded, untrusted historical summary; protected system constraints remain separate. The server syncs a context checkpoint before it confirms archive state or sends the next generation request. Summary, cancellation, and checkpoint errors do not confirm an archive transition. A resumed session reconstructs the same active context without replaying tools. Compaction does not remove pages from the journal. Storage cleanup can shorten archived tool output, and a rollover at 64 MiB removes old message content. See [state storage](state.md). If there is no older interaction, compaction has nothing to archive. The automatic trigger compares the context the provider measured for the last answered request against the configured limit. A conservative byte estimate stands in only before the route reports usage and for the request after a checkpoint. The agent handles automatic threshold compaction itself: it starts a background summary of older interactions when the trigger fires, continues the current interaction, and commits the compacted older prefix plus the complete current interaction when that interaction finishes.

`compact` captures an immutable copy of the current history and runs the summary as a cancellable background task. The server continues to read commands and publish events while it runs. `state` reports `compacting: true`, `cancel` stops the summary, and a second `compact` is refused until the first finishes. New prompts are accepted and run against the current history. Page reads and other read-only requests are answered too. The server queues up to 64 writes, such as settings, goal, mode, and model changes, and replies with `queued: true`. It applies them in order after compaction and the current interaction finish. This also delays a stricter approval policy. Other commands that change the session fail until compaction ends. When the summary completes, the server waits until no turn is active, appends the messages added since the capture after the compacted prefix, and commits one checkpoint. If another checkpoint, reset, or prompt withdrawal changed the context first, the server discards the summary and keeps billed usage. The `compact` reply arrives only after the summary and checkpoint finish. In a session whose context is the slim projection, `compact` summarizes only the active provider view, writes a new `pi_session` projection, and leaves journal pages unchanged.

`btw` sends a one-shot side turn with no tools. It runs on a detached application that owns its own session, so the side turn starts immediately even while the main turn is running; only one side turn runs at a time. An omitted `session` starts a new side conversation: before the side turn starts, the detached session is seeded with a copy of the caller's current context (messages only, trimmed back to the newest completed answer), so the question is answered from that context rather than from an empty transcript. A provided `session` continues that detached conversation instead. The server reuses the cached side application when it still owns the named session; otherwise it reopens the session from disk. Before reopening, the journal must read successfully and contain a detached exchange or pending question. The server rejects the main session and any session without side history, so this cannot attach to an arbitrary normal session. A continuation does not reseed the main context and includes earlier side questions and answers in the side history, so it continues the same detached context. Every reply is stored as a `btw_message` record in that side session, and all `btw_message` records accumulate in one detached thread page after the copied context. The page state for every exchange points at that same page, so a continuation keeps the same index and total while adding content, and the main session's page totals do not change while both agents write at the same time. It never enters later model context, checkpoints, compaction, or branch targets. Usage is recorded with source `btw` and is excluded from main-context token totals.

A durable `btw_pending` record opens the detached page before the provider call. Its `page_state` event precedes answer deltas. The TUI loads the question immediately and renders text and exposed reasoning as they arrive.

Completed replies remain `btw_message` records. Pending records do not duplicate completed questions in page history. Partial streaming text is held by the client, not appended to the main journal.

`state` includes effective isolation, model, usage, and a bounded transcript preview. During a turn it includes the last completed snapshot and the active turn identifier. Use streaming events for current progress.

Approval policy is persistent and separate from the sandbox. `SetApprovalPolicy` with no `mode` returns the current policy; `off`, `lax`, or `strict` sets it and requires an idle application. The approval gate is attached whenever the policy is not `off`, independently of the legacy `tool_approvals` setting, which does not gate prompts. Under `lax` or `strict` the server emits `tool_approval_requested` when the guard asks, with the choices `deny`, `allow_once`, and `allow_always`; a client replies with `approve_tool` carrying the `session`, request `id`, `digest`, explicit boolean `allow`, and optional boolean `remember`, which defaults to false and is honored only when `allow` is true. The reply is `{"answered":true,"single_use":!remember,"remembered":allow && remember}`. The server consumes a matching reply once, saves a single-use receipt before the durable tool intent and execution, and rejects wrong, duplicate, stale, cancelled, cross-session, or disconnected replies. The default is deny. A reply is bound to the session, request ID, digest, policy revision, and current pending request. An allow-always reply persists one exact owner-only grant for the canonical workspace, tool, and scope: the exact `bash` command, exact `read`/`write`/`edit` path, or exact serialized arguments for other tools. Grants live in `state_dir/approval-grants.json` and auto-allow only a matching guard ask; they never bypass a guard or sandbox denial, PLAN/EXEC, or tool enablement. Forced read-only host inspection always uses `strict` and rejects approval-policy changes. EXEC and backend selection still require trusted launch configuration. See [approval policy](permissions.md) and [approval prompts](approvals.md).

EOF, shutdown, Ctrl+C, and failed output delivery stop owned work. A resumed session with incomplete tool effects refuses automatic replay. Use the [inspection and reconciliation workflow](recovery.md) after inspecting actual effects. Start a new session if effects remain uncertain.

`--script FILE` explicitly selects an offline provider fixture. It is for tests and demonstrations, not normal model access. It never reads API keys.

## Secret redaction

Sensitive environment values and the values in secret files are replaced with `[SECRET REDACTED]` in model request text and displayed command/job results. The filter covers original, Base64, reversed, and character-spaced forms. See [deterministic secret redaction](secrets.md) for discovery rules, fail-closed limits, and exclusions.

Local journals and raw capture files are not rewritten. Protocol identities and authentication headers remain unchanged.
