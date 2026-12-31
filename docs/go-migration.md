# Harness migration development notes

Spore is an AI coding harness. `make build` and `make install` use the current implementation.
The legacy workspace is not part of this tree.
Tests retain captured fixtures, pinned asset hashes, and the bundled skill inventory.
Optional oracle checks still require an explicitly supplied reference helper.
This page records migration differences and the limits of component checks.

## Retained regression coverage

The release keeps the existing unit, integration, protocol, browser-helper, and Python test suites.
Captured reference data remains under `internal/*/testdata` and `tests/fixtures/parity`.

The following checks no longer need the legacy source tree:

- [`pi_test.go`](../internal/agent/pi_test.go) pins the embedded Pi contract hash.
- [`templates_test.go`](../internal/harness/templates_test.go) pins both request template hashes.
- [`core_test.go`](../internal/models/core_test.go) pins all three catalog hashes.
- [`embed_test.go`](../skills/embed_test.go) compares the embedded skills with the captured inventory in [`bundle.txt`](../skills/testdata/bundle.txt).
- [`lsp_test.go`](../internal/harness/lsp_test.go) uses the retained [advanced fixture](../tests/fixtures/lsp_advanced.py).
- [`settings_durability_test.go`](../internal/harness/settings_durability_test.go) retains directory-failure, private-directory, and rejected-revision checks.

Missing pinned inputs fail these checks rather than skip them.
Optional external oracle helpers remain optional. Passing the retained suite does not establish exhaustive migration parity.

## Context identity and cache prefixes

The native manifest intentionally changes source identity:

- `host_source_schema` is `spore-go-host-source-v1`.
- `host_source_sha256` hashes embedded harness sources and the embedded Pi contract.
  `host_source_inputs` lists the exact inputs. Tests do not affect this hash.
- Inputs use sorted paths and length-framed path/content pairs. This is a
  different hash domain from the reference source concatenation.
- Slim manifests report `go-pi-v1`, current runtime descriptions, and native provider
  projections. The Pi contract version and its upstream source identity remain
  the embedded contract values.

These changes invalidate source-dependent projection identities from the reference implementation.
A caller must not relabel a reference projection as a current projection. Durable journal
history remains the recovery source. Server/application integration must use the
manifest when constructing the restored projection identity.

Ordinary regular prompt strings do not intentionally change. Optional reference
oracle tests compare full system, child, side, base, and instruction strings for
16 configurations, including overrides, customization, ADHD, and slim instruction
selection and nested ignore rules. The comparison is byte-for-byte for each
string. Another 1,024 generated display-redaction cases match the reference.

Pruning remembers replacements after pressure subsides, so an already-sent
provider prefix does not expand again on the next request. Slim context checks
the original durable prefix before applying a projection, then appends live
messages without changing the journal. Stored reference compaction fixtures compare
summary requests, returned messages, usage, and carried summaries. They include
a 150-interaction session. These are model-request structure checks, not an
end-to-end provider wire or application restore test.

## Intentional safety differences

Attachment caching is scoped by resolved file path, workspace, and source label.
It checks inode/change time as well as size/modification time and revalidates
session directories before reuse. Cached source pointers do not alias callers.
Workspace attachment reads retain default hard path denials and validate the
opened file rather than trusting a prior pathname inspection. Request document
writes use a no-follow directory descriptor and exclusive owner-only files.

Project snapshots do not allocate an unbounded directory listing. A directory
with more than 5,000 entries omits the optional snapshot. An ignore file larger
than 64 KiB or containing more than 4,096 compiled rules also omits the snapshot,
rather than listing paths without applying its rules. Git metadata pointer reads
are capped at 4 KiB. These conservative limits can omit a snapshot that the reference
implementation would produce. Relative Git worktree pointers resolve against their owning
worktree/metadata directories, not the server working directory.

Background summary panics become fixed failed-job errors without exposing panic
text. Summary event drainers close on panic. A cancellation observed after the
provider returns a summary prevents that summary from changing carried context.

## Memory reporting

The harness provides Linux process RSS helpers and requests runtime memory release.
The legacy allocator-specific totals are unavailable. The current `/stats` response does not include peak RSS. Journal heap accounting
remains an estimate, not an allocator measurement. The context and image budgets
remain separate from process memory. Development checks run under the shared
16 GiB limiter.

## Remaining context checks

GO-10 component checks include record-aware compaction against the reference, two durable
checkpoint/reopen cycles, and rejected empty, tool-bearing, or truncated summaries.
Application-level long-session request/restore checks belong to GO-12/13 server
and application integration. Attachment loading and cleanup match the reference
oracle on workspace/session inputs, expiry, byte budgets, and inventory cache
invalidation fixtures. Passing the component tests does not establish full
migration parity.
