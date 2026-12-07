//! Parse `~/.gemini/antigravity-acp/log/acp-server-*.log` for the model(s) and effort
//! actually used by an `ao` session.
//!
//! Only `Switching model in session <uuid> to: <model>` lines count as the model used.
//! `Setting default model override:` lines are agy's startup default and are never reported.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::ao::{ModelObservation, ValueSource};
use crate::sources::Roots;

const SWITCH_MARKER: &str = "Switching model in session ";

/// Known effort levels that appear in parentheses at the end of an agy model display name.
const KNOWN_EFFORTS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max", "none"];

pub fn log_dir(roots: &Roots) -> PathBuf {
    roots
        .home
        .join(".gemini")
        .join("antigravity-acp")
        .join("log")
}

/// Scan `acp-server-*.log` files under `roots.home` and return the observed model switches
/// keyed by `ao` session id for every id in `session_ids`.
pub fn collect_agy_models(
    roots: &Roots,
    session_ids: &BTreeSet<String>,
) -> BTreeMap<String, Vec<ModelObservation>> {
    let mut out: BTreeMap<String, Vec<ModelObservation>> = BTreeMap::new();
    if session_ids.is_empty() {
        return out;
    }
    let dir = log_dir(roots);
    let mut files = acp_log_files(&dir);
    files.sort();

    for path in files {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let matched: Vec<&String> = session_ids
            .iter()
            .filter(|id| contains_token(&text, id))
            .collect();
        if matched.is_empty() {
            continue;
        }
        let switches = parse_switches(&text);
        if switches.is_empty() {
            continue;
        }
        for id in matched {
            let entry = out.entry(id.clone()).or_default();
            for obs in &switches {
                if entry.last() != Some(obs) {
                    entry.push(obs.clone());
                }
            }
        }
    }
    out
}

fn acp_log_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("acp-server-") && n.ends_with(".log"))
        })
        .collect()
}

/// Check that `token` appears in `haystack` bounded by non-identifier characters so
/// `toktop-7` does not match `toktop-75`.
pub fn contains_token(haystack: &str, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(token) {
        let idx = start + rel;
        let end = idx + token.len();
        let left_ok = idx == 0 || !is_id_char(bytes[idx - 1]);
        let right_ok = end == bytes.len() || !is_id_char(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        start = idx + haystack[idx..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn is_id_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

/// Extract `Switching model in session ... to: ...` observations from log text,
/// ignoring `Setting default model override:` lines.
pub fn parse_switches(text: &str) -> Vec<ModelObservation> {
    let mut switches: Vec<ModelObservation> = Vec::new();
    for line in text.lines() {
        let Some(obs) = parse_switch_line(line) else {
            continue;
        };
        if switches.last() != Some(&obs) {
            switches.push(obs);
        }
    }
    switches
}

pub fn parse_switch_line(line: &str) -> Option<ModelObservation> {
    let pos = line.find(SWITCH_MARKER)?;
    let after_marker = &line[pos + SWITCH_MARKER.len()..];
    let to_pos = after_marker.find(" to: ")?;
    let mut raw = after_marker[to_pos + " to: ".len()..].trim();
    if let Some(enum_pos) = raw.find(" (enum:") {
        raw = raw[..enum_pos].trim();
    }
    if raw.is_empty() {
        return None;
    }
    let (model, effort) = split_model_and_effort(raw);
    if model.is_empty() {
        return None;
    }
    Some(ModelObservation {
        model,
        model_source: ValueSource::Log,
        effort_source: effort.as_ref().map(|_| ValueSource::Log),
        effort,
    })
}

/// Split `"Gemini 4 Neon (Medium)"` into `("Gemini 4 Neon", Some("medium"))`.
/// Leaves non-effort parentheticals untouched.
pub fn split_model_and_effort(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_suffix(')') {
        if let Some(open) = rest.rfind(" (") {
            let candidate = rest[open + 2..].trim().to_ascii_lowercase();
            if KNOWN_EFFORTS.contains(&candidate.as_str()) {
                let model = rest[..open].trim().to_owned();
                return (model, Some(candidate));
            }
        }
    }
    (trimmed.to_owned(), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_default_override_and_reads_switches() {
        let log = "\
I1207 01:00:00.001 10 server.go:1] workspace=/home/user/.ao/data/worktrees/toktop/toktop-74
I1207 01:00:00.002 10 config_options.go:217] Setting default model override: Gemini 4 Neon (High)
I1207 01:00:01.003 10 config_options.go:51] Switching model in session 1111-2222 to: Gemini 4 Neon (Medium) (enum: MODEL_A)
I1207 01:00:05.004 10 config_options.go:51] Switching model in session 1111-2222 to: Gemini 4 Neon (Medium) (enum: MODEL_A)
I1207 01:00:09.005 10 config_options.go:51] Switching model in session 1111-2222 to: Claude Opus 5.5 (High) (enum: MODEL_B)
";
        let switches = parse_switches(log);
        assert_eq!(switches.len(), 2);
        assert_eq!(switches[0].model, "Gemini 4 Neon");
        assert_eq!(switches[0].effort.as_deref(), Some("medium"));
        assert_eq!(switches[0].model_source, ValueSource::Log);
        assert_eq!(switches[0].effort_source, Some(ValueSource::Log));
        assert_eq!(switches[1].model, "Claude Opus 5.5");
        assert_eq!(switches[1].effort.as_deref(), Some("high"));
    }

    #[test]
    fn default_override_alone_yields_nothing() {
        let log = "I1207 01:00:00.002 10 config_options.go:217] Setting default model override: Gemini 4 Neon (High)\n";
        assert!(parse_switches(log).is_empty());
    }

    #[test]
    fn token_boundary_prevents_prefix_false_matches() {
        let text = "worktrees/toktop/toktop-75";
        assert!(contains_token(text, "toktop-75"));
        assert!(!contains_token(text, "toktop-7"));
        assert!(!contains_token(text, "toktop-750"));
    }
}
