//! Library entry point so integration tests and the binary share one code path.

pub mod ao;
pub mod cache;
pub mod cli;
pub mod cost;
pub mod fleet;
pub mod models;
pub mod pricing;
pub mod quota;
pub mod sources;
pub mod status;
pub mod tui;
pub mod usage;

/// Version of the `--json` output. Bump on breaking changes to its shape.
pub const JSON_SCHEMA_VERSION: u32 = 1;
