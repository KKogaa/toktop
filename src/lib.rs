//! toktop as a library: the binary, the integration tests and dependent crates share one code path.
//!
//! [`api`] is the stable, data-only surface for other crates. Build with
//! `default-features = false` to leave out the CLI and dashboard (clap, ratatui, crossterm).

pub mod ao;
pub mod api;
pub mod cache;
#[cfg(feature = "cli")]
pub mod cli;
pub mod cost;
pub mod fleet;
pub mod models;
pub mod pricing;
pub mod quota;
pub mod settings;
pub mod sources;
pub mod status;
#[cfg(feature = "tui")]
pub mod tui;
pub mod usage;

/// Version of the `--json` output. Bump on breaking changes to its shape.
pub const JSON_SCHEMA_VERSION: u32 = 1;
