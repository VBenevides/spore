# Changelog

All notable changes to Spore are documented here.

## [0.1.5] - 2026-12-31

This release replaces the Rust application with a Go application. It adds browser and desktop control, named OpenAI-compatible endpoints, and one tool for discovery. It also renames the tool modes to PLAN and EXEC and makes more settings editable.

### Breaking Changes

- Replaced `discover_tools` and `resources` with `discover_resources`. Send `type` (`Tool` or `Resource`) with one of `query` or `load`. Saved settings move to the new name, and a tool list without `resources` keeps resource loading off.
- Removed the `url_context` tool. Use `web_search` with one HTTPS URL as the query. Spore ignores the old name in saved settings and does not enable `web_search` in its place.
- Removed the `browser` tool, which needed an adapter of your own. Use `browser_use`.
- Removed the `runtime_contract` tool. Saved settings that name a removed tool still load, and project command files with a `browser` section also load.
- Renamed the ASK and ACT tool modes to PLAN and EXEC. Spore now saves and reports `plan` and `exec`, so update any client that compares the old values. Older releases cannot read the new names.
- Changed the `openai-compatible` route name to `oapi_local` in the footer, model selector, saved configuration, and sessions. Older releases cannot read the new name, so back up the configuration before a downgrade.
- Changed the compatible endpoint login flow to ask for a name first. A client that drives this flow must send the name.
- Replaced the **Permission mode** settings row with **Approval policy**. The `permission_mode` key and the `--permission-mode` flag still load.

### Features

**Modes**
- Added plan files: PLAN mode can create and edit files under `.agent-work/` in the workspace. Shell commands still cannot write, and read-only host inspection permits no write.
- Added the `/mode plan|exec` command values and the `--plan` and `--exec` flags. The `ask` and `act` names still load from commands, flags, configuration, and old sessions.

**Providers**
- Added several OpenAI-compatible endpoints. Each one has a name, a URL, and its own accounts, and shows as `oapi_{name}/model`.
- Added each endpoint to Auth & Models → Providers with its URL, in place of the read-only API endpoint row.

**Settings**
- Added a **Roles** menu in Auth & Models with a new General role. A role can follow General, the current model, a default slot, or a custom model. Roles are saved only and do not change model selection yet.
- Added rows for context pruning, the container image, the API proxy switch, the reasoning trace, and the clean shell environment.
- Added edit controls for auto-resume, compaction reserve tokens, and guard actions.
- Added the guard allow, deny, and protected path lists to the File Permissions menu. Spore asks before it saves a looser value.
- Added rows that show the effective source of each agent backend component.
- Added one form for the name, URL, and key of an OpenAI-compatible endpoint.

**Browser and desktop**
- Added `browser_use`, a headless browser from an optional extension. The model receives a picture of the page after each command except `read`.
- Added screenshots to `browser_use` tool cards in terminals that show images. Spore saves them in `.agent-work/browser-use` and removes them there after 48 hours.
- Added a browser downloads setting, which is off by default.
- Added `computer_use` for Sway and GNOME Wayland. It controls the mouse and keyboard outside the sandbox and stays off by default. For GNOME, run `make gnome-extension`.

**Tools**
- Added direct page reads to `web_search` when the query is one public HTTPS URL.
- Added common argument aliases for core tools, and clearer errors for invalid arguments.
- Added line and byte counts to successful `write` results.
- Added three groups to the tool menu: Core Tools, Expanded Core Tools, and Extra Tools.

**Sandbox and sessions**
- Added a CPU map that limits the CPUs of the server and its child processes.
- Added a saved YOLO choice for each session, which Spore restores on resume.
- Added secret masking for every value in the secret files that tools can read. Spore also hides secrets that appear after startup.

**Terminal**
- Added inline image previews to assistant answers for workspace and current-session images. Use a Markdown image link on its own line. Color terminals use native graphics or half-block previews, and text-only views keep the link.
- Added the input of each call and an output label to tool cards.
- Added installation progress to `/settings` > Extensions.
- Added a warning popup before `/settings` sets approval `off` or a looser guard action.

### Bugfixes

- Fixed execution limit rows that you could edit on a backend that cannot enforce them.
- Fixed a saved job budget that did not apply to the next job.
- Fixed the empty Experimental tab. It now shows the YOLO control.
- Moved maximum scratch disk and tool execution limits to the **Sandbox** tab.
- Added backend and scope labels to the resource limits, and descriptions to four editable rows.
- Removed the script test fixture row from the menu.
- Fixed the `read` tool schema, which some providers rejected.
- Fixed rejected model requests that hid the error text of the provider. The text is limited to 4 KiB, and Spore masks the sent key. Other provider text, such as a part of your prompt, stays visible.
- Fixed model catalog refresh failures that showed no cause.
- Fixed Command Code requests that failed with `session_id_required`.
- Fixed slim chat requests that failed after a change of model provider.
- Fixed redaction of common setting words such as `none`, `false`, and `localhost`.
- Fixed file tools and permission rules for `/workspace` and `/references/N` paths in a sandbox.
- Fixed long foreground output that lost its start.
- Fixed copied code blocks and table borders.
- Fixed a view that moved when output arrived after you scrolled back.
- Confined thumbnail reads to the workspace or current-session image directory, including during background decoding. Rechecked image dimensions before decoding files that changed after layout.
- Fixed a goal start that could put the goal instructions into the composer. Only the server now starts the first goal turn.
- Fixed a session resume that delayed requests while Spore processed many saved job outcomes. Spore now shows one summary, and `/jobs` keeps the details.
- Fixed `browser_use` access to AWS credential services at `fd00:ec2:` addresses. The old rule blocked only the metadata address.
- Fixed ignored failures when Spore closes, removes, or writes files. Spore stops later writes after an uncertain journal or job write.
- Fixed maintenance commands that could use a credential after a failed prompt.

### Other

- Changed `make build`, `make install`, and the release scripts to build static Go binaries without a Rust toolchain. `spore-server` is also the sandbox worker.
- Changed the source identity, so Spore does not reuse context projections that the Rust build cached.
- Reduced repeated work at startup, at history load, during terminal drawing, and in file search.
- Changed journal writes to sync at the end of a turn, and before a tool that can change state.
- Removed `todo`, `delegate`, and `checks` from the tool menu. The sub-agent setting now controls `delegate`.
- Removed `ast_search`, `lsp`, `debugger`, and `code_worker` from the tool menu. A configuration file can still enable these tools, `todo`, and `checks`. A save from the tool menu turns them off.
- Removed the Modules settings row, because this build ships no module. The `modules` configuration key still works.
- Added automatic removal of session images after three days, or above 256 MiB in total.
- Updated `golang.org/x/net` to v0.64.0 to remove the GO-2026-7051 vulnerability.
- Changed the benchmark fake model to require TLS. Pass a certificate path and a private key path after the port.
- Changed the Go lint configuration to report every finding.

## [0.1.4] - 2026-12-24

This release adds sandbox controls, two agent backends, long-running services, document reading, and new providers.

### Features

**Agent and models**
- Added two agent backends: `spore-regular` (default) and `spore-slim`, a lean loop derived from Pi 1.10.0. Choose one with `--agent-backend` or in Settings → AI Capabilities.
- Added the OpenAI-compatible and Command Code providers.
- Added a model catalog that updates between releases, and six OpenCode Go models.
- Added deletion of saved models in the model picker.

**Tools**
- Added `read` support for PDF, DOCX, and spreadsheet files.
- Added `files[]` to `read` and `edit`. An edit returns the changed lines, and a failed match shows the nearest lines.
- Extended `search` with multiple patterns, filters, and context lines, and enabled it in the Default and Minimal profiles.
- Added the `service` tool and the `/services` panel for long-running processes.
- Changed `jobs start` to wait in the turn and return the result. Jobs can depend on other jobs, and a session runs at most 10 at once.
- Added `generate-pdf`, `clean-agent-work`, and `engineering-audit` skills, and optional Typst and Ouro installation.

**Sandbox and security**
- Added a **Sandbox** settings tab and `/sandbox` to choose the backend per session.
- Added hard path denial (`deny_read`, `deny_write`, exceptions) that applies in every approval mode.
- Added extra writable roots, opt-in cloud and Kubernetes credentials, SSH agent forwarding, and `environment.env` values.
- Added a private `/tmp`, CPU and memory limits, and a download folder that cannot run programs.
- Added redaction of sensitive environment and dotenv values in model requests and command output.
- Let ASK mode run shell commands that are proven read-only.
- Added a session-only YOLO switch in the **Experimental** settings tab.

**Sessions and context**
- Changed automatic compaction to run in the background and during long interactions. `/compact` shows progress and can be cancelled.
- Removed the fixed 128000-token compaction cap. The limit now follows the model window.
- Changed a full journal to roll over in the same session. Old message content is removed permanently.
- Added goal pausing and security, performance, architecture, and full analysis templates.
- A prompt cancelled within five seconds, with no reply, is now forgotten.

**Interface**
- Added Ctrl+Y to copy the composer selection, `@` completion for absolute paths, and Home/End on the drawn row.
- Changed Enter to steer the active turn by default.
- Changed `/help` and other panels to open as content-sized overlays.

### Fixes

- Copied wrapped text and table cells without screen line breaks.
- Returned to a higher-priority model route when its quota recovers, and kept the quota display current.
- Kept a pinned model on resume, and moved an unpinned session off a route that no default slot names.
- Listed sessions with a very long first prompt, and kept composer history within the open session.
- Recovered from context limits, transient stops, malformed tool calls, and cut-off summaries, and showed the error for a failed turn.
- Applied a mode switch to the running turn.
- Ended cancelled jobs with SIGTERM before the hard kill, and recovered job capacity at the store limit.
- Hid sensitive arguments in approval notices and masked input in key tracing.
- Opened the `/btw` page before the model answers.
- Fixed settings reset, partial session and tool switches, and pasted text in queued messages.
- Treated `cp -t` destinations as writes and rejected file reads over 64 MiB.
- Mounted the host certificate store in the sandbox.

### Performance

- Reduced prompt size, repeated scans, and interface stalls during disk, network, and image work.

### Breaking Changes

- Delegated agents now share the parent workspace. Use `isolated: true` for a private copy.
- With approvals off, reads outside the workspace and home are now denied.
- The default shell timeout is now 300 seconds.
- Removed automatic job follow-up, the `job_follow_up` command, and `jobs wait`. `automatic_job_response` has no effect.
- Removed `compact_background` and `compact_parallel_prepare` behavior.
- Removed the `review` goal template. Use `full-analysis`.
- Removed the `architecture-review`, `code-analysis`, `spec-planner`, and `spec-solver` skills. Use `engineering-audit`, `todo-planner`, and `todo-solver`.
- Renamed `max_agents` to `max_subagents` (`--max-agents` changes too).
- Protocol clients must handle the `timed_out`, `stalled`, and `blocked` job statuses, the job `kind` field, and the new `verification_evidence` event.

## [0.1.3] - 2026-12-08

This release focuses on performance. It reduces the memory that the server uses to hold session journals.

### Features

- Added `/stats`. It shows the resident size of the server and the TUI, the peak resident size, the journal size, and the parsed records by kind. It also splits the remainder into live heap and free heap, and it opens as a scrollable overlay. A one-line memory summary appears above the composer. Values come from `/proc`, the allocator, and the journal on disk.
- Added soft delete for sessions. `/session delete` moves the current session to a seven-day trash. `/session trash` restores a session. In the `/resume` picker, `X` trashes the selected idle session after a confirmation. Expired trash is removed at startup and by `/storage clean`.
- Ordered `/resume` by the time of the last accepted prompt. Each row shows the local time and the session identity. A journal without a timestamp sorts last.
- Continued authorized work after a job completes. A job records its objective, next step, and expected artifacts at start. The server dispatches one bounded follow-up turn after the current interaction ends. User input, approvals, and questions hold the dispatch. ASK mode holds the follow-up.
- Added **Automatic job response** under Settings → AI Capabilities → Other. When it is off, the server shows one yellow transcript block and sends no model request.
- Added `p`, `r`, and `x` in the jobs panel to pause, resume, or cancel the follow-up of a finished job. A row shows `· waiting` or `· paused`.
- Recorded `job_ack` and `question_ack` in the journal. A resumed session no longer answers the same job completion or question twice.
- Allowed `curl` and `wget` calls that reach only `127.0.0.0/8` or `[::1]` to run without approval in `off` and `lax`. The call must use a literal address, allowlisted options, and no proxy. `strict` and remote targets keep the earlier rule.
- Folded long reasoning blocks like tool details. Ctrl+O or a click expands them.
- Recovered a summary input that exceeds the model context instead of failing the compaction.
- Added the requested read range to the `tool_started` event.

### Bugfixes

- Kept a truncated shell read successful. It no longer records an edit receipt.
- Kept the captured output after a foreground command deadline. The error states that execution stopped and was not retried.
- Kept recovery continuations and summaries out of pages.
- Kept uppercase typing correct under the Kitty keyboard protocol.
- Kept the command menu closed after a history recall. Typing `/` still opens the menu.
- Read the newest prompt time from the journal tail, so long journals no longer report an unknown time.
- Updated `serde_json` to 1.0.157. This fixes RUSTSEC-2026-0649, RUSTSEC-2026-0650, and RUSTSEC-2026-0659.
- Reported a missing declared job artifact as a blocker.
- Added requirement and validation checkpoints to the base prompt.

### Other

- Performance, memory: streamed the journal one line at a time with a bounded buffer. The earlier read held the complete file in memory next to the parsed records.
- Performance, memory: loaded only the non-archived records of a resumed or switched session. Archived records become small stubs, and the original records stay on disk. Pages, branches, favorites, and context resets read the original text back by byte offset. A stub is never written to the journal or sent to the model.
- Performance, memory: stored an archived stub as a flat role and call identity instead of a nested message object. On a 41.3 MB journal with 28,638 records, the resident size after resume fell from 76 MB to 64 MB. Display replies stayed byte-identical.
- Performance, memory: cleaned idle journals, trashed sessions, and pruned archived tool output without parsing the whole journal. Cleanup of an unchanged journal costs no parsed record and no write. A 43 MB journal no longer raises the server start peak to 196 MB. The peak is now 16 MB.
- Performance, memory: shortened an archived tool output only once. A text that was already at the limit was cut again on every start.
- Performance, memory: kept only the record count and the page list in the history cache. A reply during a turn reads the confirmed records from disk.
- Performance, memory: borrowed the application records for page reads and detached questions instead of copying the record list.
- Performance, memory: counted the history size and the tool-call identity without building the text or cloning messages.
- Performance, memory: returned free heap pages to the operating system after startup, a turn, a compaction, and a session switch. Page reads from disk trim at most once in five seconds, and never while a turn or a compaction runs. The trim applies to glibc builds on Linux.
- Added tests for the streamed journal, stub shape, torn tails, corrupt chains, page reads, and the heap use of one page read of a 9 MiB journal.
- Limited the append writer in `a_read_during_an_append_never_sees_a_torn_record` to 16 MiB, so a slow reader cannot pass the 64 MiB session limit.
- Bumped the workspace version to 0.1.3.

## [0.1.2] - 2026-12-04

### Features

- Allowed users to save approval policy changes during read-only host inspection. Agent tools remain read-only, and the guard retains strict enforcement.
- Added `/approval-policy profile`. It shows the stored shell-command history shared by all sessions in the state directory. Every entry records what the `lax` and `strict` policies would decide, including while approvals are off. The history keeps the newest 1,000 commands.
- Added the invoking slash command as a `$ /command arguments` first line in local command-result blocks. Headers persist with the result and use matched request IDs for server replies.
- Added finite-argument completion after spaces, including goal subcommands, built-in and custom template names, supported thinking levels, and API proxy choices. Tab or Enter inserts a choice without executing it.
- Added Git identification settings for agent commits. Name and Email inherit repository-local Git config before global config, and the resolved identity is exported to agent shell commands.
- Compacted a long active turn at complete tool-call groups while keeping every removed user instruction verbatim. Record-level checkpoints restore repeated cuts without replaying applied steering.
- Added `spec-planner` and `spec-solver`. One active set in `.agent-work/spec/` links requirements, acceptance criteria, tasks, and observed evidence. Completed and superseded sets are archived separately.
- Shared one API proxy listener per state directory. Every instance reports the same listener, and any instance can stop it.
- Pinned the API proxy provider and model at enable. Added a fixed proxy reasoning level whose settings choices come from the selected route.
- Added `/api-proxy log` and the `L` and `S` panel keys. The panel keeps the last 30 calls and refreshes every two seconds without moving the scroll position.
- Accepted `response_format` on Chat requests as a bounded JSON instruction. A non-streaming reply that is not JSON fails closed.

### Bugfixes

- Kept automatic notices and composer feedback above the composer instead of adding blue command-output blocks. Clipboard, pasted-image, queue, and side-answer feedback use the transient notice strip.
- Kept hidden login input out of command headers and kept background template-list responses separate from explicit command output.
- Explained that `global-skills` is a source label rather than a filesystem path. New Default tool profiles enable the read-only `resources` tool, and installed global skills load their own reference files with traversal, symlink, permission, size, and inactive-skill checks.

- Resolved unavailable saved reasoning levels to the model's highest supported level instead of failing startup. Stored default routes, launch defaults, restored sessions, model switches, fallback routes, and settings saves now clear the preference when the model has no reasoning plan.
- Reset footer context measurements when users create or switch sessions. Restored sessions show their own context usage.
- Allowed unsandboxed sessions to start when the state directory is inside the workspace, including when the workspace is `$HOME`.
- Restored approval prompts when users switch from `off` to `lax` or `strict` without restarting.
- Added system certificate trust to provider connections alongside bundled roots. Certificate validation remains enabled.
- Failed shell commands now show the failing output line and the exit code as a `failure:` line above the bounded output. A piped command states that pipefail reports the rightmost failing stage, so a filtered or truncated result still names the cause.
- Fixed `lax` allowing protected and outside-workspace reads through `cat`, `head`, `tail`, `grep`, `rg`, `ls`, `wc`, `stat`, `strings`, `readlink`, and the `read`, `search`, and `ast_search` tools. Path rules now run for every read, so `cat .env`, `read .env`, and `cat ~/.ssh/id_rsa` ask.
- Input redirection such as `wc -l < file` is treated as a read instead of a write, so safe redirects run without an approval prompt.
- Reused an exact skill definition already present in active context instead of repeating it. A changed or missing definition loads in full.
- Included `format-commit` and its references with an explicit `/skill:todo-solver` invocation, without extra commit authority.
- Required the `quality` and `review` goal templates to check skill availability and to report a loading failure.
- Named the rejected request field in API proxy errors. Client sampling preferences are now accepted and not forwarded.

### Other

- Added regression coverage for the existing `lax` session default and for preserving explicit `off` and `strict` policies.
- Added regression coverage for shared proxy ownership, pinned routes, streaming logs, reasoning choices, panel polling, and specification workflows.

### Breaking Changes

- Unsandboxed reads can now reach files outside the workspace and normally protected paths, subject to operating system permissions. This does not change sandboxed or forced read-only host inspection rules.
- A running API proxy keeps the provider and model resolved at enable. The route no longer follows session changes, and a second instance cannot start its own listener for the same state directory. Run `/api-proxy disable` then `/api-proxy enable` to apply a new route.
- New context checkpoints include `preserved_users` and record-level boundaries. Older binaries can reject these journals. Upgrade all readers before resuming such sessions, and do not downgrade after record-level compaction.

## [0.1.1] - 2026-11-30

### Features

- Added persistent account priorities with Alt+Up and Alt+Down controls, including reordering during active turns.
- Added keyboard and pointer selection for tool approvals, with visible arguments and Allow once, Always allow, and Deny choices.
- Combined Tools and Execution settings, separated minimal and optional tools, and exposed execution quotas as named fields.
- Added readable object settings and deferred settings application during turns and compaction without changing the active configuration.
- Added 64k, 128k, 256k, and 512k compaction presets, custom values with `k` or `K` suffixes, and a Disabled option.

### Bugfixes

- Preserved queued image attachments and restored them when recalling a follow-up into the composer.
- Preserved idle composer drafts on Escape and kept authentication cancellation separate from active work and compaction.
- Kept image previews separate from command popups so overlays do not hide attached images.
- Displayed all stored accounts after login and filtered model choices to configured providers while retaining the current route.
- Continued interrupted tasks after each quota-driven account move, with cycle detection to stop repeated account use.
- Displayed configuration save errors and refreshed unresolved default model routes after settings saves without replacing valid selections.
- Added explicit OpenAI and Codex cache keys that remain stable across context changes and subscription HTTP-provider rebuilds.
- Reused previously pruned tool results to preserve prompt prefixes when explicit stale-tool limits are enabled.
- Kept unresolved tool calls inspectable and reconcilable after later prompts without replaying tools.

### Other

- Refactored picker rendering and wrapped-link calculations, with regression coverage for repeated wide-character links.
- Expanded tests and documentation for approvals, account priorities, model filtering, queued images, settings, caching, and recovery.
- Aligned Cargo package versions with `VERSION` and added a regression test to detect version drift.
- Corrected Rust and Python formatting, release-test subprocess checks, and the host-inspection fixture location without weakening protected-path rules.

### Breaking Changes

- Delegation is now disabled by default. Set `delegation_enabled: true` or pass `--delegate` to enable sub-agents with an isolated backend.
- Optional tool schemas, including `ask_user_question`, now require discovery by default. Set `defer_optional_tools: false` to advertise enabled schemas eagerly.

## [0.1.0] - 2026-11-30

### Features

- Added a loopback-only API proxy with OpenAI Chat Completions, Responses, and Anthropic Messages endpoints, streaming, tool-call transport, model listing, and token-count estimates.
- Added proxy authentication, request limits, compatibility modes, saved settings, lifecycle commands, and a status panel with copy shortcuts.
- Added detached conversation continuations on one page and restored detached threads after restart without adding them to main context.
- Added session-scoped model selection and pins, seven ordered Default Models slots, quota route notices, and recovery to available primary routes.
- Added automatic goal continuation and pause/resume controls with cumulative token and retry budgets.
- Added the General settings tab with Startup, Storage, and Workspace sections, plus `/storage clean` for immediate cleanup.
- Added session-owned scratch directories and configurable retention for sessions, images, saved jobs, scratch, and archived tool output.
- Added eight-character base62 session names, workspace titles, billing-route provider groups, and filtering of empty sessions.
- Added clipboard image downscaling for oversized attachments and clearer cache-hit and context metrics.
- Created a modular Rust workspace that separates provider, execution, protocol, policy, agent, harness, server and TUI crates.
- Added streaming OpenAI, Anthropic and subscription responses, model discovery with a bounded cache, and multiple stored provider accounts with rotation.
- Added private credential storage, Codex and Pi-compatible Claude OAuth, and accounts under `~/.spore/auth`.
- Defined versioned client commands and events for the headless server and the terminal client.
- Added a JSON-RPC server that owns sessions, snapshots and execution, plus a separate terminal client.
- Added one full-screen page per interaction, with favorites, archive markers, durable page identities and page counts.
- Added a read-only page for a `/btw` side answer, and accepted a trailing `/btw` or a doubled slash before a known command in the input line.
- Added a per-request timer with token counts above the transcript.
- Added a settings window over the transcript with search, typed metadata, editors, section jumps, mouse selection and factory restore.
- Added a width-aware two-row footer, transcript scrolling, queued follow-ups, inline question prompts, native Kitty image attachments and detached `/request` documents.
- Added remote client transport through verified SSH stdio.
- Added deterministic permission modes, exact tool authorization, ASK mode for fixed read-only command forms, and server-owned single-call approval requests.
- Added persisted exact approval grants and an explicit approval policy as a second layer, with `--approval-policy off|lax|strict` for one session.
- Added aggregate and per-operation resource quotas, verified file-version edits, atomic batch edits and a destructive git guard.
- Added Bubblewrap isolation, Docker and Podman worker backends, session-scoped code workers and a bounded sandboxed debug adapter session.
- Added context budgets, interaction archiving with durable checkpoints, pruning of stale tool output, preparation of compaction summaries, and a trigger that compares provider usage with the configured limit.
- Added validated file and shell tools, edit receipts bound to read ranges, code and AST search, durable background jobs and recoverable `cargo test` output reduction.
- Added durable goals and phased tasks, bounded subagents, a bounded stdio MCP host, optional LSP intelligence, post-edit checks, reviewed project instructions and reviewed skills.
- Added optional public HTTPS search, URL context and a bounded browser automation session.
- Added validated reasoning effort controls, streamed provider thinking traces, typed image attachments, model discovery and opt-in pre-stream provider recovery.
- Added native per-request and tool latency events.
- Added capability-aware reasoning, account rotation with secondary model fallback on quota, and tool profiles.
- Added `--version`, man-page help, `--thinking-level`, tools-profile and ADHD launch overrides, and workspace auto-resume.
- Added `make install`, a static musl install, and authentication and request directories in the install layout.

### Bugfixes

- Preserved sessions after provider or task panics and displayed failed-turn reasons and server-exit diagnostics.
- Fixed completion inside command prefixes, history navigation through popups, skill word ranking, inline draft preservation, indentation, and first-line page loading.
- Reduced composer redraw delays and debounced draft saves by 200 ms.
- Retried a stale settings save once after reloading its revision and kept cleared model pins cleared after session resume.
- Stabilized Codex session headers, project snapshots, reduced tool output, and context pruning to preserve prompt-cache reuse.
- Enabled Anthropic and Claude prompt caching and corrected DeepSeek cache-hit accounting.
- Restored routes after quota recovery, refreshed expired subscription credentials before quota reads, and updated footer quota each minute.
- Accepted completed provider streams with a done sentinel and rejected tool-call markup presented as an answer.
- Returned a failure exit code when the benchmark runner fails.
- Held Enter messages until the active turn finished and added Alt+Up recall of queued follow-ups.
- Closed an interrupted tool call instead of refusing the session, and reconciled journals from the normal state directory.
- Counted cached prompt tokens once, and rotated accounts after retry-wrapped quota exhaustion.
- Removed false approval prompts for a write to the null device and for a pattern passed to `grep`.
- Refused sandboxed features on the `none` backend and bounded streams against the worker quota.
- Released verified edit locks despite inherited descriptors, and carried read ranges across a successful edit.
- Reported truncated tool calls clearly and made truncated-read recovery actionable.
- Honored the color preference in the settings window and kept semantic states distinct in reduced color modes.
- Kept modal overlays above page chrome and kept the native greeting behind overlays.
- Kept `ask_user_question` eager and kept idle question cleanup silent.
- Used Parallel and Exa MCP without API keys, and updated `url` past the blob origin overflow advisory.
- Made offline benchmark tooling testable and kept it out of project-wide type checks.

### Other

- Documented API proxy behavior, detached continuations, model routes, goal continuation, and storage controls.
- Split provider payload builders, stream handlers, TUI state and rendering, and benchmark analysis into smaller helpers.
- Expanded regression coverage for proxy security, panic recovery, caching, route selection, detached pages, storage cleanup, and settings navigation.
- Documented permissions, approvals, sandboxing, context, history, browser, code workers, MCP, LSP, skills, models and the TUI.
- Added acceptance workflows, scripted provider and execution fixtures, and offline coding benchmarks.
- Added a local harness comparison suite and offline trace analysis.
- Split the TUI client, command, settings and protocol modules, and shared write and edit preview rendering.
- Adopted a harness-oriented structured prompt and one batch edit per file.
- Cleared lint, security and coverage findings.

### Breaking Changes

- Startup deletes closed sessions untouched for seven days, including favorite pages, and truncates archived tool output to 32 KB.
  Set `session_retention_days` and `archived_tool_limit_kb` to `0` in `config.yml` before startup to disable these defaults.
- `/model` now changes only the current session. Configure Default Models in `/settings` to select routes for new sessions.
- `/send-queue` and `/send-steer` require the first-word position or a double-slash form after prompt text. Add `always` for a session-wide mode change.
- Goals no longer enforce time or turn limits, and the default token budget is 50,000,000. Use `--tokens` for a smaller budget.
- `Workers::new` now takes a shared `ExecutionEnvironment` instead of a backend and profile. Update worker constructors, and handle OpenCode and OpenCodeGo in exhaustive `Kind` matches.
