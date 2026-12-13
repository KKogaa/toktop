//! Claude Code: `~/.claude/projects/**/*.jsonl` (ADR 0002).
//!
//! One API response is appended as several lines (one per content block) that share
//! `message.id` + `requestId` and carry identical usage; only the first counts.
//! `<synthetic>` entries have no ids and are skipped. Malformed lines are counted
//! as warnings and the rest of the file is still read.

use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::cache::{
    CacheStats, CachedEvent, ClaudeCachedEntry, ClaudeFileCache, FileStamp, UsageCache,
};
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
    agent_type: Option<String>,
    #[serde(default)]
    message: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubagentMeta {
    #[serde(default)]
    agent_type: Option<String>,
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

/// Read every `*.jsonl` under `projects_root` using `cache` to skip unchanged files
/// and incrementally parse appended lines while preserving cross-file deduplication.
pub(crate) fn collect_cached(
    projects_root: &Path,
    cache: &mut UsageCache,
    stats: &mut CacheStats,
) -> ClaudeUsage {
    let mut usage = ClaudeUsage::default();
    let files = jsonl_files(projects_root, &mut usage.warnings);
    let mut active_keys: HashSet<String> = HashSet::with_capacity(files.len());

    for file in &files {
        let key = file.to_string_lossy().into_owned();
        active_keys.insert(key.clone());

        let Ok(meta) = fs::metadata(file) else {
            usage.warnings += 1;
            continue;
        };
        let stamp = FileStamp::from_metadata(&meta);
        let subagent_stamp = subagent_meta_stamp(file);

        let unchanged = cache
            .claude_files
            .get(&key)
            .is_some_and(|cached| cached.stamp == stamp && cached.subagent_stamp == subagent_stamp);
        if unchanged {
            stats.files_reused += 1;
            continue;
        }

        let can_append = cache.claude_files.get(&key).is_some_and(|cached| {
            cached.stamp.ino == stamp.ino
                && cached.subagent_stamp == subagent_stamp
                && stamp.size > cached.stamp.size
        });

        let project = project_from_path(file, projects_root);
        if can_append {
            let entry = cache.claude_files.get_mut(&key).unwrap();
            let mut seen: HashSet<DedupKey> = entry
                .entries
                .iter()
                .map(|item| DedupKey {
                    message_id: item.message_id.clone(),
                    request_id: item.request_id.clone(),
                })
                .collect();
            let Some(read) = read_file_from(file, &project, entry.offset, &mut seen) else {
                usage.warnings += 1;
                continue;
            };
            entry.entries.extend(read.entries);
            entry.warnings += read.warnings;
            entry.offset = read.complete_offset;
            entry.stamp = FileStamp {
                size: read.end_offset,
                ..stamp
            };
            entry.subagent_stamp = subagent_stamp;
            stats.files_incremental += 1;
            stats.bytes_parsed += read.bytes_read;
            cache.mark_dirty();
        } else {
            let mut seen = HashSet::new();
            let Some(read) = read_file_from(file, &project, 0, &mut seen) else {
                usage.warnings += 1;
                continue;
            };
            cache.claude_files.insert(
                key,
                ClaudeFileCache {
                    stamp: FileStamp {
                        size: read.end_offset,
                        ..stamp
                    },
                    subagent_stamp,
                    offset: read.complete_offset,
                    entries: read.entries,
                    warnings: read.warnings,
                },
            );
            stats.files_reparsed += 1;
            stats.bytes_parsed += read.bytes_read;
            cache.mark_dirty();
        }
    }

    let before = cache.claude_files.len();
    cache.claude_files.retain(|k, _| active_keys.contains(k));
    if cache.claude_files.len() != before {
        cache.mark_dirty();
    }

    let mut global_seen: HashSet<(&str, &str)> = HashSet::new();
    for file in &files {
        let key = file.to_string_lossy();
        if let Some(cached) = cache.claude_files.get(key.as_ref()) {
            let partial_tail = cached.offset < cached.stamp.size;
            usage.warnings += cached.warnings + u64::from(partial_tail);
            for item in &cached.entries {
                if global_seen.insert((item.message_id.as_str(), item.request_id.as_str())) {
                    usage.events.push(item.event.to_event(Harness::ClaudeCode));
                }
            }
        }
    }

    usage
}

fn project_from_path(path: &Path, projects_root: &Path) -> String {
    path.parent()
        .and_then(|parent| parent.strip_prefix(projects_root).ok())
        .and_then(|relative| relative.components().next())
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .unwrap_or_default()
}

struct FileRead {
    entries: Vec<ClaudeCachedEntry>,
    warnings: u64,
    bytes_read: u64,
    end_offset: u64,
    complete_offset: u64,
}

fn subagent_for_file(path: &Path) -> Option<String> {
    let meta_path = path.with_extension("meta.json");
    let bytes = fs::read(meta_path).ok()?;
    let meta: SubagentMeta = serde_json::from_slice(&bytes).ok()?;
    meta.agent_type.filter(|t| !t.is_empty())
}

fn subagent_meta_stamp(path: &Path) -> Option<FileStamp> {
    fs::metadata(path.with_extension("meta.json"))
        .ok()
        .map(|meta| FileStamp::from_metadata(&meta))
}

fn read_file_from(
    path: &Path,
    project: &str,
    start_offset: u64,
    seen: &mut HashSet<DedupKey>,
) -> Option<FileRead> {
    let mut file = fs::File::open(path).ok()?;
    if start_offset > 0 {
        file.seek(SeekFrom::Start(start_offset)).ok()?;
    }
    let file_subagent = subagent_for_file(path);
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut entries = Vec::new();
    let mut warnings = 0;
    let mut bytes_read: u64 = 0;
    let mut complete_offset = start_offset;
    loop {
        line.clear();
        let n = match reader.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(n) => n as u64,
            Err(_) => {
                warnings += 1;
                break;
            }
        };
        bytes_read += n;
        let line_is_terminated = line.ends_with(b"\n");
        if line.iter().all(u8::is_ascii_whitespace) {
            complete_offset += n;
            continue;
        }
        match parse_line(&line, project, file_subagent.as_deref()) {
            Ok(Some((key, event))) => {
                complete_offset += n;
                if seen.insert(key.clone()) {
                    entries.push(ClaudeCachedEntry {
                        message_id: key.message_id,
                        request_id: key.request_id,
                        event: CachedEvent::from_event(&event),
                    });
                }
            }
            Ok(None) => {
                complete_offset += n;
            }
            Err(()) => {
                if line_is_terminated {
                    warnings += 1;
                    complete_offset += n;
                }
            }
        }
    }
    Some(FileRead {
        entries,
        warnings,
        bytes_read,
        end_offset: start_offset + bytes_read,
        complete_offset,
    })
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
    let file_subagent = subagent_for_file(path);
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
        match parse_line(&line, &project, file_subagent.as_deref()) {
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
fn parse_line(
    line: &[u8],
    project: &str,
    file_subagent: Option<&str>,
) -> Result<Option<(DedupKey, UsageEvent)>, ()> {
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
    let cwd = parsed.cwd.filter(|cwd| !cwd.is_empty());
    let resolved_project = cwd.clone().unwrap_or_else(|| project.to_string());
    let subagent = parsed
        .agent_type
        .filter(|t| !t.is_empty())
        .or_else(|| file_subagent.map(str::to_owned));
    Ok(Some((
        DedupKey {
            message_id: id,
            request_id,
        },
        UsageEvent {
            harness: Harness::ClaudeCode,
            model,
            project: resolved_project,
            cwd,
            subagent,
            session: parsed.session_id.unwrap_or_default(),
            timestamp: parsed.timestamp.unwrap_or_default(),
            input: token_usage.input_tokens,
            output: token_usage.output_tokens,
            cache_read: token_usage.cache_read_input_tokens,
            cache_write: token_usage.cache_creation_input_tokens,
        },
    )))
}
