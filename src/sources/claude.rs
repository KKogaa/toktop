//! Claude Code: `~/.claude/projects/**/*.jsonl` (ADR 0002).
//!
//! One API response is appended as several lines (one per content block) that share
//! `message.id` + `requestId` and carry identical usage; only the first counts.
//! `<synthetic>` entries have no ids and are skipped. Malformed lines are counted
//! as warnings and the rest of the file is still read.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::sources::Harness;
use crate::usage::UsageEvent;

pub fn roots(home: &Path) -> Vec<PathBuf> {
    vec![home.join(".claude").join("projects")]
}

/// Events collected from Claude Code transcripts, plus how many lines were skipped.
#[derive(Debug, Default)]
pub struct ClaudeUsage {
    pub events: Vec<UsageEvent>,
    pub warnings: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    timestamp: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Usage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
}

/// Read every `*.jsonl` under `projects_root` into deduplicated usage events.
pub fn collect(projects_root: &Path) -> ClaudeUsage {
    let mut usage = ClaudeUsage::default();
    let mut seen: HashSet<DedupKey> = HashSet::new();
    for file in jsonl_files(projects_root) {
        read_file(&file, &mut usage, &mut seen);
    }
    usage
}

fn jsonl_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "jsonl") {
                files.push(path);
            }
        }
    }
    files
}

fn read_file(path: &Path, usage: &mut ClaudeUsage, seen: &mut HashSet<DedupKey>) {
    let project = path
        .parent()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let Ok(content) = fs::read_to_string(path) else {
        usage.warnings += 1;
        return;
    };
    for line in content.lines() {
        if line.is_empty() {
            continue;
        }
        match parse_line(line, &project) {
            Ok(Some((key, event))) => {
                if seen.insert(key) {
                    usage.events.push(event);
                }
            }
            Ok(None) => {}
            Err(()) => usage.warnings += 1,
        }
    }
}

/// `message.id` + `requestId`: one API response may be written as several
/// transcript lines sharing this key, and only the first carries the usage.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DedupKey {
    message_id: String,
    request_id: String,
}

/// Parse one transcript line into `(dedup key, event)`, `None` for lines without
/// usage, or an error for malformed or unusable assistant lines.
fn parse_line(line: &str, project: &str) -> Result<Option<(DedupKey, UsageEvent)>, ()> {
    let parsed: Line = serde_json::from_str(line).map_err(|_| ())?;
    if parsed.r#type.as_deref() != Some("assistant") {
        return Ok(None);
    }
    let Some(message) = parsed.message else {
        return Err(());
    };
    // `<synthetic>` entries carry no ids and no real usage; skip them silently.
    let Some(model) = message.model.filter(|m| m != "<synthetic>") else {
        return Ok(None);
    };
    // The dedup key is `message.id` + `requestId`; without both, the line cannot
    // be deduplicated, so treat it as malformed rather than double counting it.
    let id = message.id.filter(|id| !id.is_empty()).ok_or(())?;
    let request_id = parsed.request_id.filter(|id| !id.is_empty()).ok_or(())?;
    let Some(token_usage) = message.usage else {
        return Ok(None);
    };
    Ok(Some((
        DedupKey {
            message_id: id,
            request_id,
        },
        UsageEvent {
            harness: Harness::ClaudeCode,
            model,
            project: project.to_string(),
            session: parsed.session_id.unwrap_or_default(),
            timestamp: parsed.timestamp.unwrap_or_default(),
            input: token_usage.input_tokens,
            output: token_usage.output_tokens,
            cache_read: token_usage.cache_read_input_tokens,
            cache_write: token_usage.cache_creation_input_tokens,
        },
    )))
}
