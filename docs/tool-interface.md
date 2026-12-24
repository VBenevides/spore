# Shared core tool interface

`spore-regular` is a functional superset of the four core tools in `spore-slim`.
Both accept the same core calls. Regular keeps native search, managed jobs and
services, tool discovery, optional delegation, and its richer editing and reading
features. Permissions and tool allowlists can restrict either preset.

This is a shared Spore tool convention, not a new provider protocol or an MCP
standard. It uses the existing provider tool-calling APIs. The pinned Pi reference
contract remains unchanged.

## Common calls

```json
{"path":"src/main.rs","offset":1,"limit":100}
```

`read` uses one-based line offsets. The default text-read limit is 2,000 lines.
Larger requested limits are capped at 2,000. The 50 KiB output cap can shorten a
read further. Continue with `offset` and `limit` until the required content is
visible. Only complete displayed UTF-8 lines authorize later edits. Regular also
reads supported documents and directories. Those views do not authorize source
edits.

```json
{"command":"cargo test --locked","timeout":120}
```

`bash.timeout` is a positive whole number of seconds. Omitting it keeps the host's
300-second default. The host's maximum timeout, cancellation, process policy,
permissions, and retained output captures still apply. Regular's `timeout_ms`
extension preserves millisecond precision. Supply only one timeout field, even
when the values would agree. Regular also supports `reduce_output`.

```json
{"path":"src/main.rs","edits":[{"oldText":"old text","newText":"new text"}]}
```

`edit` takes exact, unique, non-overlapping replacements. Read the complete match
first. The host checks the file version and authorized ranges before writing.
An empty `oldText` is valid only for a verified empty file. Multiple disjoint
replacements on one file belong in the same `edits` array.

```json
{"path":"new-file.txt","content":"Complete file contents.\n"}
```

`write` creates or replaces a complete UTF-8 file under the existing host rules.
It is not an exact-edit operation.

In slim, a successful `write` records a read receipt for the text that the model
supplied. The receipt covers the whole file, so the next `edit` of that file does
not need a `read`. The receipt carries the SHA-256 version of the written bytes.
An external change makes it stale. A file over 50 KiB or 2,000 lines, or a file
with a NUL byte, records no receipt and needs a real `read`. An `edit` consumes
the receipt as it does any other. Regular reads the file internally when no
receipt exists.

## Regular extensions and legacy calls

Regular additionally accepts a preflighted multi-file edit:

```json
{"files":[{"path":"a.txt","edits":[{"oldText":"one","newText":"ONE"}]},{"path":"b.txt","edits":[{"oldText":"two","newText":"TWO"}]}]}
```

The existing 16-file / 64-hunk limits apply. Writes are ordered, not an atomic
transaction. Regular's native search accepts `query` or up to 16 `queries`,
`include`/`exclude` globs, 0–20 context lines, and `files_only`; results report
an explicit outcome and skipped denial, unreadable, binary, and symlink counts.
Regular keeps its versioned output headers, displayed edit previews, search
results, capture references, and execution status. The common interface does
not require byte-identical output: slim keeps its own text formatting.
Displayed regular edit previews can authorize follow-up edits. A hidden slim
preview cannot grant new read rights.

Legacy `old_text` / `new_text` single edits and snake_case batch entries remain
accepted for existing clients and conversation history. New schemas advertise
`edits[].oldText` / `newText`. Supplying both spellings for the same field is an
error, not an instruction to choose one. Unknown fields remain errors and are
never silently removed by the compatibility adapter.

Slim schema or output overrides affect only the four shared tools. Regular's
other tools retain native interfaces and remain available. Delegation does not
need to be disabled for this combination. Selecting slim **tool implementations**
still selects the four-tool subset.

## Context management

Both presets already share live compaction thresholds and measured usage
accounting. This interface change does not replace regular's pruning, checkpoint
validation, preserved user messages, or context recovery with slim's algorithm.
See [context management](context.md) and [backend composition](native-backends.md).
