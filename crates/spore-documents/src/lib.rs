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
