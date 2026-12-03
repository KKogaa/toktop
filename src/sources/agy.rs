//! Antigravity: `~/.gemini/antigravity-{acp,cli}/brain/*/.system_generated/logs/transcript.jsonl` (ADR 0002).
//!
//! `PLANNER_RESPONSE` entries carry top-level `input_tokens`, `output_tokens`,
//! `cache_read_tokens`, `model` and `created_at`. Other entry types are ignored.
//! Malformed lines and `PLANNER_RESPONSE` entries missing required fields are
//! counted as warnings and the rest of the file is still read.

use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::cache::{AgyFileCache, CacheStats, CachedEvent, FileStamp, UsageCache};
use crate::sources::Harness;
use crate::usage::UsageEvent;

const UNATTRIBUTED_PROJECT: &str = "unattributed";

pub fn roots(home: &Path) -> Vec<PathBuf> {
    ["antigravity-acp", "antigravity-cli"]
        .iter()
        .map(|d| home.join(".gemini").join(d).join("brain"))
        .collect()
}

/// Events collected from Antigravity transcripts and the number of read warnings.
#[derive(Debug, Default)]
pub struct AgyUsage {
    pub events: Vec<UsageEvent>,
    pub warnings: u64,
}

#[derive(Deserialize)]
struct RawEntry {
    #[serde(default)]
    r#type: Option<String>,
}

#[derive(Deserialize)]
struct PlannerResponse {
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    cache_read_tokens: Option<u64>,
}

/// Read every `brain/<conv>/.system_generated/logs/transcript.jsonl` under `brain_root`.
pub fn collect(brain_root: &Path) -> AgyUsage {
    let mut usage = AgyUsage::default();
    collect_into(brain_root, &mut usage);
    usage
}

/// Collect usage across every discovered Antigravity brain root.
pub fn collect_all(brain_roots: &[PathBuf]) -> AgyUsage {
    let mut usage = AgyUsage::default();
    for root in brain_roots {
        collect_into(root, &mut usage);
    }
    usage
}

/// Collect Antigravity usage using `cache` to skip unchanged transcripts and
/// incrementally parse appended lines.
pub(crate) fn collect_all_cached(
    brain_roots: &[PathBuf],
    cache: &mut UsageCache,
    stats: &mut CacheStats,
) -> AgyUsage {
    let mut usage = AgyUsage::default();
    let mut discovered = Vec::new();
    for root in brain_roots {
        discovered.extend(transcript_files(root, &mut usage.warnings));
    }

    let mut active_keys: HashSet<String> = HashSet::with_capacity(discovered.len());
    for (session, file) in &discovered {
        let key = file.to_string_lossy().into_owned();
        active_keys.insert(key.clone());

        let Ok(meta) = fs::metadata(file) else {
            usage.warnings += 1;
            continue;
        };
        let stamp = FileStamp::from_metadata(&meta);

        let unchanged = cache
            .agy_files
            .get(&key)
            .is_some_and(|cached| cached.stamp == stamp);
        if unchanged {
            stats.files_reused += 1;
            continue;
        }

        let can_append = cache.agy_files.get(&key).is_some_and(|cached| {
            cached.stamp.ino == stamp.ino
                && stamp.size > cached.stamp.size
                && cached.offset == cached.stamp.size
        });

        if can_append {
            let entry = cache.agy_files.get_mut(&key).unwrap();
            let Some(read) = read_file_from(file, session, entry.offset) else {
                usage.warnings += 1;
                continue;
            };
            entry.events.extend(read.events);
            entry.warnings += read.warnings;
            entry.offset = read.complete_offset;
            entry.stamp = FileStamp {
                size: read.end_offset,
                ..stamp
            };
            stats.files_incremental += 1;
            stats.bytes_parsed += read.bytes_read;
            cache.mark_dirty();
        } else {
            let Some(read) = read_file_from(file, session, 0) else {
                usage.warnings += 1;
                continue;
            };
            cache.agy_files.insert(
                key,
                AgyFileCache {
                    stamp: FileStamp {
                        size: read.end_offset,
                        ..stamp
                    },
                    offset: read.complete_offset,
                    events: read.events,
                    warnings: read.warnings,
                },
            );
            stats.files_reparsed += 1;
            stats.bytes_parsed += read.bytes_read;
            cache.mark_dirty();
        }
    }

    let before = cache.agy_files.len();
    cache.agy_files.retain(|k, _| active_keys.contains(k));
    if cache.agy_files.len() != before {
        cache.mark_dirty();
    }

    for (_, file) in &discovered {
        let key = file.to_string_lossy();
        if let Some(cached) = cache.agy_files.get(key.as_ref()) {
            usage.warnings += cached.warnings;
            usage
                .events
                .extend(cached.events.iter().map(|e| e.to_event(Harness::Agy)));
        }
    }

    usage
}

struct FileRead {
    events: Vec<CachedEvent>,
    warnings: u64,
    bytes_read: u64,
    end_offset: u64,
    complete_offset: u64,
}

fn read_file_from(path: &Path, session: &str, start_offset: u64) -> Option<FileRead> {
    let mut file = fs::File::open(path).ok()?;
    if start_offset > 0 {
        file.seek(SeekFrom::Start(start_offset)).ok()?;
    }
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut events = Vec::new();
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
        let has_newline = line.ends_with(b"\n");
        if line.iter().all(u8::is_ascii_whitespace) {
            complete_offset += n;
            continue;
        }
        match parse_line(&line, session) {
            Ok(Some(event)) => {
                complete_offset += n;
                events.push(CachedEvent::from_event(&event));
            }
            Ok(None) => {
                complete_offset += n;
            }
            Err(()) => {
                warnings += 1;
                if has_newline {
                    complete_offset += n;
                }
            }
        }
    }
    Some(FileRead {
        events,
        warnings,
        bytes_read,
        end_offset: start_offset + bytes_read,
        complete_offset,
    })
}

fn collect_into(brain_root: &Path, usage: &mut AgyUsage) {
    for (session, file) in transcript_files(brain_root, &mut usage.warnings) {
        read_file(&file, &session, usage);
    }
}

fn transcript_files(brain_root: &Path, warnings: &mut u64) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(brain_root) else {
        *warnings += 1;
        return Vec::new();
    };
    let mut conversations = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            *warnings += 1;
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            *warnings += 1;
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let session = entry.file_name().to_string_lossy().into_owned();
        conversations.push((session, entry.path()));
    }
    conversations.sort_by(|a, b| a.1.cmp(&b.1));

    let mut files = Vec::new();
    for (session, conv_dir) in conversations {
        let sys_dir = conv_dir.join(".system_generated");
        if !is_real_dir(&sys_dir, warnings) {
            continue;
        }
        let logs_dir = sys_dir.join("logs");
        if !is_real_dir(&logs_dir, warnings) {
            continue;
        }
        let transcript = logs_dir.join("transcript.jsonl");
        if !is_real_file(&transcript, warnings) {
            continue;
        }
        files.push((session, transcript));
    }
    files
}

fn is_real_dir(path: &Path, warnings: &mut u64) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_dir(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        Err(_) => {
            *warnings += 1;
            false
        }
    }
}

fn is_real_file(path: &Path, warnings: &mut u64) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_file(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        Err(_) => {
            *warnings += 1;
            false
        }
    }
}

fn read_file(path: &Path, session: &str, usage: &mut AgyUsage) {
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
        match parse_line(&line, session) {
            Ok(Some(event)) => usage.events.push(event),
            Ok(None) => {}
            Err(()) => usage.warnings += 1,
        }
    }
}

fn parse_line(line: &[u8], session: &str) -> Result<Option<UsageEvent>, ()> {
    let entry: RawEntry = serde_json::from_slice(line).map_err(|_| ())?;
    if entry.r#type.as_deref() != Some("PLANNER_RESPONSE") {
        return Ok(None);
    }
    let response: PlannerResponse = serde_json::from_slice(line).map_err(|_| ())?;
    let model = response.model.filter(|m| !m.is_empty()).ok_or(())?;
    let input = response.input_tokens.ok_or(())?;
    let output = response.output_tokens.ok_or(())?;
    let cache_read = response.cache_read_tokens.ok_or(())?;
    Ok(Some(UsageEvent {
        harness: Harness::Agy,
        model,
        project: UNATTRIBUTED_PROJECT.to_string(),
        session: session.to_string(),
        timestamp: response.created_at.unwrap_or_default(),
        input,
        output,
        cache_read,
        cache_write: 0,
    }))
}
