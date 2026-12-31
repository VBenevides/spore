# Original document integration fixtures

`contracts.jsonl` contains 56 reads from the original document integration tests.
The fixtures retain the original inputs and outputs without the original source tree.

Original source paths at capture time, not in the current tree:

- `crates/spore-documents/tests/docx.rs`
- `crates/spore-documents/tests/pdf.rs`
- `crates/spore-documents/tests/spreadsheet.rs`
- `crates/spore-documents/tests/support/mod.rs`

The capture harness ran all 22 original tests and preserved their assertions.
It copied each read's input, path hint, offset, limit, and complete result.
The documents contain synthetic text, formulas, macros, and loopback links.

Twenty-one tests produced these reads.
The remaining PDF test checks cancellation and oversized input before extraction.
Oversized inputs and direct cancellation calls are not stored as fixtures.
`TestDocumentFormatsRejectCancellationAndOversizedInput` covers those admission checks.

`TestOriginalDocumentIntegrationsMatchRust` uses supervised parser workers and compares complete outputs and errors.
It also checks source identity and repeated extraction.
`TestDocumentExternalLinksAndMacrosStayInert` supplies a live loopback server and a fresh execution marker.

The fixtures need no legacy source, reference binary, network service, or external parser at test time.
