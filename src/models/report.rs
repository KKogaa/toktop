//! Human-readable table formatter for `toktop models`.

use std::io::Write;

use super::{format_age, CatalogEntry, HarnessCatalog, ModelsReport};

pub fn write_table(out: &mut impl Write, report: &ModelsReport) -> std::io::Result<()> {
    for (idx, h) in report.harnesses.iter().enumerate() {
        if idx > 0 {
            writeln!(out)?;
        }
        write_harness_header(out, h)?;
        if h.models.is_empty() {
            writeln!(out, "  (no models discovered)")?;
            continue;
        }
        let rows: Vec<FormattedRow<'_>> = h.models.iter().map(FormattedRow::from_entry).collect();
        let id_w = rows
            .iter()
            .map(|r| r.id.len())
            .max()
            .unwrap_or(5)
            .max("model".len());
        let pool_w = rows
            .iter()
            .map(|r| r.pool.len())
            .max()
            .unwrap_or(4)
            .max("pool".len());
        let fleet_w = rows
            .iter()
            .map(|r| r.fleet.len())
            .max()
            .unwrap_or(5)
            .max("fleet".len());
        let source_w = rows
            .iter()
            .map(|r| r.source.len())
            .max()
            .unwrap_or(6)
            .max("source".len());
        let usage_col = format!("usage ({})", report.window.name());
        let usage_w = rows
            .iter()
            .map(|r| r.tokens.len())
            .max()
            .unwrap_or(5)
            .max(usage_col.len());
        let cost_w = rows
            .iter()
            .map(|r| r.cost.len())
            .max()
            .unwrap_or(4)
            .max("cost".len());

        writeln!(
            out,
            "  {:<id_w$}  {:<pool_w$}  {:<fleet_w$}  {:<source_w$}  {:>usage_w$}  {:>cost_w$}",
            "model", "pool", "fleet", "source", usage_col, "cost"
        )?;
        for r in &rows {
            writeln!(
                out,
                "  {:<id_w$}  {:<pool_w$}  {:<fleet_w$}  {:<source_w$}  {:>usage_w$}  {:>cost_w$}",
                r.id, r.pool, r.fleet, r.source, r.tokens, r.cost
            )?;
        }
    }

    for warning in &report.warnings {
        writeln!(out, "warning: {warning}")?;
    }
    Ok(())
}

struct FormattedRow<'a> {
    id: &'a str,
    pool: &'a str,
    fleet: String,
    source: String,
    tokens: String,
    cost: String,
}

impl<'a> FormattedRow<'a> {
    fn from_entry(m: &'a CatalogEntry) -> Self {
        let pool = m.pool.as_deref().unwrap_or("-");
        let fleet = if !m.roles.is_empty() {
            m.roles.join(", ")
        } else if m.allowed {
            "allowed".to_owned()
        } else {
            "-".to_owned()
        };
        let source = m
            .sources
            .iter()
            .map(|s| s.label())
            .collect::<Vec<_>>()
            .join("+");
        let (tokens, cost) = match &m.usage {
            Some(u) => (
                format_tokens(u.total),
                u.cost_usd
                    .map_or_else(|| "n/a".to_owned(), |c| format!("${c:.2}")),
            ),
            None => ("-".to_owned(), "-".to_owned()),
        };
        Self {
            id: &m.id,
            pool,
            fleet,
            source,
            tokens,
            cost,
        }
    }
}

fn write_harness_header(out: &mut impl Write, h: &HarnessCatalog) -> std::io::Result<()> {
    let status = if let Some(cmd) = &h.list_command {
        let mut parts = vec![format!("via `{cmd}`")];
        if let Some(age) = h.age_secs {
            parts.push(format!("cached {}", format_age(age)));
        } else {
            parts.push("no cache".to_owned());
        }
        if h.stale {
            parts.push("stale".to_owned());
        }
        if let Some(err) = &h.error {
            parts.push(format!("error: {err}"));
        }
        parts.join(", ")
    } else {
        "no list command; fleet-config + local-usage".to_owned()
    };
    writeln!(out, "{} — {} ({status})", h.harness, h.subscription)
}

fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}
