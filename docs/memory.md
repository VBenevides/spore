# Memory use

This page describes how the server holds a session journal in memory and how to measure the result.
It describes the behavior of version 0.1.3.

## Scope

The server keeps the records of the active session in memory. A long session can hold many records that the model can no longer see.
Version 0.1.3 reduces the memory cost of those records. It does not change what the model receives.

## How the server holds a journal

| Area | Behavior | Source |
| --- | --- | --- |
| Journal read | The server parses one line at a time with a bounded buffer. It does not hold the whole file next to the parsed records. | [journal](../crates/spore-harness/src/sessions.rs) |
| Archived records | A journal of 1 MiB or more with a context checkpoint loads the records before `active_from` as small stubs. Smaller journals load completely. | [archive loader](../crates/spore-harness/src/sessions/archive.rs) |
| Original text | The original records stay on disk. A page, a branch, a favorite, or a context reset reads them back by byte offset. | [archive loader](../crates/spore-harness/src/sessions/archive.rs) |
| Stub safety | A stub carries `archived_stub`. The journal writer refuses a stub, and a branch copies the full original records. | [journal](../crates/spore-harness/src/sessions.rs) |
| History cache | The cache keeps the record count and the page list. A display read during a turn reads the confirmed records from disk. | [history cache](../crates/spore-server/src/history.rs) |
| Page reads | A page read lends the application records instead of copying the list. | [server](../crates/spore-server/src/lib.rs) |
| Idle journals | Cleanup, trash, and restore take the writer lock and read the first line only. Pruning streams the journal once and rewrites only a journal that needs it. | [storage policy](../crates/spore-harness/src/storage.rs) |

A stub keeps the role, the record identity, the tool-call pairing, the user text, the usage, and the control records.
These fields feed page metadata, checkpoint validation, and usage totals.

## Returning free pages

The glibc allocator keeps freed pages in its own free lists. The resident set can stay high after the live set shrinks.
On Linux builds that use glibc, the server calls `malloc_trim` at these points:

1. After the application finishes opening, before the first turn.
2. After a session switch.
3. After a turn ends.
4. After a compaction outcome is published.
5. After a page read from disk. This trim runs at most once in five seconds.

The trim after a page read does not run while a turn or a compaction owns the buffers.
Other allocators and targets reclaim memory on their own. The server makes no trim call there.

## Measure with `/stats`

`/stats` asks the server for a memory report. The TUI adds the report to the transcript as a command block and opens it in a scrollable overlay.
A one-line summary appears in the notice strip above the composer.
Every value comes from `/proc`, the allocator counters, or the journal on disk. The server never estimates the RSS.
The `spore-tui` row shows `unavailable` when the parent process cannot be read. Other rows are omitted when their value is zero.

| Row | Meaning |
| --- | --- |
| `spore-server` | Resident set size (RSS) of the server process and the share held by retained records. |
| `spore-tui` | RSS of the parent process. |
| `journal on disk` | Size of the active journal and its record count. |
| `parsed records` | A lower-bound estimate of the memory for the parsed records, and their serialized size. |
| Record kinds | Serialized bytes for messages, tool output, context checkpoints, reasoning, usage, and other records. |
| `resident growth at load` | The RSS difference between two moments of the journal load. |
| `peak resident size` | The kernel high-water mark (`VmHWM`). It never falls. |
| `runtime, allocator, and free pages` | The RSS that the rows above do not explain. |
| `live heap` and `free heap kept by the allocator` | Allocator totals. A large free heap means that a trim can return memory. |
| `pages` | The page count of the active session. |

Read the report in this order:

1. Compare `spore-server` with the `peak resident size`. A large gap means that memory was released.
2. Check `free heap kept by the allocator`. A large value is not a live leak.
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
