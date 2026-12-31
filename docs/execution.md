# Execution environments

The engine uses a backend-neutral execution interface. Implemented backends are `bubblewrap`, explicit `none`, and optional Linux `docker` and `podman` container adapters; none is a required installation. Select a container backend with `--backend docker` or `--backend podman` plus `--container-image LOCAL_IMAGE`. See [containers](containers.md) for setup, isolation, resource limits, and cleanup semantics. The settings UI offers only `bubblewrap` and `none`; `docker` and `podman` remain valid explicit configuration-file and launch values but are not offered there yet.

Docker is exercised against a real local daemon. Podman is implemented but remains unverified on this host because Podman is not installed; run the container checks on a provisioned Linux host before claiming Podman validation.

A selected sandbox failure stops execution. No automatic downgrade exists. `none` uses host privileges and cannot protect host files or network destinations from allowed shell commands.

A session can override the configured backend. `/sandbox none` and `/sandbox bubblewrap` store the choice in `sessions/<id>/scope.json` beside the journal, and a resumed session keeps it. A change to another backend rebuilds the execution environment immediately: the server closes the current environment and opens the session again with the stored choice, so the transcript survives and the jobs and child processes of the old environment end. Resuming a session with a different stored backend does the same. `/sandbox default` removes the stored choice.

Commands under `none` inherit the launching shell's HOME/TMPDIR and filtered environment by default. `--clean-env` selects a private home and cleared environment; `--shell-env` and `--shell-home` provide explicit overrides. In direct shell commands, unquoted `~` and `~/...` use the launching user's HOME even when the shell has a private HOME. Quoted or escaped tildes remain literal. This expansion does not change `$HOME`, grant access to protected paths, or apply to sandbox backends. Sandbox backends keep a private home and environment. Bubblewrap discovers supported host toolchains without inheriting host credentials. See [shell environment](shell-environment.md).

Approval policy is separate from sandbox confinement. The sandbox is the hard security boundary; the approval modes `off`, `lax`, and `strict` decide only when an enabled call needs an approval prompt, not what the sandbox can reach. Forced read-only host inspection always uses `strict`. See [approval policy](permissions.md) and [approval prompts](approvals.md).

## Multi-file reads

The `read` tool keeps its single-path arguments. For several files or ranges, send only `files`. Each of the 1 to 16 entries has a `path` and an optional `offset` and `limit`. Spore reads identical entries once. Each result has its own label, so one failed entry does not hide the others.

All entries share one output budget. A cut text entry names the `offset` and `limit` that continue it. An edit receipt covers only the text lines that the result shows. Documents, directories, failed entries, and cancelled calls give no receipt.

## Verified edit batches

The `edit` tool keeps its single-file arguments. For several files, send only `files`, with one `path` and either `old_text`/`new_text` or `edits` per entry. A batch accepts 1–16 files and at most 64 hunks. Duplicate aliases, overlapping hunks, stale versions, and denied paths fail preflight before writes. Each file retains its permissions and existing path guards.

All files pass validation before the first commit. Cross-file writes are ordered, not atomic. A failed or cancelled batch reports the completed prefix when known. A worker interruption can leave the application state unknown. Reread affected files before retrying.

Successful edits return per-file versions and bounded changed-line previews. `Carried-Range` maps previously inspected, unchanged lines to the committed version, including insertions and deletions before those lines. It does not use a later fingerprint that could belong to an external writer. Only fully displayed `Changed-Range` content adds new preview authorization. Concurrent receipt events still prevent stale restoration.

## Shell output

The `bash` tool keeps a head-and-tail preview of at most 2,000 lines or 50 KiB. Initial capture reserves one-third for the head and two-thirds for the tail. The truncation marker shares this budget. Managed jobs retain their separate head-and-tail preview and capture rules. Foreground shell output has no fixed total-byte ceiling. The complete stdout and stderr streams stay in private files, so large output does not cancel a command. A truncated foreground result reports its recovery directory separately from the preview. ANSI escape sequences and carriage-return redraws are removed from visible output, not from the raw files. Disk exhaustion and configured resource quotas can still stop capture or execution.

Foreground shell results begin with `status: ok|no_match|sigpipe|failed`. An unambiguous simple `grep` or `rg` invocation with exit 1 and empty stderr is a normal `no_match`. A safe `cd PATH && ` prefix is allowed. Other compounds remain failures because another stage may have failed. Exit 141 is `sigpipe` and warns that output may be truncated. Other non-zero exits remain tool failures. A failed result includes `failure: exit <code> · <line>` with an error-looking line or the last non-empty line. Pipeline failures identify the pipefail rule. Infrastructure failures remain errors.

Every foreground shell result is retained in an owner-only private raw capture before optional presentation reduction. The capture records the original stdout, stderr, exit code, and truncation flag. Known test, build, list, and search commands reduce only when `reduce_output` is enabled and output changes. Mocha supports local binaries, `npx mocha`, `npx --no-install mocha`, simple file globs, and a safe `cd PATH && ` prefix. Successful runner spec and dot output lose repetitive progress, but retain runner totals, warnings, and diagnostics. Failed commands retain their exit code and use head-and-tail bounds without noise removal. Large stderr also receives a bounded preview.

Unknown syntax, other compounds, pipelines, already truncated results, and `reduce_output: false` stay outside the reducer while keeping their raw capture and recovery reference. Unsupported or compound commands are never rewritten, and no runner is installed implicitly. Read the raw capture instead of rerunning a command to recover omitted output. `truncated` appears only when true, and empty stdout/stderr sections are omitted. If capture creation fails, the result keeps its execution status and visible output and reports that recovery is unavailable. An expired or missing capture reference reports the limitation through `read`; it does not replay the command.

Foreground raw captures use the environment's private storage: a sandbox exposes `/output`, while the direct backend uses the session scratch root. A `Full output:` reference names a backend directory containing complete `stdout` and `stderr` files; list it with `read`, then read either stream with an offset and limit. The tool capture is a `raw.json` file with the original result. Capture files are mode 0600 in mode 0700 directories on Unix. These paths remain readable while the environment or session storage exists. File tools cannot write them, and another environment cannot read them even when host paths are enabled. Normal approval and path-denial rules still apply. This does not expose host temporary paths or make arbitrary absolute paths accessible.

Simple `cat` and `sed -n` reads of files that the `read` tool can access run normally when their model-visible output is complete and record an edit receipt for the parsed range; the result names the recorded range. A successful shell read stays successful when its output is truncated. The result preserves the bounded output and any raw-log recovery reference. A notice states that no edit receipts were recorded and names equivalent `read` calls with their offsets and limits. Truncated output does not authorize an edit. Pipelines, redirections, searches, non-file commands, and paths outside the read roots remain shell commands without receipts. A recognized test command that exits zero asks the agent to inspect runner summaries before claiming success. A zero pipeline exit alone does not prove test success.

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
| `/output/toolchains` | Private writable tool caches, with installed compiler toolchains mounted read-only below `rustup/toolchains` |
| `/tmp` | Private temporary filesystem |
| `/output` | Private output storage for this execution environment |
| `/proc`, `/dev` | Namespace-local process view and minimal devices |

The worker always has separate user, process, mount, IPC, and UTS namespaces. Nested user namespaces are disabled. Host sockets are not mounted. Network namespace behavior is controlled by `sandbox_network`.

With `sandbox_read_only_home: true` (**Make home visible**, off by default), the real host `$HOME` is bind-mounted read-only at its own path, for example `/home/user`, so other repositories under `~/...` are readable and a tool config with an absolute path under the home resolves. The guard also treats that home as a read-only root, so a read runs without an approval prompt, a write is refused, and a denied path still wins. Inside the sandbox, `~` and `$HOME` name that path, so `~/proj` and `/home/user/proj` read the same directory. The current workspace stays writable at its host path and at `/workspace`; writes outside a writable root fail. A writable root that lives under the home is bound at its host path after the home, so `~/Projects` writes to the host directory. Sandbox start refuses a `HOME` that is relative, is `/`, or lies below `/tmp`, `/output`, `/workspace`, `/references`, `/usr`, `/etc`, `/proc`, `/dev`, `/run`, `/bin`, `/sbin`, `/lib`, or `/lib64`, because the sandbox builds those itself. Without Make home visible, `HOME` stays `/output/home`. The Spore state directory stays readable so session journals can be inspected, but the account store (`~/.spore/auth`) and the known credential paths under home are masked. This option requires the Bubblewrap backend; the `none`, Docker, and Podman backends reject it because they cannot enforce the mount.

Shell network access is on by default for Bubblewrap. The default profile shares the host network namespace, and the adapter adds `--share-net` after `--unshare-all`, so shell commands reach the same destinations as host processes, including host loopback, subject to host firewall and routing rules. While networking is enabled, the sandbox also receives read-only binds for `/etc/resolv.conf`, `/etc/hosts`, and `/etc/nsswitch.conf` when they resolve to regular files, plus `/etc/ssl` when it resolves to a real directory. Host symlinks such as `/etc/resolv.conf -> /run/systemd/resolve/stub-resolv.conf` are followed, but the bind keeps the expected sandbox path (`/etc/resolv.conf`), and sockets or device nodes are refused. Set `sandbox_network: false` in the explicitly selected configuration or save that default in the settings UI to deny shell networking explicitly. `sandbox_network` changes sandbox networking only and never changes the filesystem view: the project root remains bind-mounted writable at `/workspace`, including all subdirectories. It is separate from `web_network`, which enables server-owned web tool egress and is on by default, without changing sandbox network namespaces. The Docker and Podman adapters remain network-denied and do not use `sandbox_network`.

Reference paths can be supplied as their host paths to file tools; the adapter translates them. Shell commands use sandbox paths. System tools under `/usr` are available.

Bubblewrap discovers supported host tools from absolute PATH entries:

- Python, pip, and uv.
- `go`, `gofmt`, `cargo`, `rustup`, and related compiler tools.
- Ouro and Typst.
- Node, npm, npx, Corepack, pnpm, Yarn, Bun, and Deno.
- TypeScript tools: `tsc`, `tsserver`, `tsx`, and `ts-node`.

`OURO_BIN` takes precedence for Ouro. Shell aliases, functions, and startup files are not evaluated.
Recognized runtimes, virtual environments, compiler toolchains, Node prefixes, and package trees receive read-only mounts at the paths their executables expect.
Individual standalone binaries are exposed without mounting their entire bin directory.

Shared user-state roots such as `~/.local`, `~/.config`, and `~/.cargo` are never mounted wholesale.
Custom runtime distributions need an isolated installation prefix.
Installations inside the workspace or reference roots are not automatically promoted to host toolchains.

The `rustup` executable uses installed host toolchains with a private settings file containing only the selected default channel.
The channel comes from `RUSTUP_TOOLCHAIN` or the host default. Host package-manager credentials and directory overrides are not copied.

Tool cache variables point into `/output/toolchains`. HOME is `/output/home`.
These writable directories persist across operations within one execution environment, not across new environments.
Use a project virtual environment or another sandbox-writable location for new dependencies. Host installations remain read-only.

Detection never installs tools, runs host discovery commands, or enables network access. Unavailable tools remain unavailable; unusual wrapper layouts may need a standard executable on PATH. Ouro's CLI being available does not provision all analyzers or authorize their services. Docker and Podman do not use this discovery mechanism.

Before the sandbox starts, and again before each command and file operation, a bounded scan of the workspace, reference roots, and toolchain trees hides existing `.env`, `.env.*`, `.ssh`, `.aws`, `.azure`, `.kube`, `.gnupg`, `.netrc`, `.npmrc`, and `credentials.toml` paths, and the other names of the read deny rules. Directories become empty read-only mounts; files become empty read-only mounts. A file is hidden at each sandbox path that shows it, including the host path of the workspace and of a reference root. A symbolic link with a secret name hides its target, except a target under `/usr` or `/etc/ssl/certs`. Unchanged directories are not listed again, but each scan checks each directory: it takes about 14 ms for 127,000 entries on 16 threads.

A file that a command creates there under a secret name is hidden from the next command, also from the file tools. A regular file that `allow_exceptions` names stays visible, such as `.env.example` and `.env.sample`, unless a `deny_write` rule also names it. So does `certifi/cacert.pem`, the public certificate list that Python uses. A hidden file is a mount point, so a command cannot delete it or the directory that holds it. A code worker keeps the mounts it started with, so it stops when a secret appears or is replaced; reset it. More than 256 matching names stop each later command until the files are removed outside the sandbox.

The default scan budget is 1,000,000 entries across all mounted roots. Build output, reference checkouts, and additional detected toolchain trees count toward this budget. Exceeding it stops startup without disabling isolation or skipping directories. To select a smaller budget, use `spore-tui --act --sandbox-scan-limit 250000`, or set `"sandbox_scan_limit": 250000` in an explicitly selected trusted configuration file. The allowed range is 1 to 1,000,000 entries. A larger budget scans additional entries and retains every secret mask; it can increase startup time. This setting is launch-only and cannot be changed by a model or a settings update. Alternatively, choose a narrower workspace and reference roots.

The client retains up to 8 KiB of pre-protocol server stderr and reports it after terminal restoration when startup fails. Runtime diagnostics are not repeated in the final exit error.

**This is masking at command start, not a continuous filename filter.** A secret that appears or is replaced while a command runs can be read by that command. Copies under other names are not hidden. Writable roots and the visible home are not scanned by name. [Redaction](secrets.md) still replaces the values of the secret files there that it collects. The `.git/hooks`, `.git/config`, and `.spore` paths of writable roots are masked only if they exist when the environment starts. Read-only roots are not snapshots, and `--backend none` hides nothing. Keep real secrets outside mounted roots.

Output is bounded. Truncated shell output has a private recovery directory. Worker logs under `/output` are accessible to file reads during that environment's lifetime. Do not assume that a new environment can resolve a previous environment's logical `/output` paths.

Where `/bin/bash` exists, shell commands run with `pipefail`, so a failing earlier stage in a pipeline is not hidden by a successful `head` or `tail`. Images without bash fall back to POSIX `sh`, where pipeline status is the last command. A search no-match exits 1 and is reported as `no_match`; a SIGPIPE exit 141 is reported as `sigpipe` with a truncation note. Avoid piping build/test output through `head`/`tail` when the exit status must represent the whole pipeline.

The deterministic guard denies destructive git forms: bare or pushing `git stash`, `git reset --hard`, `git clean` with force, `git checkout --`, and `git restore`. Read-only inspection such as `git status`, `git diff`, `git log`, `git show HEAD:path`, and `git stash list/show/pop/apply` remains available.

This backend shares the host kernel. It is not a VM. It enforces no cgroup CPU, memory, or disk quota. A configured [quota](quotas.md) that requests memory, CPU, or temporary-storage limits is refused at launch on this backend. Command deadlines and output limits do not replace those controls.

## Bounded code search

The read-only `search` tool runs inside the selected execution backend. It does not start a shell or require an external search executable. Factory defaults enable and advertise its schema without discovery. Loading an exact former factory tool list adds search. Custom tool lists remain unchanged. Prefer native search when enabled. Use shell search for unsupported cases or when native search is unavailable.

Use `path` for the search root and `query` for one literal substring, or `queries` for up to 16 patterns in any-match order. Empty patterns are rejected; file search permits one empty `query`. Select `kind` as `files`, `text`, or `declarations`. The default is `text`. Text search reports one-based line numbers and reports each matching line or path once. Declaration search uses line-prefix heuristics, not an AST parser. Its results can include false positives or omit declarations.

Set `regex` to `true` to interpret every pattern as a regular expression. Matching is line by line, so `^` and `$` anchor to each line, and each matching line is reported once. Set `case_insensitive` to `true` for either literal or regular-expression matching. For `files`, a regular expression matches the relative path. For `declarations`, the expression must also satisfy the declaration-prefix heuristic. The result `matching` field reports `literal_substring`, `regex_line`, `regex_path`, `declaration_prefix_heuristic`, or `declaration_prefix_heuristic_regex`. Set `context` from 0 to 20 to include neighboring lines in each text match's `context` array and the inclusive `[start, end]` line `range`. Set `files_only` to `true` for one path per matching text file without line, preview, or context fields.

Regular expressions are bounded. Patterns are at most 1,024 bytes. The compiled program and DFA each have a 1 MiB size limit. Invalid or oversized expressions fail with the fixed error `invalid search regex` and do not echo the pattern. Literal and regular-expression results show the first 500 characters of each matching line, followed by a truncation notice when needed. The result limit and serialized-output limit still apply.

Use `include` and `exclude` for up to 64 relative path prefixes or glob patterns each within the search root. A glob without `/` also matches a file name at any depth. The tool also excludes `.git`, `.agent-work`, `target`, and `node_modules` directory components. It honors workspace-local `.gitignore`, `.ignore`, and `.git/info/exclude` rules at or below the search root, including nested ignore files and negation patterns. Parent-directory ignore files and the user's global gitignore are not read. Hidden files remain searchable unless an ignore rule excludes them. Symlink entries and special files are skipped and are never followed outside the authorized root. Explicit root paths still require backend authorization.

Search returns JSON with the backend, matching method, `outcome` (`matches`, `no_match`, or `limited` when a budget stopped an empty result), matches, `truncated`, `stop_reason`, and skipped-file counts split into `skipped_denied`, `skipped_unreadable`, `skipped_binary`, and `skipped_symlinks`. Results use paths relative to the search root. A single-file search uses its parent as the display base. Binary and invalid UTF-8 files are skipped. File size alone does not exclude a file. Unreadable and denied entries are skipped and counted; root resolution, traversal, and backend failures remain errors. Text and declaration search use an in-process content cache for unchanged regular UTF-8 files up to 512 KiB each, with a 64 MiB total cap and a 10-minute freshness bound; every access revalidates modification time, length, and Unix ctime, and cache misses or errors fall back to a direct read with cancellation checks.

The result limit is a positive integer, with a default of 100 and no fixed maximum of 200. The complete JSON result is limited to 50 KiB. Search has no fixed per-file or aggregate input-byte ceiling and no default two-second deadline. Directory entries remain limited to 20,000 and traversal depth to 64. Cancellation checks remain active during traversal and file reads. File and search workers do not add a fixed operation deadline. These checks cannot interrupt a blocked filesystem syscall.

`truncated` and `stop_reason` report a reached budget. A result limit can be reported even when the last match is the final available match. Narrow the root or query to inspect more results. The internal backend has no external executable to become unavailable. An unavailable root or selected execution backend produces an error.

## Optional AST pattern search

Enable `ast_search` explicitly in the trusted `tools` configuration. It is not enabled by default. Install ast-grep separately in `/usr/bin`, `/usr/sbin`, or `/usr/local/bin`. The tool never installs an executable or searches the project PATH. The verified CLI version is ast-grep 0.44.1.

Use `path`, `pattern`, and `language`, with an optional result `limit` of 1–200. Supported languages are `rust`, `python`, `javascript`, `typescript`, `go`, and `json`. Results contain parser-backed matches, relative file paths, and zero-based ranges. This tool does not use declaration-prefix heuristics.

AST search uses fixed read-only command arguments inside the selected backend. It supplies an empty private configuration and a clean environment. It cannot load project parser libraries or rewrite source files. The CLI applies its normal file-ignore rules plus exclusions for `.git`, `.agent-work`, `target`, and `node_modules`. Symlink traversal is not enabled.

Before matching, the tool rejects source trees with parser `ERROR` nodes. Invalid patterns, parser warnings, missing executables, unsupported languages, and incomplete command output remain visible failures. Each parser invocation has a 1.5-second deadline and a 48,000-byte visible-output limit. The normalized result budget is 40,000 bytes. Narrow the path if a source tree exceeds these bounds. Cancellation terminates the process group.

## Project command trust

The harness provides a trust gate for project-configured LSP, MCP, check, and extension commands, including MCP HTTP endpoints. Current consumers include LSP, post-edit diagnostics, background checks, and the reviewed stdio and Streamable HTTP MCP host; extension commands remain unimplemented. The gate itself does not start a process or make a network request. Consumers start a process or begin egress only after approval and their own enablement, EXEC, sandbox, cancellation, and network checks pass. Existing shell execution still uses its normal PLAN/EXEC and sandbox rules.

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

The `mcp` and `mcp_http` maps cannot share one file; each trust reader rejects the other transport's fields. HTTP also requires host `web_network: true`, the `mcp` tool, EXEC mode, and a separate exact `mcp__SERVER__TOOL` policy entry. The trust hash approves the endpoint bytes, not network execution. Endpoints must be public HTTPS on port 443 without credentials, with pinned public DNS and same-origin 307/308 redirects. See [MCP transports](mcp.md).

`Config.ProjectCommand` verifies the current file on every lookup. It returns an immutable approved command snapshot with canonical project identity and configuration hash. Changed bytes or a relocated project require a new review. Headless callers receive a denial instead of an interactive trust prompt. Missing approval never starts a process.

Future command consumers must use this gate before automatic project-command startup. They must also enforce execution policy, sandbox limits, cancellation, and network restrictions. An approved hash is not a tool grant. It does not authenticate an executable's contents or authorize a billing change. Project instruction text cannot supply an approval.

## Optional LSP code intelligence

Enable `lsp` in trusted tool configuration and approve an `lsp` command through the project trust gate. No server starts during discovery or tool listing. No server is installed automatically. Model arguments select an approved server name, not an executable or command line.

Use `configuration` for the reviewed project command file. Its default is `.spore/commands.json`. Supply `server`, source `path`, `language`, and `action`. Positions use zero-based line numbers and UTF-16 code units. Positions inside a surrogate pair are rejected.

Supported actions are `definition`, `references`, `hover`, `document_symbols` (`symbols` remains an alias), `diagnostics`, `implementation`, `type_definition`, `signature_help`, `workspace_symbols`, `formatting`, and `rename`. They map to `textDocument/definition`, `textDocument/references`, `textDocument/hover`, `textDocument/documentSymbol`, `textDocument/diagnostic`, `textDocument/implementation`, `textDocument/typeDefinition`, `textDocument/signatureHelp`, `workspace/symbol`, `textDocument/formatting`, and `textDocument/rename`. `workspace_symbols` requires a `query` of 1-256 bytes without control characters. `rename` requires `new_name` of 1-256 bytes without control characters. Supplying `query` or `new_name` for another action is rejected.

`formatting` returns up to 256 text edits with ranges and new text. It never writes the source file. `rename` is a preview only. The client sends `textDocument/rename`, accepts `changes` or `documentChanges` text edits, and returns a single normalized change map keyed by workspace-relative POSIX paths. It never applies the edit map. The preview is bounded to 32 files and 256 edits total. Every target URI must be an absolute `file://` path inside the canonical workspace. Parent traversal, absolute paths outside the workspace, symlink components, non-file targets, mixed `changes` plus `documentChanges`, and file create/rename/delete operations are rejected. Applying a preview remains a separate reviewed `verified_edit` action.

Results are bounded before serialization: 200 locations, 200 document symbols with at most 16 nesting levels, 200 diagnostics, 200 workspace symbols (excess results are omitted and `truncated: true` is returned), 16 signatures with at most 64 parameters each, 1 MiB per edit text, 4 KiB display labels and URIs, a 32,000-byte normalized result, and a 48,000-byte envelope. Oversized or malformed payloads fail closed rather than returning partial rename or formatting edits. Control characters in hover, signature, symbol, and diagnostic display text are replaced; edit text is returned verbatim because it is never applied.

Each execution environment keeps one bounded language server per workspace and command for sequential requests. The first request sends current disk text through `textDocument/didOpen`; later requests send current text through `textDocument/didChange`. The host never reuses a stale editor buffer. An idle server closes after 30 seconds, and environment shutdown closes every server. If a server exits unexpectedly, the host reports its stderr and a warning on the next request and starts one fresh server. Each execution environment permits one active LSP operation. Busy requests fail explicitly. A request has a three-second deadline, including startup. Servers that require longer startup are not supported by this fixed deadline.

The client supports LSP 3.17 framing, initialization, document requests, pull diagnostics, and push diagnostics. It does not accept server-initiated edits or command execution. Frames, notification counts, total response bytes, source bytes, and final results have explicit limits. Cancellation terminates the server process group. Parser, transport, and startup failures remain errors. Bounded server stderr remains available with the result or failure.

Unsupported actions remain explicit: call hierarchy, code actions, code lens, inlay hints, semantic tokens, range formatting, change annotations, and applying or resource operations of workspace edits. A language server can still run builds or mutate files inside its own sandbox; the preview guarantee applies to edits returned by this client, which are never applied by Spore.

A language server can run builds or mutate files. Therefore `lsp` is not classified as a read-only tool for authorization. PLAN denies startup under the current policy. EXEC and explicit tool enablement are required. Trust approval alone does not grant execution. Bubblewrap still restricts filesystem access and network use. The approved executable and its dependencies must be available inside that backend.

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

`jobs` and `service` are enabled in the default and minimal profiles. Both require EXEC and enabled shell execution. The harness binds the active session.

Use `bash` inline for bounded work. Its default deadline is 300,000 ms. An explicit deadline must be 1 through 2,147,483,647 ms. Use `jobs start` for cold builds and work expected to exceed the selected shell deadline.

The `jobs` tool supports `start`, `status`, `output`, `cancel`, and `list`. Start requires a stable `id` and a shell `command`. It waits in the current turn and returns the terminal result with bounded output. There is no `jobs wait` tool action. Do not poll with sleeps, completion files, or process searches.

Jobs use the selected backend and retain cancellation and process-group cleanup. Up to ten jobs can run in one session. Start deadlines default to 600,000 ms and allow up to 86,400,000 ms. Finished records do not consume a running slot. A session retains at most 128 jobs. Repeating the same start ID and inputs returns the existing job. Different inputs for an existing ID fail.

A job ends as `succeeded`, `failed`, `timed_out`, `blocked`, `cancelled`, or `interrupted`. A job that reaches its harness deadline is `timed_out`. A command that exits with code 124 by itself is `failed`. A running job with no output for 300 seconds shows as `stalled`. It returns to `running` when output resumes. The default stop cancels a stalled job after 900 seconds without output. Services are never stalled. A cancel or a deadline sends SIGTERM first, so a process can flush its state. The hard kill follows after at most five seconds. A cancelled job that was listening on a TCP port gets a warning that suggests `service start`.

Output uses a 32,768-byte head-and-tail preview and an 8 MiB per-stream capture limit. Retained output survives restart in owner-only storage under `state_dir/jobs/<session>`. The server saves the start before launch and the outcome before confirmation. A crash marks unfinished jobs interrupted on reopen without replay. Storage failures report uncertain outcomes instead of success.

A user cancel stops the active turn's jobs. Session changes and shutdown stop owned jobs and clean up their process groups. Inspect effects before retrying failed, timed-out, or interrupted work.

## Session-scoped services

Use `service start` for a foreground daemon such as Redis. It returns while the service continues across turns. Services have no job-sized lifetime deadline. A session can run up to five services.

The tool supports `start`, `stop`, `list`, and `output`. Start requires `id` and `command`. Stop accepts one `id`, or `all: true` without an ID. Stop services when they are no longer needed. Session shutdown ends all owned services. Restart does not replay them.

A job can declare `depends_on` with up to eight running job or service IDs. If a dependency fails, times out, or is cancelled, the dependent job becomes blocked. This prevents a test from waiting indefinitely after its database disappears. A successful dependency does not cancel its dependents.

Do not use shell backgrounding as a service substitute. Foreground shell cleanup kills those child processes when the call ends. Preserve unrelated processes and other sessions' services.

## Optional background checks

Enable `checks`, `jobs`, and `bash` explicitly in the trusted host `tools` configuration. The Tools menu does not offer `checks`, but its implementation remains available. Add a `background_checks` map to trusted host configuration. Each named check specifies `configuration`, reviewed `command` name in the `checks` family, explicit relative file `inputs`, and `timeout_ms`. Check names have at most 12 ASCII letters, digits, or hyphens. Limits allow eight checks with 32 input files each. Each input must be a regular file of at most 1 MiB.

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

| Project type | Root markers | Candidate |
| --- | --- | --- |
| Cargo workspace | `Cargo.toml` | `cargo test`; `cargo clippy` only when both `cargo` and `cargo-clippy` are in the sandbox path |
| Node/TypeScript | `package.json`, optional `tsconfig.json` | Only existing `test`, `build`, and `typecheck` scripts through one unambiguous lockfile (`npm`, `pnpm`, `yarn`, or `bun`) |
| Python | `pyproject.toml`, `setup.cfg`, `requirements.txt`, `pytest.ini`, or `tox.ini` | `pytest` only when root tests or pytest configuration exist; no `compileall` fallback |
| Module workspace | `go.mod` | `go test ./...` |
| Java/Kotlin, Ruby, .NET | `pom.xml`/`build.gradle`, `Gemfile`, root `*.sln`/`*.csproj` | Language detection only; no low-risk automatic checker |

Candidate order follows the table above. Selection caps the list at four and deduplicates names. A missing executable in the managed-shell path (`/usr/local/bin:/usr/bin:/bin`) causes that candidate to be skipped. Detection checks regular root files without following symlinks and does not traverse project directories. Auto-check status fingerprints a bounded, sorted set of language-relevant workspace files (at most 64) through the execution environment, so edits change the job identity and old results become stale. Paths outside the workspace, symlinks, non-regular files, and inputs over 1 MiB are rejected by the fingerprint operation.

Node script bodies are never interpolated into a shell command. The command is built only from a fixed manager name, `run`, and an allowlisted script name. Before any Node candidate is selectable, `package.json` must match an exact reviewed hash in the host `project_trust` list, using the same configuration file identity as other trusted project commands. A changed, missing, symlinked, or oversized `package.json` is skipped. Trusting the file does not grant execution authority: EXEC, `checks`, `jobs`, `bash`, managed-job limits, and sandbox policy still apply.

Detected checkers are intentionally not post-edit hooks. Running project tests on every edit is surprising, expensive, and outside the explicit background-check contract. Configure `background_checks` to opt into post-edit scheduling; detected checkers are run explicitly with the `checks` tool and keep the existing baseline/classification behavior. Command length is bounded to 128 bytes, timeouts to 60–90 seconds per candidate, and job output retains the existing managed-job truncation limits.

## Verification

Run the portable tests without a sandbox installation:

```text
make test-go
```

Run the separate Linux isolation gate:

```text
go test -tags grammar_subset,grammar_subset_bash ./internal/sandbox
```

The isolation gate must fail if Bubblewrap is absent or namespaces are unavailable. Do not count portable tests as evidence of OS isolation.

The AST integration gate also requires host-installed ast-grep 0.44.1:

```text
go test -tags grammar_subset,grammar_subset_bash -run AST ./internal/sandbox
```

This gate verifies parser matching, invalid patterns, malformed source, project-config isolation, result bounds, and confinement with none and Bubblewrap. It must fail when the parser backend is unavailable.
