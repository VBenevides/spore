<div align="center">
  <img src="assets/spore-icon.png" alt="Spore" width="160">
</div>

# Spore

Spore is an AI coding harness for the terminal, built for Linux first. It connects models to coding tools, execution policy, durable sessions, and optional delegated agents.

A full-screen terminal client drives a separate headless server over a versioned JSON-RPC protocol. The server owns credentials, tool execution, policy, sessions, and state. The terminal client never runs tools or reads credentials.

## At a glance

| Area | Default |
|---|---|
| Architecture | `spore-tui` client plus a headless `spore-server` child process over JSON-RPC stdio |
| Policy | **EXEC** by default; `--plan` restricts mutations and shell execution. The persistent approval policy defaults to `lax`, which prompts for dangerous writes. `--approval-policy off|lax|strict` selects it for one session. `--permission-mode` is legacy and maps onto it. |
| Default tools | Ten tools; optional tool schemas are deferred until discovery. See [tools and deferred schemas](#tools-and-deferred-schemas). |
| Sandbox backends | **Bubblewrap** by default; explicit `none`; optional Linux `docker` and `podman` containers |
| State directory | `~/.spore`, with `SPORE_STATE_DIR` and legacy XDG discovery |
| Model selection | **None** until `/login` connects a provider and `/model` selects a primary route |
| Delegation | **Off** by default; `--delegate` or `delegation_enabled` enables it, and children use the selected backend |
| ADHD-friendly output | **Off** by default |

## Install

### Prebuilt Linux x86-64 release

Install the latest release with one command. The script downloads the archive and its checksum, verifies the checksum before extraction, and runs the bundled installer:

```bash
curl -fsSL https://raw.githubusercontent.com/VBenevides/spore/main/scripts/get_spore.sh | bash
```

Set `SPORE_VERSION` to the release version you want to install. The script stops if the checksum is missing or does not match. It does not authenticate the publisher. To inspect it first, download `scripts/get_spore.sh`, read it, then run it with `bash`.

To install manually, download the release archive and its matching `.tar.gz.sha256` file when available. Keep both files in the same directory.

```bash
# Replace X.Y.Z with the version of the downloaded release.
version=X.Y.Z
tar -xzf "spore-v${version}-linux-x86_64.tar.gz"
cd "spore-v${version}-linux-x86_64"
./install.sh
spore
```

The installer copies static binaries without compiling. Default skills and their references are embedded in the binaries, not copied into `~/.spore/skills`. It verifies the archive when the matching checksum exists and stops on a mismatch. Without a checksum, it installs with a warning. Keep the archive until installation finishes.

Linux x86-64, Bash, and standard GNU command-line tools are required. Prebuilt releases need no compiler. Bubblewrap and unprivileged user namespaces are required for the default backend. Static linking does not bundle external tools.

See [release packaging and installation](docs/releases.md) for checksum limits, upgrades, and release generation.

### Build from source

Source builds require Linux, GNU Make, and the `go` toolchain at version 1.27 or newer, as declared in [`go.mod`](go.mod). No C compiler is required.

Build the static binaries in `build/go/`:

```bash
make build
```

[`VERSION`](VERSION) is the source of truth for the release version. Edit only that file to set the version. The build embeds it in the binaries.

Install the release binaries and create the state layout:

```bash
make install
```

`make install` installs `spore-tui` and `spore-server` under `~/.spore/bin` and links `~/.local/bin/spore` to the TUI. It creates `~/.spore` with `sessions/`, `agent/`, `skills/`, `auth/`, and `requests/`. Default skills and their references load from the binaries. The `skills/` directory is reserved for user-installed skills and local overrides. Existing local skill files remain unchanged, except for the optional Ouro update described below.

Every build is static and does not depend on the host glibc. An upgrade replaces both binaries and keeps the state directory.

Ouro is external, not part of Spore's embedded skill bundle. By default, `make install` creates or updates the `ouro-quality` skill with `ouro skill` when `ouro` is on `PATH`. If Ouro is unavailable, installation continues without updating that skill. To disable this step, use:

```bash
make install include-ouro=0
```

GNU Make accepts variable assignments, not a `--include-ouro` option. The `include-ouro` value must be `0` or `1`.

To update only the Ouro-owned skill, use `make install-ouro-skill`. This target requires `ouro` on `PATH`. A failed or empty skill export leaves the existing skill unchanged.

Ensure `~/.local/bin` is on `PATH`, then run `spore`.

### Optional executables

Settings → Extensions lists Typst, Ouro, and Browser with `Name | Description | Default | Installed | Enabled` columns. Typst and Ouro default to enabled. Browser is a large download and defaults to off. It adds the `browser_use` tool. See [the install steps](docs/browser.md#install). Select a row with the arrow keys, press `i` to install, or press `t` to toggle Enabled. Installed is a read-only indicator.

`make install` does not bundle or install these executables. At normal server startup, Spore installs missing enabled extensions in the background under `~/.local/bin`. It detects existing executables without running them and never replaces an existing installation. Download or build failures appear as notices and do not block startup. Use `i` to retry.

Typst uses a pinned official release with SHA-256 verification on Linux x86_64 and ARM64. Ouro uses the install command from the [VBenevides/Ouro](https://github.com/VBenevides/Ouro) README, pinned to the `v0.2.0` commit. The script downloads the release binary and verifies its SHA-256, and it requires `curl`. The release binary supports Linux x86-64 only. On other architectures, Spore falls back to the pinned source build. That build requires Git and the `go` toolchain at version 1.23 or newer. Spore does not install these prerequisites.

Enabled controls automatic provisioning, not shell permissions. Disabling an extension does not remove its executable or block an existing system command. PLAN, read-only, scripted, and web-network-disabled sessions do not install extensions. Installation does not enable network access or grant tool permissions. A new server process detects newly installed executables for Bubblewrap. Docker and Podman still require tools in their images. Extension installation does not create the Ouro skill.

At startup, the server also compares an existing `ouro-quality` skill with `ouro skill`. It replaces a different file and keeps the old text in `SKILL.md.bak`. Set `SPORE_OURO_SKILL_SYNC=off` to stop this check. See [the Ouro quality skill](docs/resources.md#ouro-quality-skill).

## Quick start

1. Run `spore` in the project directory you want the agent to work on.
2. Enter `/login` and choose **Subscription** or **API Keys**, then select a provider.
3. Enter `/model` and select the primary provider/model route.
4. Type a prompt and press Enter.

A fresh state has no provider and no model. A prompt sent before selection fails with:

```text
No model is selected. Connect a provider with /login, then select a model with /model.
```

`/model` saves the route and thinking level in the current session, not global defaults. Configure new-session routes in `/settings` → Model → Default Models. In the model picker, Ctrl+F updates Secondary and Ctrl+Shift+F clears it.

## What it does

### Agent loop

Each submitted prompt opens one durable page. The engine runs a model/tool loop with no fixed step-count cap: a turn ends when the model returns no tool calls, the turn is cancelled, policy or an error stops it, or a provider context limit remains after one compaction retry. Tool calls execute through the selected backend, and durable records are written before and after effects.

Plain Enter sends a prompt. During an active turn, Enter steers the turn by default, and Alt+Enter always steers. Use `/send-steer always` or `/send-queue always` to change the session mode. After prompt text, use `//send-steer` or `//send-queue` for a one-shot directive. Bare send-mode commands show usage. Text-only answers that hit the provider output limit are continued at most twice per turn.

Older successful tool output is pruned from the model view. Compaction triggers before estimated context pressure reaches the configured limit and archives complete older interactions behind a durable checkpoint, while the original pages remain readable. A provider context-limit rejection forces one compaction and a persisted `Continue the interrupted work` retry; a second rejection is terminal. `/compact` runs compaction immediately. Resume reconstructs context without replaying tools.

### Shared tool interface

`spore-regular` accepts the four core `spore-slim` tools and keeps its extended
capabilities. Both use `edits[].oldText` / `newText` and shell `timeout` in seconds.
Regular additionally supports multi-file edits, millisecond timeouts, native
search, managed jobs/services, discovery, and optional delegation. Legacy
snake_case edit calls remain accepted. See the [shared tool interface](docs/tool-interface.md)
and [backend composition](docs/native-backends.md).

### Models and accounts

Default Models supplies seven ordered provider/model routes for new sessions. Resume restores the session route and thinking level. Manual model pins prevent automatic model changes. Unpinned sessions can advance through available default routes after quota exhaustion and return to Primary when quota recovers. Context-limit rejections, cancellation, validation errors, and tool failures do not trigger quota fallback. See [default model routes](docs/model-fallback.md).

One provider route can hold up to eight accounts. Account rotation stays inside the same provider and credential type and is attempted only after a typed quota rejection: HTTP 429 or 529, or a bounded body carrying `insufficient_quota`, `quota_exceeded`, `usage_limit_reached`, or `billing_hard_limit`. Rotation happens only before a response stream, so no assistant text or tool effect is replayed. After the provider's accounts are exhausted, an unpinned session can try later configured routes. If all routes reject, the turn fails normally.

Credentials live in `~/.spore/auth/auth.json` with owner-only permissions. Subscription and API-key credentials remain separate. A subscription failure never switches automatically to API-key billing.

### Execution

Bubblewrap is the default backend. It runs each operation in fresh Linux namespaces with the selected workspace writable at `/workspace`, explicit reference roots read-only, a private home and temporary directory, and only mounted system tools available. With `sandbox_read_only_home: true`, the real `$HOME` is additionally mounted read-only at its own host path, for example `/home/user`, so other repositories can be inspected. The workspace remains the only writable project path, and Spore state plus known credentials are masked. Shell networking is on by default for Bubblewrap and can be disabled with `sandbox_network: false`; it never changes the filesystem view.

Known secret paths are masked before each command. A secret that appears while a command runs, or a copy under another name, can be read. Keep secrets outside all mounted roots.

`--backend none` explicitly selects unsandboxed host-user execution. It offers no OS isolation. Delegation is off by default. With `--delegate`, children also run with host-user privileges and no OS isolation. Children share the parent workspace and edit it directly by default. Set `isolated: true` on `delegate` spawn for a private copy requiring review and apply. Private workspace copies are not a security sandbox. Docker and Podman are optional container backends that require an explicit local image; Spore never pulls an image. Docker is tested on this host. Podman is implemented but unverified because Podman is not installed here. A backend failure never silently falls back to a weaker one.

### Browser and desktop control

`browser_use` is a headless browser from an optional extension. `computer_use` controls a Sway or GNOME desktop outside the sandbox. Both are off by default. See [browser and desktop control](docs/browser.md).

### Sessions and context

New sessions are durable journals under `~/.spore/sessions/`. Each durable prompt becomes a page with its replies and tool activity; pages support navigation, favorites, archival, rewinding, and branching. Images are stored next to the session journal and referenced rather than embedded. Up to eight PNG, JPEG, or WebP images can be attached to one prompt.

Interactive launches enable auto-resume by default. The server's own default is off. When enabled, auto-resume selects the newest message-bearing session for the effective workspace, skipping empty sessions, other workspaces, non-private files, invalid journals, and sessions with uncertain tool effects.

Compaction preserves the current interaction while removing older prompts, answers, and tool content from active model requests. Archived pages remain readable through the TUI, subject to storage retention and archived-output pruning. Slim sessions keep only the newest full projection snapshot; older snapshot payloads are compacted to metadata. Before a record would cross the 64 MiB journal limit, old records roll over automatically inside the same session so new messages are kept. A rollover permanently removes old message content. Startup runs asynchronous cleanup. The defaults delete closed sessions untouched for seven days and cap archived tool output at 32 KB. Favorites do not exempt sessions. `/storage` opens the controls, and `/storage clean` runs cleanup immediately. Set either bound to `0` to disable it. See [state storage](docs/state.md).

A resumed or switched session loads only the records that the model can still see. The server holds the older records of a journal of 1 MiB or more as small stubs and reads the original text from disk when a page, a branch, or a favorite needs it. The server asks the runtime to release free heap pages after startup and a session switch. Run `/stats` to see process resident sizes and parsed records by kind. See [memory use](docs/memory.md).

### Command results and choices

Short TUI command results appear as notices above the composer. Longer or multiline results use blue output blocks, with `$ /command arguments` on the first line when the invocation is known. A space after a command with finite arguments opens its choices, including template names after `/goal select `. Tab or Enter inserts a choice without executing it. See [TUI commands and results](docs/tui.md#commands).

### Goals

A goal is one objective that Spore continues over several turns until the agent reports completion or a blocker, or a budget stops it. Select a built-in template with `/goal select NAME`, or write one with `/goal set OBJECTIVE`.

| Template | Work |
|---|---|
| `solve` | Complete the active TODO file. |
| `quality` | Pass the Ouro `complete` stage. |
| `security-analysis`, `performance-analysis`, `architecture-analysis` | Audit one area, report it, and write a TODO file without product code changes. |
| `full-analysis` | Audit all areas, write a TODO file, and apply safe optimizations. |
| `document` | Update the changelog, `docs/`, `README.md`, and other Markdown files. |

See [goals](docs/goals.md) for budgets, completion markers, and custom templates.

### Detached work

`/btw` and `/request` are explicit first-token commands. The command name must be the first non-whitespace token of the message, and everything after it is consumed literally as the question or request text, including other slash tokens and newlines. A closing `/btw` token instead sends the text before it, so `what changed /btw` asks `what changed`.

`/btw QUESTION` runs one detached side turn with the current main context and no tools. It runs on its own detached agent with its own session, seeded with a copy of the context you asked from, so it is answered while a turn is running instead of waiting for it to end, and consecutive side questions run one after another. The answer appears on its own detached page in that side session, one page after the copied context, so the two agents write their own pages at the same time while the primary page keeps its own history and page totals; once the side answer is saved, the reader follows it onto the detached page, and Alt+Left returns to the page it was asked from. A normal prompt typed while reading a detached page continues that side context on the same growing page under the same `Detached [n]`; detached threads are restored after restart, and detached pages do not accept attachments. It is never added to later model context, checkpoints, or branch targets.

`/request TEXT` runs one detached model call over the last 20 messages, capped at 24 KiB of message text, and saves one owner-only Markdown document to:

```text
<state_dir>/requests/YYYY-MM-DD-HHh-MMm_[FEAT|BUG]_NAME.md
```

The kind is detected from the request wording, collisions gain `-2`, `-3`, and so on, and every document starts with a visible `> Spore version: <version>` header. Request documents never enter conversation history, pages, checkpoints, or later model context.

### TUI

The terminal client provides a full-screen conversation view, colored prompt/tool/error/skill sections, live working status, and a width-aware footer. The footer shows the workspace and branch, the primary or fallback route, context and usage details, and EXEC/PLAN plus delegation status.

`/settings` opens a modal over the conversation with General, Auth & Models, AI Capabilities, Sandbox, API Proxy, Extensions, and Experimental tabs. Model, session, account, and login pickers support search and keyboard navigation. The client supports mouse-wheel scrolling, drag-to-select text with clipboard copy, Ctrl+V image attachment (falling back to clipboard text when no image is present), and Ctrl+O/Ctrl+X authorization URL controls during login. Kitty-compatible terminals receive native greeting and attachment previews. Other terminals use half-block or ASCII fallbacks.

## Slash commands

| Group | Commands | What they do |
|---|---|---|
| Session | `/new`, `/resume`, `/session`, `/status`, `/branch`, `/rewind`, `/tree`, `/compact`, `/stats` | Start or resume sessions, show status, fork at a current or earlier page, browse the session tree, compact now, or show the memory of this instance. |
| Model and auth | `/model`, `/models`, `/keys`, `/login`, `/accounts`, `/usage` | Select the primary/secondary model, log in, manage accounts, and inspect quota and reset status. |
| Workflow | `/settings`, `/storage`, `/api-proxy`, `/goal`, `/mode`, `/delegate`, `/adhd`, `/send-queue`, `/send-steer`, `/jobs`, `/services`, `/agents` | Open settings, switch PLAN/EXEC, toggle delegation or ADHD output, choose the send mode, or inspect background jobs and delegated agents. |
| Sandbox | `/sandbox` | Show or set the sandbox backend of this session. `none`, `bubblewrap`, `docker`, and `podman` are accepted, and `default` restores the configured backend. |
| Context and files | `/attach`, `/fs`, `/clear` | Attach an image, insert a workspace path, or clear the composer without sending. |
| Detached | `/btw QUESTION`, `/request TEXT` | Ask a side question or generate a feature/bug request document without adding it to later context. |
| Help | `/help`, `/hotkeys` | Show the full command table or the active keyboard shortcuts. |

`/btw` must be the first token or the closing token of the message; either way the rest of the message is literal question text. `/request` must be the first token and cannot be combined with a leading prompt. `/help` is the authoritative full command table.

## Configuration

General settings live in `~/.spore/config.yml`. Interface-only preferences live in `~/.spore/settings.json`. An explicit `--config FILE` supplants the state config for launch, and explicit command-line flags override both. A workspace value saved in `config.yml` is ignored on launch; use the launch directory or `--workspace DIR`, which also determines the auto-resume workspace. Git Name and Email overrides in `config.yml` apply to agent shell commands after a restart. Unset values inherit repository-local Git config before global config. Spore does not edit Git config files.

### Explicit launch

This command starts a new, unsandboxed EXEC session with a fixed provider/model and the seven minimal tools:

```bash
spore --no-auto-resume \
  --provider opencode-go --model deepseek-v4.1-flash \
  --tools-profile minimal --no-delegate --exec --no-adhd \
  --backend none
```

- `--no-auto-resume` starts a new session instead of resuming the newest one.
- `--provider opencode-go --model deepseek-v4.1-flash` pins the primary route.
- `--tools-profile minimal` forces exactly `read`, `search`, `write`, `edit`, `bash`, `jobs`, and `service`. Use `default` for the settings-UI ten-tool set.
- `--no-delegate` turns delegation off. Delegation is off by default. `--backend none --delegate` explicitly enables unsandboxed children.
- `--exec` selects EXEC mode.
- `--sandbox-ssh-agent` forwards the current SSH agent into Bubblewrap without exposing private keys. It is off by default. Settings → Sandbox can toggle it with an automatic restart. See [SSH agent access](docs/shell-environment.md#optional-sandbox-ssh-agent) for security and host-key requirements.
- `--no-adhd` disables ADHD-friendly output rules.

For host execution (`--backend none`), `--shell-env KEY=VALUE` (repeatable) and `--shell-home PATH` configure an explicit allowlisted shell environment and a stable HOME/TMPDIR. Only build and toolchain keys are accepted; `--shell-env` never takes credentials. Host commands also inherit the launching shell's environment, except credentials and Spore variables; `--clean-env` turns that off. By default, host commands preserve the launching shell's HOME and TMPDIR; `--shell-home` overrides both. With `--clean-env`, the default home is `<state_dir>/shell`. Sandbox backends ignore these host values and keep a private home. See [docs/shell-environment.md](docs/shell-environment.md).

Use `--thinking-level none|minimal|low|medium|high|xhigh|max` to set an explicit reasoning effort on a model that advertises reasoning support. Supported levels come from provider metadata; unsupported levels are rejected with the supported list instead of being silently clamped. Saved, default, and restored preferences are different: Spore resolves them to the model's highest supported level instead of blocking startup, and a model with no reasoning plan clears the preference. Omit it to leave the preference unset; `none` is explicit off, not an absent preference. In this example, `opencode-go/deepseek-v4.1-flash` accepts `low`, `medium`, `high`, and `max`. The published discovery list omits `medium`, but an authenticated smoke confirmed the endpoint accepts it, so Spore carries a reviewed override.

### Profiles

| Profile | Resolved settings |
|---|---|
| `default` | Preserve the resolved mode, tools, delegation, and network settings. |
| `minimal` | PLAN with `read` and `search` only; delegation and network are off. |
| `review` | EXEC with `read`, `write`, `edit`, `bash`, and `search`; calls follow the persistent approval policy, so `lax` and `strict` show an approval prompt when the guard flags a call; delegation and network are off. |
| `benchmark` | EXEC with `read` and `search` only; delegation and network are off. |
| `yolo` | EXEC with delegation on; the approval policy is unchanged; intended only for disposable workspaces. |

A profile never changes the sandbox backend or the persistent approval policy. Explicit flags win over it, and profiles do not select or rewrite model roles.

### Approval policy

The execution sandbox is the only hard security boundary. Approval policy is a
separate usability layer that decides when an enabled tool call needs an
approval prompt before it runs inside that sandbox. Approval prompts offer allow
once, allow always for the exact command or path, or deny; always grants persist
owner-only in `state_dir/approval-grants.json` and never bypass the sandbox. The
persistent mode is stored as `approval-policy.json` in the private state
directory.

| Mode | Behavior |
|---|---|
| `off` | No approval decisions. Enabled tools run without prompts inside the sandbox. The hard path denial still applies, and a read outside the workspace and home is refused. |
| `lax` | Safe reads and writes run automatically; dangerous writes ask. These include opaque interpreter or script commands, protected paths, writes outside the workspace, destructive deletes, and forced git rewrites. |
| `strict` | `lax` plus asks for dangerous reads such as protected or secret paths, outside roots, and unknown or recursive read scopes. |

The default is `lax`. A missing state file loads `lax`; invalid or unsafe state
fails closed to `strict`. Forced read-only host inspection always uses `strict`,
and the mode cannot be lowered while that posture is active. PLAN/EXEC is a
tool-capability mode only: PLAN permits read-only tools, plus `write` and `edit`
under `.agent-work/`, while EXEC permits the enabled tools. Neither changes the
sandbox or the approval policy.

`--approval-policy off|lax|strict` selects the approval policy for one session
and leaves the state file unchanged. `--permission-mode
strict|guarded|permissive|yolo` remains accepted for compatibility and maps
onto that policy: `strict` selects `strict`, `guarded` selects `lax`, and
`permissive` and `yolo` select `off`. The legacy preset no longer changes
PLAN/EXEC and adds no guard layer. Without either flag the persistent policy
applies. A read-only host inspection launch always uses `strict`. Clients read
or change the persistent policy with the `SetApprovalPolicy` protocol command:
no mode returns the current value, and `off`, `lax`, or `strict` sets it. The
`permissions` block
still supplies guard inputs such as outside-workspace actions, protected paths,
and `bash_deny` rules; `bash_default` and `bash_allow` are legacy and do not
create prompts. See [docs/permissions.md](docs/permissions.md) and
[docs/approvals.md](docs/approvals.md) for runtime behavior and current
limitations.

### Tools and deferred schemas

The factory configuration enables the ten-tool **Default** set: `read`, `search`, `write`, `edit`, `bash`, `jobs`, `service`, `discover_resources`, `web_search`, and `ask_user_question`. The settings UI labels that set **Default**, and the seven-tool set `read`, `search`, `write`, `edit`, `bash`, `jobs`, `service` as **Minimal**. Any other set is **Custom**. Use `jobs start` for long-running work. It waits in the turn and returns the result. Use `service start` for a daemon that must outlive the turn. Do not poll with sleeps.

Optional schemas are deferred by default. Only the minimal tools and `discover_resources` are advertised initially, even when `search` or another optional tool is enabled; discovery loads the remaining schemas for the session. Turning `defer_optional_tools` off advertises every enabled schema eagerly once the server restarts. Neither choice grants execution permission.

### Prompt overrides and skills

The native base is a short coding-agent prompt. It names the workspace and states that the host owns authorization, approvals, sandboxing, and tool policy. EXEC profiles with `edit`, `write`, or `bash` also get implementation guidance. Prompt text never changes runtime policy. See [prompt composition](docs/prompt.md).

Optional prompt overrides live in the private `~/.spore/agent/` directory:

- `SYSTEM.md` replaces the structured native base prompt text and substitutes `{workspace}`. It does not change runtime policy.
- `APPEND_SYSTEM.md` appends after the effective base and legacy customization.
- `AGENT.md` replaces the reviewed project instruction section with host-directed agent instructions.

All three must be owner-only regular UTF-8 files, contain no NUL bytes, and be at most 16 KiB. Symlinks, unsafe permissions, and invalid files fail prompt composition instead of being ignored. Delegated children inherit the effective overrides when they start.

Global skills live in `~/.spore/skills/`, with `SKILL.md` or `<child>/SKILL.md` discovered one level deep. Workspace skills in `<workspace>/skills/` are also discovered. Native global and workspace skills are re-verified from canonical files and do not require a project-trust record. A duplicate skill name across roots fails the catalog closed. Use `/skill:NAME` in a prompt to load a skill explicitly.

## Authentication

Spore supports nine provider routes:

| Route | Credential path | Billing |
|---|---|---|
| `openai` | `OPENAI_API_KEY` or a stored API key | API billing |
| `openai-compatible` | Optional `OPENAI_COMPATIBLE_API_KEY` or stored key | Endpoint dependent |
| `anthropic` | `ANTHROPIC_API_KEY` or a stored API key | API billing |
| `codex` | ChatGPT subscription OAuth | Subscription |
| `claude` | Claude subscription OAuth | Subscription |
| `commandcode` | `COMMAND_CODE_API_KEY` or a stored key | API billing |
| `commandcode-sub` | `COMMAND_CODE_SUB_API_KEY` or a stored key | Subscription |
| `opencode` | `OPENCODE_API_KEY` or a stored API key | API billing |
| `opencode-go` | Device-code OAuth or `OPENCODE_GO_API_KEY` / stored key | Subscription or API key |

In the TUI, choose **OpenAI-compatible Endpoint** from `/login`. Enter the API base URL, then enter an API key or press Enter to omit it. For example, `http://127.0.0.1:8000/v1` uses `/v1/models` for discovery and `/v1/chat/completions` for chat. An endpoint without a path also uses `/v1`. HTTPS is required except on loopback. The endpoint must return at least one model. The first model is selected. Use `/model` to choose another. Discovery requests are not cached across endpoints.

In the TUI, `/login` starts the provider login flow. From the headless server, use `spore-server login PROVIDER`. In the TUI, Codex login starts a localhost callback and keeps manual paste as a fallback. Claude uses its hosted callback and requires pasting the returned `code#state`. Command Code is listed under Subscription and API Keys. Both open its Studio page, then read a Provider API key that you paste. The standalone server login command uses manual completion, except `login opencode-go`, which uses device-code OAuth by default and displays a verification URL and user code, and `login commandcode`, which reads the subscription key from standard input.

API keys are read from standard input, never command arguments:

```bash
spore-server key openai
spore-server key opencode-go
```

The `key` command stores API-key credentials directly, while `/login` handles both subscription and API-key routes. Credentials are separate per route. Environment keys take precedence, except for the explicit OpenAI-compatible login choice. Subscription failures never trigger API-key billing. Do not paste authorization codes or keys into the agent conversation.

## State layout

```text
~/.spore/
├── config.yml                 # seeded general configuration
├── settings.json              # interface-only saved preferences
├── system_prompt.md           # optional legacy prompt customization
├── sessions/
│   └── <session>/
│       └── images/            # session image attachments
├── shell/                     # stable HOME/TMPDIR for backend none
├── agent/
│   ├── SYSTEM.md              # optional override
│   ├── APPEND_SYSTEM.md       # optional append
│   └── AGENT.md               # optional instruction override
├── skills/                    # global native skills
├── auth/
│   └── auth.json              # owner-only account and credential store
├── requests/                  # generated /request documents
├── jobs/                      # managed job records
├── delegation/                # child-agent records and evidence
├── goals/                     # one goal record for each session
├── goal_templates.json        # custom goal templates
└── model-catalog.json         # models added after the build
```

The state directory is created with owner-only permissions and must remain outside the workspace and every read-only root. Existing group- or other-accessible state directories are rejected rather than silently changed. Legacy journals remain readable in place. A legacy `<state_dir>/auth.json` is copied into `auth/auth.json` on first credential read, leaving the legacy file untouched; when both exist, the canonical `auth/auth.json` wins.

## Remote and plain modes

Use a local server binary explicitly with `--server PATH`. For a remote server:

```bash
spore-tui --ssh dev@example \
  --remote-server /home/dev/.spore/bin/spore-server \
  --workspace /srv/project
```

The remote path must be absolute. SSH mode uses strict host-key checking, batch authentication, no PTY, and no agent, X11, or port forwarding. The remote server owns policy, execution, credentials, and state. `--server` cannot be combined with `--ssh` and `--remote-server`.

`--plain` reads one prompt from standard input and prints the final text once without initializing the terminal. Non-terminal standard input selects this mode automatically.

```bash
printf 'Inspect this project and report its test command.\n' \
  | spore --plain --provider codex
```

## Benchmarks

`benchmarks/` compares Spore with other installed coding harnesses without installing or configuring them:

```bash
python3 benchmarks/run.py --list
python3 benchmarks/run.py --startup --idle
python3 benchmarks/run.py --all --model provider/model
```

It measures CLI startup with `--help` or `--version`, idle process-tree RSS on Linux, and hidden-verifier coding tasks with wall time, token usage, and accuracy. `--model` is required for coding tasks and can make billable provider requests. Missing harnesses are skipped. Startup timing is not the TUI's interactive time-to-interactive, and the OpenCode adapter covers startup and idle only. The directory also contains TUI startup and idle scripts that launch the release binaries in a pseudo-terminal.

A separate offline contract suite checks harness behavior with fixed test tasks and no provider access:

```bash
python3 -B scripts/coding_benchmark.py --output .agent-work/benchmarks/run.json
```

See [benchmarks/README.md](benchmarks/README.md) and [docs/benchmarks.md](docs/benchmarks.md).

## Development

Run the primary checks:

```bash
gofmt -l cmd internal extensions version.go
make test-go
make build
```

On Linux with the required tools installed, run the acceptance and PTY checks:

```bash
python3 tests/acceptance.py --backend none
python3 tests/acceptance.py --backend bubblewrap
python3 tests/tui_commands.py --backend none
python3 tests/tui_commands.py --backend bubblewrap
python3 tests/oauth_callbacks.py --backend none
python3 tests/settings_workflow.py --backend none
python3 tests/page_workflow.py --backend none
```

The full offline matrix is available with:

```bash
python3 -B tests/verification.py
```

Use Ouro for the complete quality gate:

```bash
ouro quality --root "$PWD" --stage complete --json
```

Read the structured status and per-gate results before claiming a pass. An unavailable or skipped gate is not a pass. See the [verification record](docs/verification.md) for scoped results and remaining gaps.

The Sonar project gate enforces **0 new bugs** and **0 new vulnerabilities**. Code-smell, coverage, and duplication conditions are not part of that gate. `make coverage-python` publishes Python line coverage with a 70 percent baseline. Coverage for the harness implementation is not fed to Sonar.

## Documentation

Start with the [documentation index](docs/README.md) for harness setup, architecture, tools, operations, and evidence.

| Topic | Document |
|---|---|
| Release packaging and installation | [docs/releases.md](docs/releases.md) |
| Terminal client and input | [docs/tui.md](docs/tui.md) |
| Headless server and commands | [docs/server.md](docs/server.md) |
| Authentication and accounts | [docs/authentication.md](docs/authentication.md) |
| Execution backends | [docs/execution.md](docs/execution.md) |
| Composable agent backends | [docs/native-backends.md](docs/native-backends.md) |
| Shell environment | [docs/shell-environment.md](docs/shell-environment.md) |
| Deterministic secret redaction | [docs/secrets.md](docs/secrets.md) |
| Approval policy and guard | [docs/permissions.md](docs/permissions.md) |
| Default model routes and session selection | [docs/model-fallback.md](docs/model-fallback.md) |
| API proxy | [docs/api-proxy.md](docs/api-proxy.md) |
| Reasoning effort | [docs/reasoning.md](docs/reasoning.md) |
| State directory | [docs/state.md](docs/state.md) |
| Memory use and `/stats` | [docs/memory.md](docs/memory.md) |
| Prompt overrides | [docs/prompt.md](docs/prompt.md) |
| Skills and resources | [docs/resources.md](docs/resources.md) |
| Delegation | [docs/delegation.md](docs/delegation.md) |
| Model roles, prewalk, advisor | [docs/roles.md](docs/roles.md) |
| Goals | [docs/goals.md](docs/goals.md) |
| Model discovery and the model catalog | [docs/model-discovery.md](docs/model-discovery.md) |
| Shared tool interface | [docs/tool-interface.md](docs/tool-interface.md) |
| Protocol | [docs/protocol.md](docs/protocol.md) |
| Context and compaction | [docs/context.md](docs/context.md) |
| Continuation of cut answers | [docs/continuation.md](docs/continuation.md) |
| Project instructions | [docs/instructions.md](docs/instructions.md) |
| Verified edits | [docs/verified-edits.md](docs/verified-edits.md) |
| Output reduction | [docs/output-reduction.md](docs/output-reduction.md) |
| PLAN inspections | [docs/ask-inspections.md](docs/ask-inspections.md) |
| Document reading and images | [docs/document-read.md](docs/document-read.md), [docs/multimodal.md](docs/multimodal.md) |
| Web tools and browser | [docs/web.md](docs/web.md), [docs/browser.md](docs/browser.md) |
| Code workers and debugger | [docs/code-workers.md](docs/code-workers.md), [docs/debugger.md](docs/debugger.md) |
| Tasks and questions | [docs/tasks.md](docs/tasks.md), [docs/questions.md](docs/questions.md) |
| Modules and discovery | [docs/modules.md](docs/modules.md), [docs/discovery.md](docs/discovery.md) |
| Remote use and subagent workspaces | [docs/remote.md](docs/remote.md), [docs/subagents.md](docs/subagents.md) |
| Performance | [docs/performance.md](docs/performance.md) |
| OpenCode providers | [docs/opencode.md](docs/opencode.md) |
| Inspection and reconciliation | [docs/recovery.md](docs/recovery.md) |
| Branching | [docs/branching.md](docs/branching.md) |
| Containers | [docs/containers.md](docs/containers.md) |
| MCP transports | [docs/mcp.md](docs/mcp.md) |
| Benchmarks | [docs/benchmarks.md](docs/benchmarks.md) |
| Verification evidence | [docs/verification.md](docs/verification.md) |
| Architecture | [docs/architecture.md](docs/architecture.md) |
| Approval requests and grants | [docs/approvals.md](docs/approvals.md) |
| Resource limits and CPU map | [docs/quotas.md](docs/quotas.md) |

## Limits and security

- Linux is the first supported platform. Native Windows and macOS sandbox backends are not provided.
- Bubblewrap shares the host kernel and is not a virtual machine. It enforces no disk quota, and CPU and memory bounds come only from the sandbox settings below. Container backends keep their own per-container limits.
- **CPU map** and **CPU count** limit the CPUs of the server and every process it starts. The limit is strict in a systemd user scope. Otherwise it is an affinity mask that a child process can widen. Docker and Podman containers ignore it.
- **Maximum memory (MiB)** applies to each shell command. The memory bound is a cgroup v2 `memory.max` with swap off. A host without a writable delegated cgroup refuses the command instead of ignoring the limit. A memory value of zero removes this bound. A CPU count of zero keeps every allowed CPU. See [docs/quotas.md](docs/quotas.md).
- Secret masking is not continuous filename filtering. Bubblewrap scans for secret files again before each command. A file that appears while a command runs, or a copy under another name, can remain readable.
- `--backend none` provides no filesystem or network isolation against the host user. Use it only when host execution is intended.
- Docker is tested against a local daemon. Podman is implemented but unverified because Podman is not installed on this host.
- Live subscription login, authenticated SSH sessions, real Kitty/tmux/SSH visuals, and live public MCP HTTP endpoints remain unverified. Automated tests use fixtures and PTY byte checks.
- MCP HTTP is opt-in and bounded; MCP stdio, debugger, and code-worker behavior have their own enablement, reviewed-command, and sandbox requirements. `browser_use` needs the Browser extension.

## Components

- `cmd/spore-tui` and `internal/tui`: the terminal client.
- `cmd/spore-server` and `internal/server`: the headless JSON-RPC server, maintenance CLI, and sandbox worker.
- `cmd/spore-worker`: a standalone sandbox worker.
- `internal/protocol`: client commands, server events, and shared protocol types.
- `internal/models`: provider adapters, authentication, model discovery, and usage.
- `internal/agent`: agent loop, context, journal records, and tool contracts.
- `internal/policy`: authorization, shell guard, and path rules.
- `internal/sandbox`: execution backends and confined file and search operations.
- `internal/tools`: built-in file, search, and shell tools.
- `internal/documents`: document parsing.
- `internal/harness`: application composition, configuration, sessions, delegation, and optional tools.

The legacy implementation is not part of this tree. Tests retain captured reference fixtures and pinned asset checks.
