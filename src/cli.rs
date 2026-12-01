//! Command-line interface: `toktop` opens the dashboard, subcommands print reports.

use std::io::Write;

use clap::{Parser, Subcommand};
use serde::Serialize;

use crate::pricing::CostEstimate;
use crate::sources::{self, ModelUsage, Roots, SourceStatus, Status};
use crate::usage::{event_in_window, now_ms, UsageTotals, Window};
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
        /// Limit report to one time window (5h, 24h, 7d, 30d, all).
        #[arg(long)]
        window: Option<Window>,
    },
}

/// Token totals for one time window across all harnesses.
#[derive(Debug, Clone, Serialize)]
pub struct WindowSummary {
    pub window: Window,
    pub totals: UsageTotals,
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub schema_version: u32,
    /// Window that `harnesses` covers: the `--window` value, or `all` when none is given.
    pub window: Window,
    pub harnesses: Vec<SourceStatus>,
    pub windows: Vec<WindowSummary>,
}

pub fn summary(roots: &Roots) -> Summary {
    summary_at(roots, None, now_ms())
}

/// Build the report as of `now_ms`, for one window or, with `None`, every window.
pub fn summary_at(roots: &Roots, window: Option<Window>, now_ms: i64) -> Summary {
    let collected = sources::collect(roots);
    let selected: &[Window] = match &window {
        Some(w) => std::slice::from_ref(w),
        None => &Window::ALL,
    };
    let windows = selected
        .iter()
        .map(|&w| {
            let mut totals = UsageTotals::default();
            collected
                .iter()
                .flat_map(|src| &src.events)
                .filter(|event| event_in_window(event, w, now_ms))
                .for_each(|event| totals.add_event(event));
            WindowSummary { window: w, totals }
        })
        .collect();
    let harness_window = window.unwrap_or(Window::All);
    Summary {
        schema_version: JSON_SCHEMA_VERSION,
        window: harness_window,
        harnesses: collected
            .iter()
            .map(|src| src.status_for_window(harness_window, now_ms))
            .collect(),
        windows,
    }
}

pub fn run(cli: Cli) -> anyhow::Result<()> {
    let roots = Roots::from_env()?;
    match cli.command {
        None => crate::tui::run(&roots),
        Some(Command::Summary { json, window }) => {
            let report = summary_at(&roots, window, now_ms());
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

pub fn write_table(out: &mut impl Write, report: &Summary) -> std::io::Result<()> {
    // Harness rows cover the selected window, or all time when every window is listed.
    let harness_window = match report.windows.as_slice() {
        [only] => only.window,
        _ => Window::All,
    };
    let mut estimate = CostEstimate::default();
    let model_costs: Vec<Vec<Option<f64>>> = report
        .harnesses
        .iter()
        .map(|h| {
            h.usage
                .iter()
                .map(|u| estimate.add(&u.model, &model_totals(u)))
                .collect()
        })
        .collect();

    writeln!(out, "window")?;
    for w in &report.windows {
        write!(
            out,
            "  {:<18} in {:>12}  out {:>10}  cache-r {:>12}  cache-w {:>12}",
            w.window.name(),
            w.totals.input,
            w.totals.output,
            w.totals.cache_read,
            w.totals.cache_write
        )?;
        if w.window == harness_window {
            write!(out, "  est. cost {:>10}", format_usd(estimate.usd))?;
            if !estimate.unpriced.is_empty() {
                write!(out, " (excludes {} unpriced)", estimate.unpriced.len())?;
            }
        }
        writeln!(out)?;
    }
    for (h, costs) in report.harnesses.iter().zip(&model_costs) {
        let state = match h.status {
            Status::Found => "found",
            Status::NotFound => "not found",
            Status::UnsupportedSchema => "unsupported schema",
        };
        writeln!(out, "{:<12} {}", h.harness.name(), state)?;
        if let Some(hint) = &h.hint {
            writeln!(out, "  hint: {hint}")?;
        }
        for (u, cost) in h.usage.iter().zip(costs) {
            writeln!(
                out,
                "  {:<18} in {:>12}  out {:>10}  cache-r {:>12}  cache-w {:>12}  est. cost {:>10}",
                u.model,
                u.input,
                u.output,
                u.cache_read,
                u.cache_write,
                cost.map_or_else(|| "n/a".to_string(), format_usd)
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
    if !estimate.unpriced.is_empty() {
        let models: Vec<&str> = estimate.unpriced.iter().map(String::as_str).collect();
        writeln!(
            out,
            "note: est. cost is an estimate from built-in list prices; n/a = no known price, excluded from totals: {}",
            models.join(", ")
        )?;
    }
    Ok(())
}

fn model_totals(u: &ModelUsage) -> UsageTotals {
    UsageTotals {
        input: u.input,
        output: u.output,
        cache_read: u.cache_read,
        cache_write: u.cache_write,
    }
}

fn format_usd(usd: f64) -> String {
    format!("${usd:.2}")
}
