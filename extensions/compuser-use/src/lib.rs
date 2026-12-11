//! Provider-independent Computer Use contracts. No desktop backend is enabled.
mod contract;
pub mod ids;
mod model;
pub mod policy;
pub mod privacy;
mod schema;
mod validation;
pub mod wire;

pub use contract::*;
pub use model::*;
pub use schema::input_schema;
pub use validation::{ValidatedCall, invoke, invoke_json, validate};

pub const SCHEMA_VERSION: &str = "1.0";
pub const MAX_FRAME_BYTES: usize = 1_048_576;
pub const MAX_ACTIONS: usize = 8;
pub const MAX_TEXT_BYTES: usize = 16_384;
pub const MAX_DEADLINE_MS: u64 = 30_000;

/// A backend must enforce authorization, identity, capabilities, and cleanup.
/// This trait does not grant approval or implement an input route.
pub trait Backend {
    fn call(&mut self, request: &ValidatedCall) -> Result<serde_json::Value, EngineError>;
}
