//! Read-only document extraction. See `docs/document-read.md` for the contract.
//!
//! Parsers must run in a supervised worker, never in the host tool process.

/// Maximum source document size, in bytes. Ordinary text reads are unchanged.
pub const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum total expanded Office package size.
pub const MAX_EXPANDED_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum expanded ZIP member size.
pub const MAX_MEMBER_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum number of ZIP members.
pub const MAX_MEMBERS: usize = 10_000;
/// Maximum parser execution time, in seconds.
pub const WORKER_SECONDS: u64 = 30;
/// Maximum concurrent parser workers.
pub const MAX_WORKERS: usize = 2;

pub mod cache;
mod docx;
mod package;
mod pdf;
mod render;
mod spreadsheet;
pub mod worker;
mod xml;

pub use render::{Lines, render};

pub use package::{Format, Package, detect, document_extension, looks_like_document};

/// Stable diagnostics never contain untrusted parser messages or source content.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, thiserror::Error)]
pub enum Error {
    #[error("document input exceeds 64 MiB")]
    InputBudget,
    #[error("document expanded data exceeds 256 MiB")]
    ExpansionBudget,
    #[error("document ZIP member exceeds 32 MiB")]
    MemberBudget,
    #[error("document ZIP member count exceeds 10000")]
    MemberCount,
    #[error("document package is invalid, encrypted, ambiguous, or unsupported")]
    InvalidPackage,
    #[error("document XML is invalid or contains a forbidden DTD or entity")]
    InvalidXml,
    #[error("offset must be positive; limit must be 1..2000")]
    InvalidRange,
    #[error("PDF is encrypted, malformed, or unsupported")]
    InvalidPdf,
    #[error("spreadsheet is encrypted, malformed, or unsupported")]
    InvalidSpreadsheet,
    #[error("DOCX has invalid or missing textual parts or relationships")]
    InvalidDocx,
    #[error("document parser is not available for this format")]
    ParserUnavailable,
    #[error("document parser failed or exceeded its memory budget")]
    WorkerFailed,
    #[error("document parser exceeded its 30-second deadline")]
    Deadline,
    #[error("document read was cancelled")]
    Cancelled,
    #[error("document worker is unavailable")]
    WorkerUnavailable,
    #[error("document worker output exceeds its budget")]
    OutputBudget,
}

/// Validate a size before allocating its contents. Equality is allowed.
pub fn check_input_size(bytes: u64) -> Result<(), Error> {
    if bytes > MAX_INPUT_BYTES {
        Err(Error::InputBudget)
    } else {
        Ok(())
    }
}
