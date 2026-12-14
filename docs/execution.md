# Execution environments

The engine uses a backend-neutral execution interface. Implemented backends are `bubblewrap`, explicit `none`, and optional Linux `docker` and `podman` container adapters; none is a required installation. Select a container backend with `--backend docker` or `--backend podman` plus `--container-image LOCAL_IMAGE`. See [containers](containers.md) for setup, isolation, resource limits, and cleanup semantics. The settings UI offers only `bubblewrap` and `none`; `docker` and `podman` remain valid explicit configuration-file and launch values but are not offered there yet.

Docker is exercised against a real local daemon. Podman is implemented but remains unverified on this host because Podman is not installed; run the container checks on a provisioned Linux host before claiming Podman validation.

A selected sandbox failure stops execution. No automatic downgrade exists. `none` uses host privileges and cannot protect host files or network destinations from allowed shell commands.

A session can override the configured backend. `/sandbox none` and `/sandbox bubblewrap` store the choice in `sessions/<id>/scope.json` beside the journal, and a resumed session keeps it. A change to another backend rebuilds the execution environment immediately: the server closes the current environment and opens the session again with the stored choice, so the transcript survives and the jobs and child processes of the old environment end. Resuming a session with a different stored backend does the same. `/sandbox default` removes the stored choice.

Commands under `none` inherit the launching shell's HOME/TMPDIR and filtered environment by default. `--clean-env` selects a private home and cleared environment; `--shell-env` and `--shell-home` provide explicit overrides. Sandbox backends keep a private home and environment. Bubblewrap discovers supported host toolchains without inheriting host credentials. See [shell environment](shell-environment.md).

Approval policy is separate from sandbox confinement. The sandbox is the hard security boundary; the approval modes `off`, `lax`, and `strict` decide only when an enabled call needs an approval prompt, not what the sandbox can reach. Forced read-only host inspection always uses `strict`. See [approval policy](permissions.md) and [approval prompts](approvals.md).

## Shell output

The `bash` tool keeps a tail preview of at most 2,000 lines or 50 KiB. Managed jobs retain their separate head-and-tail preview and capture rules. Foreground shell output has no fixed total-byte ceiling. The complete stdout and stderr streams stay in private files, so large output does not cancel a command. A truncated foreground result reports its recovery directory separately from the preview. ANSI escape sequences and carriage-return redraws are removed from visible output, not from the raw files. Disk exhaustion and configured resource quotas can still stop capture or execution.

Foreground shell results begin with `status: ok|no_match|sigpipe|failed`. A completed search command that exits 1 is `no_match` and is a normal negative result, not a tool failure. Exit 141 is `sigpipe`, meaning a downstream reader such as `head` closed the pipe; the output may be truncated. Other non-zero exits are `failed`; the result is still returned as a tool failure so the model inspects it. A failed result adds `failure: exit <code> · <line>` with the first error-looking output line, or the last non-empty line, so a filtered or truncated result still names the cause; a piped command notes that pipefail reports the rightmost failing stage. Infrastructure failures remain errors. Recognized single test, build, list, and search commands reduce automatically and keep a private raw capture; `reduce_output: false` keeps raw output. `truncated` appears only when true, and empty stderr/stdout sections are omitted.

Sandbox recovery captures use the environment's private `/output` mount, not the host or shell `/tmp`. A `Full output:` reference names a directory containing `stdout` and `stderr`; list it with `read`, then read either stream with an offset and limit. Reduced output references a `raw.json` file with the original result. These paths remain readable while the environment exists and are removed with its output directory. File tools cannot write them, and another environment cannot read them through its own `/output` mount. Normal approval and path-denial rules still apply. This does not expose the host `/tmp` or make arbitrary absolute paths accessible.

Simple `cat` and `sed -n` reads of files that the `read` tool can access run normally when their model-visible output is complete and record an edit receipt for the parsed range; the result names the recorded range. A successful shell read stays successful when its output is truncated. The result preserves the bounded output and any raw-log recovery reference. A notice states that no edit receipts were recorded and names equivalent `read` calls with their offsets and limits. Truncated output does not authorize an edit. Pipelines, redirections, searches, non-file commands, and paths outside the read roots remain shell commands without receipts. A successful recognized test command also ends with a note that the directly affected check passed and optional tests, changelogs, or adjacent changes can be reported as follow-ups.

A foreground command deadline remains an error. After process-group cleanup, Spore retains the private raw capture and includes up to the last 8 KiB of each captured preview in the error. The error states that execution stopped and was not retried. Inspect side effects before deciding to rerun. Cancellation behavior and managed-job exit reporting are unchanged. Capture failures can still prevent recovery of partial output.

The default agent workflow maps requirements and edge cases to evidence, completes known rename call sites before compilation, and retains regression tests. Before repeating a check, the agent must identify relevant changes since its last pass. The workflow forbids speculative compatibility aliases and hidden-test reconstruction. These are agent instructions, not a command cache or a guarantee of model compliance.

Shell children default to `NO_COLOR=1` unless the execution profile already sets `NO_COLOR` or `FORCE_COLOR`. This applies only to shell commands. It is not an interface-theme setting and does not change the shell-environment allowlist. Foreground shell output does not use the separate 8 MiB capture ceiling for managed jobs and non-shell process integrations. Use configured resource quotas when disk or process use needs a limit.

## Bubblewrap

Requirements: Linux, Bubblewrap with `--disable-userns`, and usable unprivileged user namespaces. The server can act as its own worker. A standalone `spore-worker` binary is also available for embedding and tests.

Each operation starts a fresh isolated worker. This version does not yet retain a session-scoped worker. All built-in tools use this path.

| Sandbox path | Access |
|---|---|
| `/workspace` | Writable project mount |
| `/references/N` and the host path | Explicit additional roots, read-only. Each root also keeps its host path, so a shell command reads it directly |
| `/usr` and standard library/bin paths | Read-only host toolchain installation |
| The real `$HOME` path | Only with `sandbox_read_only_home` (Make home visible): the real `$HOME` mounted read-only at its own path for inspection |
| `/output/home` | Private writable worker HOME |
| `/opt/spore-toolchains/bin` | Entry points for automatically detected tools |
| Detected installation paths | Narrow read-only toolchain mounts; not the entire host home |
| `/output/toolchains` | Private writable tool caches; installed Rust toolchains mounted read-only below `rustup/toolchains` |
| `/tmp` | Private temporary filesystem |
| `/output` | Private output storage for this execution environment |
| `/proc`, `/dev` | Namespace-local process view and minimal devices |

The worker always has separate user, process, mount, IPC, and UTS namespaces. Nested user namespaces are disabled. Host sockets are not mounted. Network namespace behavior is controlled by `sandbox_network`.

With `sandbox_read_only_home: true` (**Make home visible**, off by default), the real host `$HOME` is bind-mounted read-only at its own path, for example `/home/user`, so other repositories under `~/...` are readable and a tool config with an absolute path under the home resolves. The guard also treats that home as a read-only root, so a read runs without an approval prompt, a write is refused, and a denied path still wins. Inside the sandbox, `~` and `$HOME` name that path, so `~/proj` and `/home/user/proj` read the same directory. The current workspace stays writable at its host path and at `/workspace`; writes outside a writable root fail. A writable root that lives under the home is bound at its host path after the home, so `~/Projects` writes to the host directory. Sandbox start refuses a `HOME` that is relative, is `/`, or lies below `/tmp`, `/output`, `/workspace`, `/references`, `/usr`, `/etc`, `/proc`, `/dev`, `/run`, `/bin`, `/sbin`, `/lib`, or `/lib64`, because the sandbox builds those itself. Without Make home visible, `HOME` stays `/output/home`. The Spore state directory stays readable so session journals can be inspected, but the account store (`~/.spore/auth`) and the known credential paths under home are masked. This option requires the Bubblewrap backend; the `none`, Docker, and Podman backends reject it because they cannot enforce the mount.

Shell network access is on by default for Bubblewrap. The default profile shares the host network namespace, and the adapter adds `--share-net` after `--unshare-all`, so shell commands reach the same destinations as host processes, including host loopback, subject to host firewall and routing rules. While networking is enabled, the sandbox also receives read-only binds for `/etc/resolv.conf`, `/etc/hosts`, and `/etc/nsswitch.conf` when they resolve to regular files, plus `/etc/ssl` when it resolves to a real directory. Host symlinks such as `/etc/resolv.conf -> /run/systemd/resolve/stub-resolv.conf` are followed, but the bind keeps the expected sandbox path (`/etc/resolv.conf`), and sockets or device nodes are refused. Set `sandbox_network: false` in the explicitly selected configuration or save that default in the settings UI to deny shell networking explicitly. `sandbox_network` changes sandbox networking only and never changes the filesystem view: the project root remains bind-mounted writable at `/workspace`, including all subdirectories. It is separate from `web_network`, which enables server-owned web tool egress and remains off by default, without changing sandbox network namespaces. The Docker and Podman adapters remain network-denied and do not use `sandbox_network`.

Reference paths can be supplied as their host paths to file tools; the adapter translates them. Shell commands use sandbox paths. System tools under `/usr` are available.

Bubblewrap also discovers supported executables on the launching process's absolute PATH entries: Python/pip/uv, Go/gofmt, Rust/cargo/rustup and common Rust tools, Ouro, Typst, Node/npm/npx/Corepack/pnpm/Yarn, Bun, Deno, and TypeScript tools (`tsc`, `tsserver`, `tsx`, `ts-node`). `OURO_BIN` takes precedence for Ouro. Shell aliases, functions, and startup files are not evaluated. Recognized Python installations and virtual environments, Go distributions, Rust toolchains, Node prefixes, and Node package trees are mounted read-only at the paths their executables expect. Individual standalone binaries are exposed without mounting their entire bin directory. Shared user-state roots such as `~/.local`, `~/.config`, and `~/.cargo` are never mounted wholesale; custom runtime distributions need an isolated installation prefix. Installations inside the workspace or reference roots are not automatically promoted to host toolchains.

Rustup uses the host's installed toolchains with a private settings file containing only the selected default channel (`RUSTUP_TOOLCHAIN` or the host rustup default). Host Cargo credentials and rustup directory overrides are not copied. Cargo, Go, Python, and npm cache variables point into `/output/toolchains`; HOME is `/output/home`. These writable directories persist across operations within one execution environment, not across new environments. Use a project virtual environment or another sandbox-writable location for new dependencies; host installations remain read-only.

Detection never installs tools, runs host discovery commands, or enables network access. Unavailable tools remain unavailable; unusual wrapper layouts may need a standard executable on PATH. Ouro's CLI being available does not provision all analyzers or authorize their services. Docker and Podman do not use this discovery mechanism.

At environment creation, a bounded scan hides existing `.env`, `.env.*`, `.ssh`, `.aws`, `.azure`, `.kube`, `.gnupg`, `.netrc`, `.npmrc`, and `credentials.toml` paths. Directories become empty read-only mounts; files become empty read-only mounts.

The default scan budget is 1,000,000 entries across all mounted roots. Build output, reference checkouts, and additional detected toolchain trees count toward this budget. Exceeding it stops startup without disabling isolation or skipping directories. To select a smaller budget, use `spore-tui --act --sandbox-scan-limit 250000`, or set `"sandbox_scan_limit": 250000` in an explicitly selected trusted configuration file. The allowed range is 1 to 1,000,000 entries. A larger budget scans additional entries and retains every secret mask; it can increase startup time. This setting is launch-only and cannot be changed by a model or a settings update. Alternatively, choose a narrower workspace and reference roots.

The client retains up to 8 KiB of pre-protocol server stderr and reports it after terminal restoration when startup fails. Runtime diagnostics are not repeated in the final exit error.

**This is startup masking, not a continuous filename filter.** Newly created secret files and copies under other names are not automatically hidden. Read-only roots are not snapshots. Keep real secrets outside mounted roots. A continuously filtered filesystem remains separate future work.

Output is bounded. Truncated shell output has a private recovery directory. Worker logs under `/output` are accessible to file reads during that environment's lifetime. Do not assume that a new environment can resolve a previous environment's logical `/output` paths.

Where `/bin/bash` exists, shell commands run with `pipefail`, so a failing earlier stage in a pipeline is not hidden by a successful `head` or `tail`. Images without bash fall back to POSIX `sh`, where pipeline status is the last command. A search no-match exits 1 and is reported as `no_match`; a SIGPIPE exit 141 is reported as `sigpipe` with a truncation note. Avoid piping build/test output through `head`/`tail` when the exit status must represent the whole pipeline.

The deterministic guard denies destructive git forms: bare or pushing `git stash`, `git reset --hard`, `git clean` with force, `git checkout --`, and `git restore`. Read-only inspection such as `git status`, `git diff`, `git log`, `git show HEAD:path`, and `git stash list/show/pop/apply` remains available.

This backend shares the host kernel. It is not a VM. It enforces no cgroup CPU, memory, or disk quota. A configured [quota](quotas.md) that requests memory, CPU, or temporary-storage limits is refused at launch on this backend. Command deadlines and output limits do not replace those controls.

## Bounded code search

The read-only `search` tool runs inside the selected execution backend. It does not start a shell or require an external search executable.

Use `path` for the search root and `query` for a literal substring. Select `kind` as `files`, `text`, or `declarations`. The default is `text`. File search permits an empty query. Text search reports one-based line numbers. Declaration search uses line-prefix heuristics, not an AST parser. Its results can include false positives or omit declarations.

Set `regex` to `true` to interpret `query` as a regular expression. Matching is line by line, so `^` and `$` anchor to each line, and each matching line is reported once. Set `case_insensitive` to `true` for either literal or regular-expression matching. For `files`, a regular expression matches the relative path. For `declarations`, the expression must also satisfy the declaration-prefix heuristic. The result `matching` field reports `literal_substring`, `regex_line`, `regex_path`, `declaration_prefix_heuristic`, or `declaration_prefix_heuristic_regex`.

Regular expressions are bounded. Patterns are at most 1,024 bytes. The compiled program and DFA each have a 1 MiB size limit. Invalid or oversized expressions fail with the fixed error `invalid search regex` and do not echo the pattern. Literal and regular-expression results show the first 500 characters of each matching line, followed by a truncation notice when needed. The result limit and serialized-output limit still apply.

Use `exclude` for up to 64 relative path prefixes within the search root. The tool also excludes `.git`, `.agent-work`, `target`, and `node_modules` directory components. It honors workspace-local `.gitignore`, `.ignore`, and `.git/info/exclude` rules at or below the search root, including nested ignore files and negation patterns. Parent-directory ignore files and the user's global gitignore are not read. Hidden files remain searchable unless an ignore rule excludes them. Symlink entries and special files are skipped and are never followed outside the authorized root. Explicit root paths still require backend authorization.

Search returns JSON with the backend, matching method, matches, skipped-file count, and stop reason. Results use paths relative to the search root. A single-file search uses its parent as the display base. Binary and invalid UTF-8 files are skipped. File size alone does not exclude a file. Filesystem access failures remain errors; traversal errors are reported without host paths. Text and declaration search use an in-process content cache for unchanged regular UTF-8 files up to 512 KiB each, with a 64 MiB total cap and a 10-minute freshness bound; every access revalidates modification time, length, and Unix ctime, and cache misses or errors fall back to a direct read with cancellation checks.

The result limit is a positive integer, with a default of 100 and no fixed maximum of 200. The complete JSON result is limited to 50 KiB. Search has no fixed per-file or aggregate input-byte ceiling and no default two-second deadline. Directory entries remain limited to 20,000 and traversal depth to 64. Cancellation checks remain active during traversal and file reads. File and search workers do not add a fixed operation deadline. These checks cannot interrupt a blocked filesystem syscall.

`truncated` and `stop_reason` report a reached budget. A result limit can be reported even when the last match is the final available match. Narrow the root or query to inspect more results. The internal backend has no external executable to become unavailable. An unavailable root or selected execution backend produces an error.

## Optional AST pattern search

Enable `ast_search` explicitly in the trusted `tools` configuration. It is not enabled by default. Install ast-grep separately in `/usr/bin`, `/usr/sbin`, or `/usr/local/bin`. The tool never installs an executable or searches the project PATH. The verified CLI version is ast-grep 0.44.1.

Use `path`, `pattern`, and `language`, with an optional result `limit` of 1–200. Supported languages are `rust`, `python`, `javascript`, `typescript`, `go`, and `json`. Results contain parser-backed matches, relative file paths, and zero-based ranges. This tool does not use declaration-prefix heuristics.

AST search uses fixed read-only command arguments inside the selected backend. It supplies an empty private configuration and a clean environment. It cannot load project parser libraries or rewrite source files. The CLI applies its normal file-ignore rules plus exclusions for `.git`, `.agent-work`, `target`, and `node_modules`. Symlink traversal is not enabled.

Before matching, the tool rejects source trees with parser `ERROR` nodes. Invalid patterns, parser warnings, missing executables, unsupported languages, and incomplete command output remain visible failures. Each parser invocation has a 1.5-second deadline and a 48,000-byte visible-output limit. The normalized result budget is 40,000 bytes. Narrow the path if a source tree exceeds these bounds. Cancellation terminates the process group.

## Project command trust

The harness provides a trust gate for project-configured LSP, MCP, check, and extension commands, including MCP HTTP endpoints. Current consumers include LSP, post-edit diagnostics, background checks, and the reviewed stdio and Streamable HTTP MCP host; extension commands remain unimplemented. The gate itself does not start a process or make a network request. Consumers start a process or begin egress only after approval and their own enablement, ACT, sandbox, cancellation, and network checks pass. Existing shell execution still uses its normal ASK/ACT and sandbox rules.

Put approvals only in the explicitly selected host configuration. Each `project_trust` entry contains an absolute canonical `project_root`, a relative `configuration` path, and the lowercase SHA-256 of the reviewed file bytes. Keep this host configuration outside project-controlled paths. Do not copy approval records from project content without review.

For example, a project command file can contain:

```json
{"lsp":{"rust":{"program":"/usr/bin/rust-analyzer","arguments":[]}}}
```

Supported command families are `lsp`, `mcp`, `checks`, and `extensions`. Executable paths must be absolute. Arguments are separate strings, not an implicit shell command. Configuration is limited to 64 KiB. Unknown fields, duplicate approval identities, symlinked configuration paths, and relative executable paths are rejected.

The Streamable HTTP MCP transport uses a separate approved file with an `mcp_http` endpoint map:

```json
{"mcp_http":{"example":{"url":"https://mcp.example.com/mcp"}}}
```

The `mcp` and `mcp_http` maps cannot share one file; each trust reader rejects the other transport's fields. HTTP also requires host `web_network: true`, the `mcp` tool, ACT mode, and a separate exact `mcp__SERVER__TOOL` policy entry. The trust hash approves the endpoint bytes, not network execution. Endpoints must be public HTTPS on port 443 without credentials, with pinned public DNS and same-origin 307/308 redirects. See [MCP transports](mcp.md).

`Config::project_command` verifies the current file on every lookup. It returns an immutable approved command snapshot with canonical project identity and configuration hash. Changed bytes or a relocated project require a new review. Headless callers receive a denial instead of an interactive trust prompt. Missing approval never starts a process.

Future command consumers must use this gate before automatic project-command startup. They must also enforce execution policy, sandbox limits, cancellation, and network restrictions. An approved hash is not a tool grant. It does not authenticate an executable's contents or authorize a billing change. Project instruction text cannot supply an approval.

## Optional LSP code intelligence

Enable `lsp` in trusted tool configuration and approve an `lsp` command through the project trust gate. No server starts during discovery or tool listing. No server is installed automatically. Model arguments select an approved server name, not an executable or command line.

Use `configuration` for the reviewed project command file. Its default is `.spore/commands.json`. Supply `server`, source `path`, `language`, and `action`. Positions use zero-based line numbers and UTF-16 code units. Positions inside a surrogate pair are rejected.

Supported actions are `definition`, `references`, `hover`, `document_symbols` (`symbols` remains an alias), `diagnostics`, `implementation`, `type_definition`, `signature_help`, `workspace_symbols`, `formatting`, and `rename`. They map to `textDocument/definition`, `textDocument/references`, `textDocument/hover`, `textDocument/documentSymbol`, `textDocument/diagnostic`, `textDocument/implementation`, `textDocument/typeDefinition`, `textDocument/signatureHelp`, `workspace/symbol`, `textDocument/formatting`, and `textDocument/rename`. `workspace_symbols` requires a `query` of 1-256 bytes without control characters. `rename` requires `new_name` of 1-256 bytes without control characters. Supplying `query` or `new_name` for another action is rejected.

`formatting` returns up to 256 text edits with ranges and new text. It never writes the source file. `rename` is a preview only. The client sends `textDocument/rename`, accepts `changes` or `documentChanges` text edits, and returns a single normalized change map keyed by workspace-relative POSIX paths. It never applies the edit map. The preview is bounded to 32 files and 256 edits total. Every target URI must be an absolute `file://` path inside the canonical workspace. Parent traversal, absolute paths outside the workspace, symlink components, non-file targets, mixed `changes` plus `documentChanges`, and file create/rename/delete operations are rejected. Applying a preview remains a separate reviewed `verified_edit` action.

Results are bounded before serialization: 200 locations, 200 document symbols with at most 16 nesting levels, 200 diagnostics, 200 workspace symbols (excess results are omitted and `truncated: true` is returned), 16 signatures with at most 64 parameters each, 1 MiB per edit text, 4 KiB display labels and URIs, a 32,000-byte normalized result, and a 48,000-byte envelope. Oversized or malformed payloads fail closed rather than returning partial rename or formatting edits. Control characters in hover, signature, symbol, and diagnostic display text are replaced; edit text is returned verbatim because it is never applied.

This first version starts one fresh server per request. It sends current disk text through `textDocument/didOpen`, performs the operation, then requests shutdown. It does not reuse a stale editor buffer. Each execution environment permits one active LSP operation. Busy requests fail explicitly. A protocol session has a three-second deadline. Servers that require longer startup are not supported by this fixed deadline.

The client supports LSP 3.17 framing, initialization, document requests, pull diagnostics, and push diagnostics. It does not accept server-initiated edits or command execution. Frames, notification counts, total response bytes, source bytes, and final results have explicit limits. Cancellation terminates the server process group. Parser, transport, and startup failures remain errors. Bounded server stderr remains available with the result or failure.

Unsupported actions remain explicit: call hierarchy, code actions, code lens, inlay hints, semantic tokens, range formatting, change annotations, and applying or resource operations of workspace edits. A language server can still run builds or mutate files inside its own sandbox; the preview guarantee applies to edits returned by this client, which are never applied by Spore.

A language server can run builds or mutate files. Therefore `lsp` is not classified as a read-only tool for authorization. ASK denies startup under the current policy. ACT and explicit tool enablement are required. Trust approval alone does not grant execution. Bubblewrap still restricts filesystem access and network use. The approved executable and its dependencies must be available inside that backend.

Protocol reference: [LSP 3.17 specification](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/). Offline fixtures verify the client contract. Real language-server behavior and performance are not yet verified.

## Post-edit diagnostics

Post-edit diagnostics are opt-in. Enable `lsp`, approve the server command, and add a host-configured extension mapping:

```json
{"post_edit_diagnostics":{"rs":{"configuration":".spore/commands.json","server":"rust","language":"rust"}}}
```

The wrapper applies only to enabled `write` and `edit` tools for mapped extensions. It collects a baseline, runs the mutation once, then collects diagnostics from current disk text. It does not run after a failed mutation. Diagnostic identities include their ranges, messages, and other returned fields. A moved diagnostic can therefore count as new.

The result separates new diagnostics, unchanged counts, and unclassified diagnostics when the baseline is unavailable. A diagnostic failure or cancellation after a successful write produces a notice, not a failed-write result. It does not repeat the mutation. A cancellation observed before the mutation prevents the write.

Diagnostic reports are bounded to 200 items and 12,000 bytes. Source changes during an LSP request invalidate that response. Unmapped files retain normal write/edit behavior. Settings show only the mapping count; mappings and trust approvals remain editable through the explicitly selected host configuration, not the TUI.

## Managed build and test jobs

`jobs` is enabled by default alongside `bash` and is also part of the minimal tool profile. It may be enabled explicitly with `bash` in trusted tool configuration. Jobs require ACT. The harness binds the active session automatically; clients may omit `session`. The `jobs` tool supports `start`, `status`, `wait`, `output`, `cancel`, and `list`. Start needs a stable caller-selected `id` and a shell `command`, and defaults to a 600,000 ms deadline. Status/output/cancel/wait need `id`; list takes no identifier. Repeating the same start ID and inputs returns the existing job. Reusing an ID with different inputs fails.

Jobs run through the selected execution backend, not a host-side bypass. Up to four jobs can run concurrently. A session retains at most 128 jobs. Start deadlines default to 600,000 milliseconds and may be set up to 86,400,000 milliseconds (24 hours). Normal `bash` calls have no deadline when `timeout_ms` is omitted. An explicit deadline must be 1 through 2,147,483,647 milliseconds, matching Pi's timer ceiling. Cancellation and process-group cleanup still apply. Prefer ripgrep (`rg`) over `grep` when it is available. This preference does not rewrite explicit commands or replace the in-process `search` tool. A wait defaults to 30,000 milliseconds and may last up to 3,600,000 milliseconds (one hour). Use one generous wait for long jobs and repeat only if the result is still running. Waiting does not cancel the job when the wait is cancelled. Do not poll with `sleep` or completion-file checks. Use `status` or `wait` instead of `pgrep -f`; a self-matching process is not liveness evidence. Explicit job cancellation remains pending until cleanup finishes.

Job output uses the same first-and-last visible form with a 32,768-byte budget. Retained output survives restart in owner-only job storage. It is not the full stream beyond the stated limits. Job output does not refer to an expired worker log directory. The 8 MiB per-stream capture limit still applies.

The server saves the start record before launch and the outcome before confirmation. Job records use separate locked storage under `state_dir/jobs/<session>`. They never open another conversation-journal writer. A crash leaves unfinished jobs interrupted on reopen. They are not replayed. A storage failure stops new jobs and reports an uncertain outcome instead of success. Inspect effects before starting a replacement job.

Changing sessions cancels and joins old-session jobs before rebinding. Shutdown also cancels jobs and cleans up process groups. Reconnect can read saved outcomes through the `jobs` RPC command. Completion events contain summaries, not commands or output. Their stable session, job ID, and completion sequence support client deduplication. Unsupported private-storage platforms reject job activation.

## Job continuation and automatic follow-up

A finished job can continue the conversation without an interrupt. The job records an intent at start: the objective, the next step, the expected artifacts, the revision, and the workspace binding. The server builds the follow-up from that intent and from bounded job output. The model cannot claim authority that the user did not grant. A job started by the `jobs` tool records `user` authority.

Completion does not cut into a running turn. The event waits in the session inbox as `pending`. The server dispatches one turn after the current interaction ends. User input wins: an accepted message, an approval, or a question holds the dispatch. A stale objective pauses the event. A cancelled follow-up stays cancelled.

Automatic job response is on by default. Find it under Settings → AI Capabilities → Automation. When it is off, the server writes one yellow transcript block and sends no model request. The block shows the status, the objective, the result, and the manual next step. The block is not model context. Re-enabling the setting later stays quiet, because the pending event was consumed.

Limits bound the cost. A session holds at most 64 pending events. One chain runs at most three automatic turns. One turn carries at most three events and 8 KiB of completion text. Completions with the same objective coalesce into one turn. The chain counter resets on an accepted user message. Pause, resume, and cancel act on one event.

Sessions never resume automatically. Reopening a session shows the saved page and the pending events. It does not start a follow-up turn. Terminal closure ends the jobs of that session. A restart does not replay a completed tool side effect, and an unclaimed event survives one restart.

To diagnose a missing follow-up, check the setting, the mode, the chain counter, and the pending count. ASK mode holds automatic dispatch, so the event waits until ACT mode or a user message. A goal that cannot advance pauses instead of retrying on the idle tick. A storage error reports an uncertain outcome, so inspect effects before a retry. Keep the bounded `jobs wait` for work that must finish before the next step.

## Optional background checks

Enable `checks`, `jobs`, and `bash` explicitly. Add a `background_checks` map to trusted host configuration. Each named check specifies `configuration`, reviewed `command` name in the `checks` family, explicit relative file `inputs`, and `timeout_ms`. Check names have at most 12 ASCII letters, digits, or hyphens. Limits allow eight checks with 32 input files each. Each input must be a regular file of at most 1 MiB.

For example:

```json
{"background_checks":{"compile":{"configuration":".spore/commands.json","command":"compile","inputs":["src/main.rs","Cargo.toml"],"timeout_ms":30000}}}
```

The wrapper obtains a baseline before the first relevant write or edit. It waits at most 30 seconds for this baseline. A still-running baseline is cancelled and remains unavailable for comparison. After a successful relevant mutation, it schedules a managed job. Scheduling failure never turns a successful mutation into a failed write. Unrelated file edits do not schedule work.

The `checks` tool supports `run` and `status` with a configured `name`. Input-content hashes and the reviewed command revision form stable managed-job IDs. Unchanged inputs reuse existing work across resume. New inputs cancel obsolete running checks. Command configuration is verified before each action. Missing trust or disabled execution denies command startup. Check commands run with shell-quoted absolute executable paths and separate reviewed arguments inside the selected backend.

Status reports `clean`, `new_failure`, `existing_failure`, `changed_failure`, or `unclassified`. Exact bounded output and exit status identify unchanged failures. A changed failure is not claimed to be a new diagnostic. Timeout, cancellation, incomplete output, and unavailable baselines are not evidence of a new compiler regression. Saved jobs with no matching current input hash are stale.

Input scope is explicit, not automatic dependency discovery. These jobs share the mutable workspace. They do not create isolated source snapshots. Undeclared inputs or external changes during a check can affect results. Include every relevant source, configuration, and check-script file in the input list. Treat results as feedback, not proof of a reproducible build. Managed-job limits and private output storage still apply.

## Detected project checkers

When `background_checks` is empty, the `checks` tool reads root-level project markers and selects at most four on-demand checkers. The `detect` action, or `status` without a name, returns the detected languages, selected checker names, and bounded skip reasons. Detection never schedules work after an edit. Explicit `background_checks` remain authoritative and disable automatic candidate selection; detection still reports the project languages for transparency.

| Language | Root markers | Candidate |
| --- | --- | --- |
| Rust | `Cargo.toml` | `cargo test`; `cargo clippy` only when both `cargo` and `cargo-clippy` are in the sandbox path |
| Node/TypeScript | `package.json`, optional `tsconfig.json` | Only existing `test`, `build`, and `typecheck` scripts through one unambiguous lockfile (`npm`, `pnpm`, `yarn`, or `bun`) |
| Python | `pyproject.toml`, `setup.cfg`, `requirements.txt`, `pytest.ini`, or `tox.ini` | `pytest` only when root tests or pytest configuration exist; no `compileall` fallback |
| Go | `go.mod` | `go test ./...` |
| Java/Kotlin, Ruby, .NET | `pom.xml`/`build.gradle`, `Gemfile`, root `*.sln`/`*.csproj` | Language detection only; no low-risk automatic checker |

Candidates are ordered Rust, Node, Python, Go, capped at four, deduplicated by name, and skipped when the required executable is absent from the managed-shell path (`/usr/local/bin:/usr/bin:/bin`). Detection checks regular root files without following symlinks and does not traverse project directories. Auto-check status fingerprints a bounded, sorted set of language-relevant workspace files (at most 64) through the execution environment, so edits change the job identity and old results become stale. Paths outside the workspace, symlinks, non-regular files, and inputs over 1 MiB are rejected by the fingerprint operation.

Node script bodies are never interpolated into a shell command. The command is built only from a fixed manager name, `run`, and an allowlisted script name. Before any Node candidate is selectable, `package.json` must match an exact reviewed hash in the host `project_trust` list, using the same configuration file identity as other trusted project commands. A changed, missing, symlinked, or oversized `package.json` is skipped. Trusting the file does not grant execution authority: ACT, `checks`, `jobs`, `bash`, managed-job limits, and sandbox policy still apply.

Detected checkers are intentionally not post-edit hooks. Running project tests on every edit is surprising, expensive, and outside the explicit background-check contract. Configure `background_checks` to opt into post-edit scheduling; detected checkers are run explicitly with the `checks` tool and keep the existing baseline/classification behavior. Command length is bounded to 128 bytes, timeouts to 60–90 seconds per candidate, and job output retains the existing managed-job truncation limits.

## Verification

Run the portable tests without a sandbox installation:

```text
cargo test --workspace
```

Run the separate Linux isolation gate:

```text
cargo test -p spore-policy --features sandbox-tests --test bubblewrap
```

The isolation gate must fail if Bubblewrap is absent or namespaces are unavailable. Do not count portable tests as evidence of OS isolation.

The AST integration gate also requires host-installed ast-grep 0.44.1:

```text
cargo test -p spore-policy --features sandbox-tests --test ast_search
```

This gate verifies parser matching, invalid patterns, malformed source, project-config isolation, result bounds, and confinement with none and Bubblewrap. It must fail when the parser backend is unavailable.
