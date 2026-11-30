//! Claude Code: `~/.claude/projects/**/*.jsonl` (ADR 0002).
//!
//! One API response is appended as several lines (one per content block) that share
//! `message.id` + `requestId` and carry identical usage; only the first counts.
//! `<synthetic>` entries have no ids and are skipped. Malformed lines are counted
//! as warnings and the rest of the file is still read.

use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::sources::Harness;
use crate::usage::UsageEvent;

pub fn roots(home: &Path) -> Vec<PathBuf> {
    vec![home.join(".claude").join("projects")]
}

/// Events collected from Claude Code transcripts and the number of read warnings.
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
    cwd: Option<String>,
    #[serde(default)]
    message: Option<serde_json::Value>,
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
    for file in jsonl_files(projects_root, &mut usage.warnings) {
        read_file(&file, projects_root, &mut usage, &mut seen);
    }
    usage
}

fn jsonl_files(root: &Path, warnings: &mut u64) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            *warnings += 1;
            continue;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                *warnings += 1;
                continue;
            };
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                *warnings += 1;
                continue;
            };
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() && path.extension().is_some_and(|e| e == "jsonl") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn read_file(
    path: &Path,
    projects_root: &Path,
    usage: &mut ClaudeUsage,
    seen: &mut HashSet<DedupKey>,
) {
    let project = path
        .parent()
        .and_then(|parent| parent.strip_prefix(projects_root).ok())
        .and_then(|relative| relative.components().next())
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .unwrap_or_default();
    let Ok(file) = fs::File::open(path) else {
        usage.warnings += 1;
        return;
    };
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => {
                usage.warnings += 1;
                break;
            }
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match parse_line(&line, &project) {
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
fn parse_line(line: &[u8], project: &str) -> Result<Option<(DedupKey, UsageEvent)>, ()> {
    let parsed: Line = serde_json::from_slice(line).map_err(|_| ())?;
    if parsed.r#type.as_deref() != Some("assistant") {
        return Ok(None);
    }
    let Some(message) = parsed.message else {
        return Ok(None);
    };
    let message: Message = serde_json::from_value(message).map_err(|_| ())?;
    if message.model.as_deref() == Some("<synthetic>") {
        return Ok(None);
    }
    let Some(token_usage) = message.usage else {
        return Ok(None);
    };
    let model = message.model.filter(|model| !model.is_empty()).ok_or(())?;
    let id = message.id.filter(|id| !id.is_empty()).ok_or(())?;
    let request_id = parsed.request_id.filter(|id| !id.is_empty()).ok_or(())?;
    Ok(Some((
        DedupKey {
            message_id: id,
            request_id,
        },
        UsageEvent {
            harness: Harness::ClaudeCode,
            model,
            project: parsed
                .cwd
                .filter(|cwd| !cwd.is_empty())
                .unwrap_or_else(|| project.to_string()),
            session: parsed.session_id.unwrap_or_default(),
            timestamp: parsed.timestamp.unwrap_or_default(),
            input: token_usage.input_tokens,
            output: token_usage.output_tokens,
            cache_read: token_usage.cache_read_input_tokens,
            cache_write: token_usage.cache_creation_input_tokens,
        },
    )))
}
