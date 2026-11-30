//! Antigravity: `~/.gemini/antigravity-{acp,cli}/brain/*/.system_generated/logs/transcript.jsonl` (ADR 0002).
//!
//! `PLANNER_RESPONSE` entries carry top-level `input_tokens`, `output_tokens`,
//! `cache_read_tokens`, `model` and `created_at`. Other entry types are ignored.
//! Malformed lines and `PLANNER_RESPONSE` entries missing required fields are
//! counted as warnings and the rest of the file is still read.

use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde::Deserialize;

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
