# Memory use

This page describes session-journal memory in the Spore AI coding harness.
The measurements at the end are historical results from version 0.1.3, not current-build guarantees.

## Scope

The server keeps the records of the active session in memory. A long session can hold many records that the model can no longer see.
Version 0.1.3 reduces the memory cost of those records. It does not change what the model receives.

## How the server holds a journal

| Area | Behavior | Source |
| --- | --- | --- |
| Journal read | The server parses one line at a time with a bounded buffer. It does not hold the whole file next to the parsed records. | [journal](../internal/harness/sessions.go) |
| Archived records | A journal of 1 MiB or more with a context checkpoint loads the records before `active_from` as small stubs. Smaller journals load completely. | [archive loader](../internal/harness/archive.go) |
| Original text | The original records stay on disk. A page, a branch, a favorite, or a context reset reads them back by byte offset. | [archive loader](../internal/harness/archive.go) |
| Stub safety | A stub carries `archived_stub`. The journal writer refuses a stub, and a branch copies the full original records. | [journal](../internal/harness/sessions.go) |
| History cache | The cache keeps the record count and the page list. A display read during a turn reads the confirmed records from disk. | [history cache](../internal/server/history.go) |
| Page reads | A page read lends the application records instead of copying the list. | [server](../internal/server/server.go) |
| Idle journals | Cleanup, trash, and restore take the writer lock and read the first line only. Pruning streams the journal once and rewrites only a journal that needs it. | [storage policy](../internal/harness/storage.go) |

A stub keeps the role, the record identity, the tool-call pairing, the user text, the usage, and the control records.
These fields feed page metadata, checkpoint validation, and usage totals.

## Returning free pages

The server asks the runtime to release free heap pages after the application opens and after a session switch.
A page read can also request release, at most once in five seconds.
The page-read release does not run while a turn or compaction owns the buffers.

[`ReleaseFreeMemory`](../internal/harness/memory.go) calls `debug.FreeOSMemory`.
The runtime also reclaims memory on its own. A release request does not guarantee a fixed RSS reduction.

## Measure with `/stats`

`/stats` asks the server for a memory report. The TUI adds the report to the transcript as a command block and opens it in a scrollable overlay.
A one-line summary appears in the notice strip above the composer.
Process resident sizes come from `/proc`. Journal sizes come from disk, while parsed-record memory is an estimate. The server never estimates the RSS.
The `spore-tui` row shows `unavailable` when the parent process cannot be read. Other rows are omitted when their value is zero.

| Row | Meaning |
| --- | --- |
| `spore-server` | Resident set size (RSS) of the server process and the share held by retained records. |
| `spore-tui` | RSS of the parent process. |
| `journal on disk` | Size of the active journal and its record count. |
| `parsed records` | A lower-bound estimate of the memory for the parsed records, and their serialized size. |
| Record kinds | Serialized bytes for messages, tool output, context checkpoints, reasoning, usage, and other records. |
| `resident growth at load` and `peak resident size` | Legacy optional counters. The current server response omits them. |
| `runtime, allocator, and free pages` | The RSS that the rows above do not explain. |
| `live heap` and `free heap kept by the allocator` | Unavailable in the current server. Zero-valued compatibility fields are not measured heap totals. |
| `pages` | The page count of the active session. |

Read the report in this order:

1. Check the `spore-server` resident size.
2. Compare it with the estimated parsed-record memory.
3. Check the record kinds to find which kind of record dominates the journal.

The protocol command is `stats`. It returns an error when no session is active. See [protocol](protocol.md).

## Measured results

The commit messages of version 0.1.3 record these measurements. They come from one development journal and are not a guarantee.

| Case | Before | After |
| --- | --- | --- |
| Resume of a 41.3 MB journal with 28,638 records | 76 MB resident | 64 MB resident |
| Server start with a 43 MB journal | 196 MB peak | 16 MB peak |
| Resume of a 43 MB journal, earlier loader | 250 MB resident | 127 MB resident |
| One page read of a 9 MiB journal | 10.8 MB heap growth | under 2 MB |

## Limits

- The estimate of parsed records is a lower bound. The `/stats` label says so.
- The saving depends on how much of the journal lies before the latest context checkpoint. A journal with no checkpoint loads completely.
- A journal below 1 MiB loads completely.
- `/stats` reads `/proc`, so it reports RSS on Linux only.

See also [state storage](state.md), [context compaction](context.md), and [terminal commands](tui.md).
