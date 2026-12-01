//! Command-line interface: `toktop` opens the dashboard, subcommands print reports.

use std::io::Write;

use clap::{Parser, Subcommand};
use serde::Serialize;

use crate::sources::{self, Roots, SourceStatus, Status};
use crate::JSON_SCHEMA_VERSION;

#[derive(Debug, Parser)]
#[command(name = "toktop", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Print a usage report for every harness.
    Summary {
        /// Print machine-readable JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub schema_version: u32,
    pub harnesses: Vec<SourceStatus>,
}

pub fn summary(roots: &Roots) -> Summary {
    Summary {
        schema_version: JSON_SCHEMA_VERSION,
        harnesses: sources::summarize(roots),
    }
}

pub fn run(cli: Cli) -> anyhow::Result<()> {
    let roots = Roots::from_env()?;
    match cli.command {
        None => crate::tui::run(&roots),
        Some(Command::Summary { json }) => {
            let report = summary(&roots);
            let mut out = std::io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut out, &report)?;
                writeln!(out)?;
            } else {
                write_table(&mut out, &report)?;
            }
            Ok(())
        }
    }
}

fn write_table(out: &mut impl Write, report: &Summary) -> std::io::Result<()> {
    for h in &report.harnesses {
        let state = match h.status {
            Status::Found => "found",
            Status::NotFound => "not found",
            Status::UnsupportedSchema => "unsupported schema",
        };
        writeln!(out, "{:<12} {}", h.harness.name(), state)?;
        if let Some(hint) = &h.hint {
            writeln!(out, "  hint: {hint}")?;
        }
        for u in &h.usage {
            writeln!(
                out,
                "  {:<18} in {:>12}  out {:>10}  cache-r {:>12}  cache-w {:>12}",
                u.model, u.input, u.output, u.cache_read, u.cache_write
            )?;
        }
        if h.warnings > 0 {
            writeln!(
                out,
                "  {} malformed or unreadable input warnings",
                h.warnings
            )?;
        }
    }
    Ok(())
}
