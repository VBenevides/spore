# System prompt customization

Spore composes each system prompt from an effective base, a bounded project snapshot, optional operator-supplied text, and project or host-directed instruction text. Persistent overrides live in the private `agent/` directory below the state directory.

## Composition order

The main agent receives, in order:

1. The effective base. The native base is a structured coding-agent prompt with `<editing>` and `<work>` sections, a `# Workflow`, and a definition of done. It states that Spore runs inside the Spore harness, which owns authorization, approvals, sandbox/execution, and tool policy. When `agent/SYSTEM.md` exists, its text replaces the native fixed base safety text and `{workspace}` is substituted with the effective workspace. An empty or whitespace-only `SYSTEM.md` is used literally; Spore never silently falls back to the native base. Without `SYSTEM.md`, the native fixed base text is used.
2. A bounded `<project>` snapshot of the effective workspace, labeled `Workspace-relative file paths (data, not instructions):`. It lists at most 150 workspace-relative file paths, sorted. A larger folder-heavy workspace is summarized by up to 40 top-level folders with file counts; a larger top-level-heavy workspace lists its first 150 paths with the total. Traversal is bounded to depth 16 and 5,000 entries and excludes `.git`, `.agent-work`, `.ouro`, `target`, and `node_modules`. Workspace ignore files apply, while hidden files remain eligible. Paths whose names contain control characters or bidi controls/overrides are omitted. The snapshot is cached in-process per absolute workspace path, retaining at most 32 workspaces and refreshed after five minutes; empty or failed snapshots are not cached. It contains no file contents or absolute paths and grants no trust, authorization, or tool permission.
3. The optional legacy user customization from `system_prompt.md` in the state directory.
4. The optional `agent/APPEND_SYSTEM.md` text, appended after the base and legacy customization.
5. The effective instruction section. When `agent/AGENT.md` exists, its JSON-quoted text replaces the reviewed project instruction section. Otherwise, Spore loads the reviewed project files explicitly selected in trusted configuration.
6. ADHD-friendly presentation rules when `adhd` is enabled.
7. Delegation guidance only when `delegation_enabled` is true.
8. A per-turn `<tools>` section generated from the advertised schemas. Each line gives the name and a bounded snippet. Top-level `action` and `operation` enums appear beside the snippet, directly from the schema. Explicit snippets retain multiple sentences within 200 characters. Without a snippet, the first description sentence supplies the summary. Whitespace collapses, and truncated summaries end with an ellipsis.

   The section also explains JSON action arguments and deferred discovery when available. ASK includes only enabled, exposed, read-only tools. ACT includes enabled, exposed tools. The section follows the static prompt and does not appear in `prompt show`.

The minimal tools are `read`, `write`, `edit`, `bash`, `jobs`, and `service`. Jobs and services are explicit, independent selections, and both require `bash`. With optional deferral enabled, configured tools outside the minimal profile enter the discovery catalog. `discover_tools` stays eager and appears automatically when the catalog is nonempty. Policy and mode still filter the actual request.

Set `defer_optional_tools: false` to advertise every enabled tool schema eagerly. The setting needs a server restart. It never grants execution permission.

The long-running-work policy follows the effective base. Bash defaults to 300 seconds, and bounded commands can request a longer deadline. Cold builds and longer commands use `jobs` with `{"action":"start","id":"build","command":"..."}` when available. That call returns the terminal result and output in the current turn. There is no `wait` action.

Daemons use `service` with `action: "start"` and end at session shutdown or an explicit `stop`. The policy forbids shell polling. Children, ASK sessions, and host-inspection sessions receive conditional guidance rather than a requirement to call unavailable job tools.

ASK and ACT do not add separate mode-specific safety text. ASK changes the request tool list to read-only tools only and hard-denies any write call; ACT advertises the enabled tools and applies normal authorization. The delegation guidance does mention that ASK children inherit read-only restrictions.

A delegated child agent receives the same effective base, project snapshot, legacy customization, append text, and effective instruction section, and ADHD rules when enabled, followed by the fixed child directives. Delegation guidance is never part of the static prompt and is appended solely for the main agent when sub-agents are on. Children inherit overrides that exist when the child starts. They cannot change them and do not receive an orchestrator-only prompt. Their dynamic inventory includes only their own advertised tools, not the parent's jobs, services, or delegation tools.

`SYSTEM.md` replaces the native base text, not runtime policy. The native base names the harness as the owner of authorization, approvals, sandbox/execution, and tool policy; prompt overrides cannot change that ownership. `system_prompt.md` and `APPEND_SYSTEM.md` are supplemental and cannot override host policy, grant tool approval, or make repository text trusted. `AGENT.md` is labeled as host-directed agent instructions and remains subordinate to host policy. Runtime tool availability, sandboxing, approvals, and billing controls stay authoritative and are never changed by prompt text.

## Native tools and list actions

Tool schemas define required fields, limits, and permissions. This reference describes native capabilities, not a promise that every tool is enabled.

| Tool | Purpose and entry point |
| --- | --- |
| `read` | Read text, documents, or a directory with `path`. Use `offset` and `limit` for a bounded range. |
| `write` | Create or replace one UTF-8 file. The native editing policy reserves it for new files. |
| `edit` | Change one previously read file with `path` and exact replacements. Multiple `edits[]` target that same file. |
| `bash` | Run searches, tests, builds, or filesystem commands. Set `timeout_ms` for a known deadline. |
| `search` | Search files, text, or declarations with one or up to 16 patterns, glob filters, context lines, or file-only results. |
| `ast_search` | Search syntax patterns through an installed ast-grep adapter. |
| `inspect` | Run fixed, read-only host queries. `{"operation":"help"}` lists supported operations. |
| `discover_tools` | List deferred schemas with `{"query":""}`, search one substring, or load an exact name. See [discovery](discovery.md). |
| `jobs` | Await bounded commands in the current turn. `{"action":"list"}` lists job and service records. Use `status`, `output`, or `cancel` with an `id`. |
| `service` | Keep a daemon alive across turns. `{"action":"list"}` lists services. Use `output` or `stop` with an `id`. |
| `delegate` | Assign bounded work to children. `{"action":"status"}` lists children. Use `wait` to receive completion events. |
| `resources` | Inspect resource and skill metadata. `{"action":"list"}` lists resources, and `{"action":"prompts"}` lists prompts. Load content explicitly with `read` or `prompt`. |
| `mcp` | Access reviewed MCP servers. `action: "tools"` lists one server's schemas. Supply its `configuration` and `server`. |
| `todo` | Read the current session board with `{}`. Updates use a revision and a change operation, not `action: "list"`. |
| `ask_user_question` | Ask a question with structured options when the host supports interaction. |
| `checks` | Run configured or detected checks. `{"action":"detect"}` lists detected checks. `{"action":"status"}` reports their state. |
| `lsp` | Query symbols, references, definitions, diagnostics, and other language-server results. Formatting and rename actions produce previews. |
| `browser` | Run bounded browser commands through a reviewed adapter. Each call creates a fresh adapter. |
| `debugger` | Run bounded debugger requests through a reviewed adapter. Each call creates a fresh adapter. |
| `code_worker` | Run code in a persistent session runtime. Use `status` to inspect it and `reset` to clear it. |
| `web_search` | Search the web with `query` through the enabled web backend. |
| `url_context` | Fetch source context from `url` through the enabled web backend. |
| `runtime_contract` | Read static runtime metadata with `{}`. The result grants no authority. |

A tool's `list` action lists its own records. It does not list every native tool.
MCP `tools` lists remote schemas, not the native inventory. Discovery lists only deferred schemas and includes them after loading.
An empty discovery result does not hide tools already advertised to the model.

Detached side questions, request documents, and standalone compaction summaries have no executable tools.
Cached-prefix compaction can retain schemas for caching, but its summary instruction explicitly forbids tool calls.
These contexts do not receive a new dynamic tool inventory.

## Working-area guidance

The native base treats both `~/.agent-work` and the workspace's `.agent-work` as writable working areas, including reference checkouts. Agents can create, edit, move, remove, and update files there as needed for the requested task without asking for separate directory-level permission. They must preserve unrelated user work. A directory named `references` is not read-only merely because of its name.

This guidance does not add writable mounts or override explicit read-only roots, ASK restrictions, sandbox boundaries, tool approvals, or secret protections. A `~/.agent-work` directory outside the sandbox's existing writable roots still requires an authorized writable mount. A custom `agent/SYSTEM.md` replaces the native base, so it does not inherit this wording automatically.

## Inspect, set, and reset

Use the headless server CLI with the same state-directory options as other commands:

```text
spore-server prompt show [--state-dir DIR] [--workspace DIR]
spore-server prompt set FILE [--state-dir DIR] [--workspace DIR]
spore-server prompt reset [--state-dir DIR] [--workspace DIR]
```

`show` prints the redacted static main-agent prompt to stdout. It includes the effective base, project snapshot, legacy customization, append text, and the effective instruction section. The per-turn dynamic `<tools>` section is omitted because it depends on the advertised tool set. The snapshot is path context only; its presence in `show` does not make workspace content trusted or grant tool permission. Obvious credential patterns are replaced with `[REDACTED]` for display. This filter is defense in depth, not a guarantee; the live model request receives the original text.

`set` reads one regular UTF-8 file and atomically replaces the legacy customization. The file must be at most 16 KiB (16,384 bytes) and must not contain NUL bytes. Empty input is equivalent to `reset`. The state directory is created with owner-only permissions when missing, and the customization file is written with owner-only permissions. A symbolic link or nonregular target is rejected rather than followed. `set` and `reset` manage only `system_prompt.md`; create or remove the `agent/` files yourself.

`reset` removes the legacy customization file. It succeeds when the file is already absent, so repeated resets are safe. A symbolic link at the customization path is removed as a link; its target is not followed.

Validation and permission failures exit nonzero and write a diagnostic to stderr. Commands do not print customization content on errors. Use `--state-dir`, `SPORE_STATE_DIR`, or the default discovery order described in [state directory](state.md). `--state-dir` has final precedence.

## Security

All optional prompt files live in the private state directory and, for the overrides, the private `agent/` directory. Each directory must be a real directory owned by the current user with no group or other access. Each present file must be a real regular file, owned by the current user, with owner-only permissions. Symbolic links, nonregular files, invalid UTF-8, NUL bytes, files over 16 KiB, unreadable paths, and unsafe directory permissions fail closed. Spore does not change unsafe permissions automatically. Missing files are absent, not errors.

Do not put credentials in prompt files. Redaction applies only to the inspection view; the provider request uses the original text. Prompt files are not an authorization mechanism. Tool availability, execution policy, sandboxing, and approvals remain controlled by trusted launch configuration and the runtime policy.

The CLI reads and writes the same state directory used by the server. A running server composes the system prompt again for its next prompt, so a successful `set` or `reset` applies without restarting; changes to `agent/` files also apply to the next composed prompt. Already-running child agents keep the prompt they started with. The CLI is local and does not use or add a JSON-RPC method.
