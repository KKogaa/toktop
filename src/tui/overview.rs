//! Shared usage helpers: the no-data check and empty state, and the token formatter used by
//! every view. The per-model table lives in `models.rs`.

use crate::sources::{CollectedSource, Roots, Status};

/// True when no harness produced a single usage event, in any window.
pub fn has_no_data(collected: &[CollectedSource]) -> bool {
    collected.iter().all(|source| source.events.is_empty())
}

/// Empty-state text: each harness's status and every path searched for it.
pub fn empty_state(collected: &[CollectedSource], roots: &Roots) -> Vec<String> {
    let mut lines = vec!["No usage data found. Searched:".to_owned()];
    for source in collected {
        let state = match source.status {
            Status::Found => "found, but no usage events".to_owned(),
            Status::NotFound => "not found".to_owned(),
            Status::UnsupportedSchema => match &source.hint {
                Some(hint) => format!("unsupported schema: {hint}"),
                None => "unsupported schema".to_owned(),
            },
        };
        lines.push(String::new());
        lines.push(format!("{}: {state}", source.harness.name()));
        let paths = if source.paths.is_empty() {
            roots.candidates(source.harness)
        } else {
            source.paths.clone()
        };
        lines.extend(paths.iter().map(|p| format!("  {}", p.display())));
    }
    lines
}

/// `999` -> `999`, `12_345` -> `12.3k`, `4_200_000` -> `4.2M`: fits an 8-wide column.
pub fn format_tokens(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{:.1}k", n as f64 / 1e3),
        1_000_000..=999_999_999 => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{:.1}B", n as f64 / 1e9),
    }
}
