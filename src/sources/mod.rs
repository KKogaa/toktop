//! Data sources: one module per harness, each turning local logs into `UsageEvent`s.

use std::path::PathBuf;

use serde::Serialize;

pub mod agy;
pub mod claude;
pub mod opencode;

use crate::usage::total_by_model;

/// Which coding-agent harness produced a usage event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Harness {
    ClaudeCode,
    Agy,
    Opencode,
}

impl Harness {
    pub const ALL: [Harness; 3] = [Harness::ClaudeCode, Harness::Agy, Harness::Opencode];

    pub fn name(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "claude-code",
            Harness::Agy => "agy",
            Harness::Opencode => "opencode",
        }
    }
}

/// Token totals for one model, as reported in the summary.
#[derive(Debug, Clone, Serialize)]
pub struct ModelUsage {
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

/// Whether a harness's local data was found on this machine, and what it holds.
#[derive(Debug, Clone, Serialize)]
pub struct SourceStatus {
    pub harness: Harness,
    pub status: Status,
    pub paths: Vec<PathBuf>,
    pub usage: Vec<ModelUsage>,
    /// Lines that could not be parsed and were skipped.
    pub warnings: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Found,
    NotFound,
}

/// Paths toktop reads, rooted at a home directory so tests can point at fixtures.
#[derive(Debug, Clone)]
pub struct Roots {
    pub home: PathBuf,
}

impl Roots {
    pub fn from_env() -> anyhow::Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow::anyhow!("HOME is not set"))?;
        Ok(Self { home })
    }

    pub fn candidates(&self, harness: Harness) -> Vec<PathBuf> {
        match harness {
            Harness::ClaudeCode => claude::roots(&self.home),
            Harness::Agy => agy::roots(&self.home),
            Harness::Opencode => opencode::roots(&self.home),
        }
    }
}

/// Detect which harnesses have local data under `roots` and read their usage.
pub fn detect(roots: &Roots) -> Vec<SourceStatus> {
    Harness::ALL
        .iter()
        .map(|&harness| {
            let paths: Vec<PathBuf> = roots
                .candidates(harness)
                .into_iter()
                .filter(|p| p.exists())
                .collect();
            let status = if paths.is_empty() {
                Status::NotFound
            } else {
                Status::Found
            };
            let mut usage = Vec::new();
            let mut warnings = 0;
            if status == Status::Found {
                if let Harness::ClaudeCode = harness {
                    let collected = claude::collect(&paths[0]);
                    warnings = collected.warnings;
                    usage = total_by_model(&collected.events)
                        .into_iter()
                        .map(|(model, totals)| ModelUsage {
                            model,
                            input: totals.input,
                            output: totals.output,
                            cache_read: totals.cache_read,
                            cache_write: totals.cache_write,
                        })
                        .collect();
                }
            }
            SourceStatus {
                harness,
                status,
                paths,
                usage,
                warnings,
            }
        })
        .collect()
}
