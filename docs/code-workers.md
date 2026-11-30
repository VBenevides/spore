# Code workers

A code worker is an optional persistent runtime. It keeps state between tool calls while it stays
inside the selected sandbox. Enable it with `code_worker` in `tools`.

## Contract

- One worker is one process. The state of that process survives between calls. Variables, functions,
  imported modules, and the current directory stay live.
- Two runtimes are offered: `sh` and `python`. No other runtime name is accepted. The runtime of a
  live worker cannot change. Reset the worker first.
- The runtime starts inside the selected backend. With `bubblewrap`, the runtime process is a direct
  child of `bwrap`, inside the same namespaces, the same read-only binds, and the same workspace
  bind as a one-shot command. The runtime cannot leave those roots.
- The `docker` and `podman` backends refuse a code worker at start. A container runs one command for
  one operation, so it cannot host a live runtime. The refusal is visible. It never falls back to a
  weaker backend.
- A worker name selects one runtime. Names are 1 to 32 characters of lowercase letters, digits,
  underscores, or dashes. At most 8 workers may be live at once. Names are scoped to the active
  conversation. Valid session switches and application shutdown cancel and await all workers.
- A live worker retains a permit from the same execution-environment ledger as ordinary operations.
  It releases the permit on shutdown or drop. It does not have a separate worker-only allowance.

## Bounds

Each request is refused before the runtime sees it when it breaks a bound.

| Bound | Value |
| --- | --- |
| Code size | 1 to 65 536 bytes, no carriage returns |
| Output | 256 KiB of standard output, then the worker stops and reports `truncated` |
| Error output | 64 KiB, captured separately |
| Time | 1 to 3 600 000 milliseconds |
| Requests | one at a time per worker |

A request that reaches its deadline, or a caller that cancels, kills and reaps the runtime. The
worker is then stopped, and later requests fail until the caller resets the worker.

## Failure reporting

A runtime that exits ends the request with an error that gives the exit status and the captured
error output. The tool never reports a partial line as success. When the runtime writes a prompt or
a traceback, the prompt text is removed from the error stream.

## Tools

```text
code_worker {"action":"run","worker":"main","runtime":"python","code":"value = 7"}
code_worker {"action":"run","worker":"main","code":"print(value)"}
code_worker {"action":"reset","worker":"main"}
code_worker {"action":"status","worker":"main"}
```

`run` returns the worker name, the runtime, standard output, standard error, and the truncation
flag. `reset` stops the runtime and discards its state. `status` reports whether a worker name is
live. The tool is never read-only, so ASK mode asks for approval and ACT mode runs it.

## Verification

`crates/spore-policy/tests/sessions.rs` covers state reuse, a clean state after reset, an exit, a
deadline, cancellation, every bound, and the sandboxed path. The sandboxed test proves that a
sandboxed worker keeps a Python variable between two requests, that it writes into the workspace
bind, and that it cannot read or write a host path. `crates/spore-harness/tests/workers.rs` covers
the tool, separate names, an invalid name, an unsupported runtime, a runtime swap, and status.

Not verified: a real long-lived session under `docker`, because that backend refuses the feature by
design, and a graphical editor session that polls a worker.

## Backend requirement

A code worker needs a sandbox. The `none` backend refuses a worker start unless the profile sets
`allow_unsandboxed`. The refusal is visible and never falls back to another backend.
