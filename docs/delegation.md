# Agent delegation

Delegation runs child agents in private workspace copies. It is off by default. Children use the selected backend, including explicitly selected `none`. The main agent remains the orchestrator; `max_subagents` limits additional, concurrent children, not the main agent.

## Configure

```text
spore-tui --max-subagents 2
spore-tui --no-delegate
```

The server accepts the same flags. Configuration files use `delegation_enabled` and `max_subagents`. Delegation is disabled by default; `--delegate` or `delegation_enabled: true` enables it, and a saved value wins over the default. The default limit is 2; the accepted range is 1–8. Both settings are available in `/settings` and take effect once the server restarts.

With `--backend none --delegate`, children run with host-user privileges and no filesystem or network isolation. A private workspace copy prevents automatic merging, but it is not a security sandbox. Sandboxed configurations still require runtime filesystem and network isolation. Unsupported sandbox limits remain errors. No backend failure falls back to `none`.

## Orchestrator and event pool

When enabled, the system prompt tells the main agent to split independent work into focused tasks, assign relevant context and acceptance checks, start independent children before waiting, and verify their work before declaring completion.

The `delegate` tool provides these actions:

| Action | Arguments | Result |
| --- | --- | --- |
| `spawn` | `task` | New agent ID, or an admission error |
| `status` | none | Retained agent statuses |
| `wait` | optional `timeout_ms` | Pending terminal events, delivered once in the running pool |
| `cancel` | `id` | Requests cancellation |
| `inspect` | `id` | Completion report and changed paths/digests |
| `read` | `id`, `path` | Bounded changed-file contents, labeled untrusted |
| `apply` | `id` | Explicit conflict-checked apply after inspection |
| `discard` | `id` | Removes a finished workspace and releases a record slot |

`wait` uses completion notifications, not a polling loop. It defaults to 1000 ms and accepts 0–30 000 ms. Children can continue while the main agent does other work. A completion does not start an autonomous future conversation turn: the orchestrator must call `wait` or `status` during a turn.

A `completed` event means execution finished, not that the work is correct. The orchestrator must inspect changes, compare changed-file contents with the parent, assess the reported checks, explicitly apply accepted work, and run checks in the main workspace. Output is never merged automatically. Failed and cancelled children cannot apply. Apply refuses parent conflicts and repeat application. As with the underlying [workspace helper](subagents.md), multi-file apply is not a transaction and can leave partial changes on an I/O failure or crash.

## Context and authority

Each child has a fresh conversation, context manager, private journal, workspace copy, and execution environment. It receives the supplied task and trusted configured instructions, not the parent's conversation history. Copies honor local ignore rules, skip `target`, `node_modules`, and `.agent-work` directories, and exclude symbolic links and known secret paths. Nonignored uncommitted source files are included. The limits remain 2000 files and 64 MiB. Generated directories are also excluded from change inspection and apply. These exclusions do not prove the workspace contains no secrets.

Children use the currently selected provider and billing route. Concurrent children can incur additional provider usage; no separate token or monetary budget is introduced. They inherit ASK/ACT policy and only the parent's enabled basic tools. They have no recursive delegation, login, interactive approval, worker, browser, MCP, or administrative tools. ASK children cannot mutate files or run unrestricted commands. Provider credentials remain in the host provider, not in tool environments.

The main environment owns its persistent-worker quota ledger. Each child has a separate environment with the configured per-environment limits; `max_subagents` bounds their concurrency. It is not a machine-wide aggregate process, memory, or spending quota.

## Bounds and lifecycle

There are at most 32 retained records per pool. Discard obsolete records to admit more work. Tasks are limited to 32 KiB. Completion output is limited to 4096 characters and reports truncation; changed-file reads return at most 64 KiB with a truncation flag. Children use the ordinary agent step bound and a 120-second asynchronous startup/execution budget. Workspace preparation is file/byte bounded and awaited; filesystem stalls are not a hard wall-clock guarantee.

Cancelling the parent turn cancels and awaits outstanding children while retaining their events. Valid session switches cancel and await children, then clear the live pool. Application shutdown also cancels and awaits them and closes admission. Copies and evidence remain available for host inspection after shutdown or a session switch.

Private intent/outcome records live at `state_dir/delegation/<session>/<agent>.json`, with each child's journal at the adjacent `.jsonl` path. Success is published only after its outcome record is persisted. A restarted application does not import or replay old children or apply their changes. A crash can leave a `running` record with an uncertain outcome; inspect the retained evidence rather than assuming success or retrying effects automatically. There is no dedicated TUI agent panel.

## Verification

Offline tests are in `crates/spore-harness/tests/delegation.rs` and `delegation_settings.rs`. They cover independent contexts/copies, concurrent admission, completion events, cancellation, session changes, failures, inherited ASK restrictions, explicit apply and conflicts, record limits, failed intent persistence, settings, and rejection of sandbox configurations backed by unisolated environments. Real `none` execution and artifact-heavy workspace regression tests run offline. The filesystem adapter is a test fixture, not proof of real sandbox isolation or live-provider delegation.

A separate live Bubblewrap smoke test requires Linux namespaces, `bwrap`, and the worker binary:

```sh
cargo build --offline -p spore-policy --bin spore-worker
SPORE_TEST_WORKER="$PWD/target/debug/spore-worker" cargo test --offline -p spore-harness --test delegation real_bubblewrap_subagent -- --ignored --nocapture
```

This test uses a synthetic model, checks child writes before explicit apply, and fails on unavailable sandbox execution. It is ignored in the default suite because host namespace support is required.
