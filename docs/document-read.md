# Document reads

The harness extracts Markdown from supported documents through an isolated parser worker in [`internal/documents`](../internal/documents).
Run its tests with `go test ./internal/documents`.
The parser-selection record below describes the reference implementation, not the current dependency graph.

## Contract

`read(path, offset, limit)` returns extracted Markdown for PDF, DOCX, and supported spreadsheets.
Supported spreadsheet extensions are XLS, XLSX, XLSM, XLSB, XLA, XLAM, and ODS.
Ordinary UTF-8 files and directories keep their current behavior.
The tool does not create Markdown files or modify source documents.

### Detection

Classify the opened bytes, not only the filename.
A PDF starts with `%PDF-`. An Office ZIP contains its required format parts.
An XLS or XLA uses the compound-file signature and a workbook stream.
Use container contents to distinguish DOCX, XLSX-family, XLSB, and ODS packages.
Reject conflicting container types, duplicate members, and missing required parts.
A recognized signature takes precedence over a misleading extension.
Report a warning when a supported extension disagrees with the detected format.
Reject a supported document extension with incompatible bytes instead of treating it as editable text.
Unrelated ZIP and compound files are not supported documents.

### Output and pagination

Begin document responses with `Document-Format`, `Source-SHA256`, and `Extracted-Range` metadata.
Never emit `Version` or `Read-Range` receipt headers for documents.
Count extracted Markdown lines from 1 for `offset`, `limit`, and range metadata, without printing a numeric prefix on each line.
When a window starts inside a section or table, repeat its heading and table header as context.
Repeated context does not change extracted offsets or consume the requested line count.
Require a positive offset and a limit from 1 through 2000.
Keep the 50-KiB visible-output limit and valid UTF-8 boundaries.
Include continuation information when more extracted content exists.
Split oversized prose at character boundaries so pagination cannot stall on a long line.
Keep Markdown table rows intact. Split long cell values into labeled continuation rows.
An offset beyond the extracted range returns an empty window, not an extraction failure.
An empty document reports no extractable text. It does not report a parser failure.
Repeated reads of identical bytes produce identical lines and references.
Hash the same input snapshot that the parser receives. See [extraction cache](#extraction-cache) for bounded reuse.

PDF output groups text under `--- Page 1 ---`, `--- Page 2 ---`, and subsequent page headings.
Do not repeat page references on individual text lines. Follow the parser's content order.
Do not claim exact column, table, or visual layout fidelity.
Image-only pages report no extractable text. Do not run OCR or another PDF backend.
Encrypted, malformed, and unsupported documents return bounded format errors.
Do not include raw parser errors or document content in diagnostics.

Spreadsheet output labels every sheet with its name and visibility.
Keep visible, hidden, and veryHidden sheets in workbook order.
Label unavailable metadata explicitly instead of guessing.
Render worksheet data as Markdown tables, with a `Row` column and Excel column letters to preserve source coordinates.
Keep source row 1 as data instead of assuming that every workbook has a header row.
Split wide tables into bands of up to eight columns. Include only populated rows in each band.
Do not expand empty rectangular ranges. Display values directly, with explicit formulas, caches, errors, and date metadata where applicable.
Escape embedded tabs, newlines, HTML, and Markdown table delimiters.
Show formulas separately from cached values. Never recalculate or refresh external data.
Use locale-independent numbers and preserve the workbook's date system.
A worksheet-free add-in reports no worksheets. Do not execute VBA or macros.

DOCX output groups reported pages under `--- Page N ---`, without per-line paragraph or page prefixes.
Without reliable page boundaries, use `--- Section N ---` and a pagination warning instead of inventing page numbers.
Preserve paragraph and table order, including text boxes.
Include headers, footers, footnotes, endnotes, comments, insertions, and deletions.
Use explicit breaks and stored page markers as reported boundaries, not rendered pagination.
Repeat applicable headers at identified boundaries. Preserve first, even, and inherited section variants.
When boundaries are unavailable or unreliable, label headers and footers by section with a pagination warning.
Append notes, comments, and revisions in labeled end sections with anchors and available metadata.
Preserve duplicate identifiers as distinct entries. Do not silently drop textual parts.
Images and embedded objects remain inert. Do not decode image previews.

## Current parsers

PDF object loading uses `pdfcpu`, pinned in [`go.mod`](../go.mod).
The harness implements text extraction and spreadsheet decoding in [`internal/documents`](../internal/documents).
DOCX, XLSX, and ODS use bounded ZIP/XML readers. XLS and XLSB use their binary format readers.
The [worker](../internal/documents/worker.go) runs parsers in cancellable child processes.

## Reference parser selection

This section records library choices from the original implementation.
Its dependency versions and commands do not apply to current builds.

Select `lopdf = 0.48.0` for PDF and `calamine = 0.40.0` for spreadsheets.
Pin exact releases in the implementation manifest and lockfile.
Both published manifests declare MIT. Calamine declares a minimum toolchain version of 1.89.
PDF extraction uses the public page text API and turns a page error into a whole-document failure.
Calamine disables default features, date conversion, and picture extraction.
Its published manifest uses quick-xml 0.42 and ZIP 9.1.
XLS and ODS load all sheets eagerly, which requires process-level containment.
The pinned dependency graph passed `cargo +1.89.0 check -p spore-documents --locked` on Linux x86_64.
Inspection of resolved Linux dependency metadata found no declared toolchain requirement above 1.89.
Licenses include MIT, Apache-2.0, BSD-3-Clause, Unicode-3.0, Zlib, and permissive alternatives.
Preserve each dependency's license notices when distributing binaries. Other targets require separate verification.

Do not adopt `docx-rs = 0.4.22` as the complete text extractor.
Inspection of its published `src/reader/read_docx.rs` found no footnote or endnote loading.
It also discards header and footer read errors through `filter_map`.
The release exposes image-preview options, but those options do not resolve textual coverage gaps.
Use a bounded ZIP and XML reader for DOCX textual parts instead.
Reuse the ZIP and XML dependency families required by Calamine where possible.
Synthetic DOCX packages verify textual parts, section headers, page markers, notes, comments, and revisions through the parser worker.

Sources:

- https://crates.io/api/v1/crates/lopdf/0.48.0/download
- https://crates.io/api/v1/crates/calamine/0.40.0/download
- https://crates.io/api/v1/crates/docx-rs/0.4.22/download
- https://github.com/tafia/calamine

## Security and execution

Authorize and open a regular file before parsing. Preserve path and symlink controls.
Keep one coherent input snapshot, even if the path changes during extraction.
Run parsers in cancellable child processes inside the selected execution boundary.
Do not fall back to host parsing when a sandbox or worker fails.
Permit at most two parser workers and enforce a 30-second deadline.
Bound document input to 64 MiB.
Bound expanded Office data to 256 MiB total.
For ZIP containers, permit at most 10000 members and 32 MiB per expanded member.
Validate actual expansion, not only declared sizes.
Reject traversal names, symlinks, duplicate names, ambiguous parts, DTDs, and external entities.
Never fetch external relationships or run embedded code.
Terminate stalled, cancelled, or over-budget workers and remove private temporary files.
On Linux, apply a 1-GiB worker data-segment limit and a lower runtime memory target before parsing.
Disable core dumps and file output. Start document workers before the async runtime or host credentials load.
Direct execution reserves parser capacity before loading full document bytes.
Sandbox execution reserves host capacity before read-worker launch because classification occurs inside the sandbox.
This conservative scheduling also queues sandbox text reads when both parser slots are occupied.
Text input limits, pagination, and receipt rules stay unchanged.
Do not change ordinary UTF-8 input limits.

Document output grants no verified-edit receipt, including internal edit recovery reads.
Extracted text that resembles receipt headers cannot authorize an edit.
A previous text receipt cannot authorize editing replacement document bytes.
Explicit whole-file `write` retains its independent authorization rules.

## Acceptance map

| Item and case | Required evidence |
|---|---|
| DOC-01 E1 | Existing text and directory behavior remains unchanged by this contract. Run those suites during integration. |
| DOC-01 E2 | Detection rules cover signatures, conflicting extensions, ambiguous containers, and missing parts. Add detection fixtures. |
| DOC-01 E3 | Empty extraction and out-of-range offsets have distinct, documented results. Add pagination fixtures. |
| DOC-01 E4 | Keep existing validation and preview limits. Add limit and continuation boundary fixtures. |
| DOC-01 E5 | Published manifests and resolved Linux license metadata inspected. The pinned reference graph passed the toolchain 1.89 check. |
| DOC-01 E6 | Use one byte snapshot, deterministic references, and no extraction cache. Add repeated-read and mutation tests. |
| DOC-01 E7 | Return Markdown only. Add source-hash and no-created-file assertions during integration. |

## Integration checks

`spore-server` and `spore-worker` support the internal `--document-worker` entry point.
Custom hosts must pass a worker-capable executable to `select_backend_with_worker`.
A missing worker returns an error. It does not enable in-process parsing.

The reference integration suite covered all nine extensions through direct execution, real Bubblewrap, and Docker with the local `python:3.14-slim` image.
Run it with `cargo test -p spore-policy --test documents --features sandbox-tests --locked`.
Run parser and receipt regressions with `cargo test -p spore-documents -p spore-policy -p spore-tools --locked`.
Other operating systems and unavailable container runtimes require separate verification.

## Extraction cache

A later page of an unchanged document reuses the extracted text. The entry is
keyed by the source hash and the filename extension, so a changed file is parsed
again. Failed extractions are not stored. One environment keeps at most 32 MiB in
a private temporary directory, evicts the least recently used entries, and does
not store an extraction above 8 MiB. Under bubblewrap only read operations mount
the directory. Container backends parse the source for every page.
