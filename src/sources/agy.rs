//! Antigravity: `~/.gemini/antigravity-{acp,cli}/brain/*/.system_generated/logs/transcript.jsonl` (ADR 0002).
//!
//! `PLANNER_RESPONSE` entries carry top-level `input_tokens`, `output_tokens`,
//! `cache_read_tokens`, `model` and `created_at`. Other entry types are ignored for
//! token counts, though all entries are scanned for a referenced workspace path so the
//! session can be attributed to a project (falling back to `"unattributed"`).
//! Malformed lines and `PLANNER_RESPONSE` entries missing required fields are
//! counted as warnings and the rest of the file is still read.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;

use crate::cache::{AgyFileCache, CacheStats, CachedEvent, FileStamp, UsageCache};
use crate::sources::Harness;
use crate::usage::UsageEvent;

const UNATTRIBUTED_PROJECT: &str = "unattributed";
const SUMMARIES_DB_FILENAME: &str = "conversation_summaries.db";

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
    #[serde(default)]
    cwd: Option<serde_json::Value>,
    #[serde(default)]
    workspace: Option<serde_json::Value>,
    #[serde(default)]
    workspace_path: Option<serde_json::Value>,
    #[serde(default)]
    content: Option<serde_json::Value>,
    #[serde(default)]
    tool_calls: Option<serde_json::Value>,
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
    let mut root_metas = Vec::with_capacity(brain_roots.len());
    for (root_idx, root) in brain_roots.iter().enumerate() {
        let root_files = transcript_files(root, &mut usage.warnings);
        discovered.extend(
            root_files
                .into_iter()
                .map(|(session, file)| (root_idx, session, file)),
        );
        root_metas.push(load_conversation_meta(root));
    }

    let mut active_keys: HashSet<String> = HashSet::with_capacity(discovered.len());
    for (_, session, file) in &discovered {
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

        let can_append = cache
            .agy_files
            .get(&key)
            .is_some_and(|cached| cached.stamp.ino == stamp.ino && stamp.size > cached.stamp.size);

        if can_append {
            let entry = cache.agy_files.get_mut(&key).unwrap();
            let Some(read) = read_file_from(file, session, entry.offset, entry.project.as_deref())
            else {
                usage.warnings += 1;
                continue;
            };
            if entry.project.is_none() {
                if let Some(proj) = read.discovered_project {
                    for cached_event in &mut entry.events {
                        cached_event.project.clone_from(&proj);
                        cached_event.cwd = Some(proj.clone());
                    }
                    entry.project = Some(proj);
                }
            }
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
            let Some(read) = read_file_from(file, session, 0, None) else {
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
                    project: read.discovered_project,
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

    for (root_idx, session, file) in &discovered {
        let key = file.to_string_lossy();
        if let Some(cached) = cache.agy_files.get(key.as_ref()) {
            let partial_tail = cached.offset < cached.stamp.size;
            usage.warnings += cached.warnings + u64::from(partial_tail);
            let meta = root_metas[*root_idx].get(session.as_str());
            usage.events.extend(cached.events.iter().map(|e| {
                let mut event = e.to_event(Harness::Agy);
                apply_conversation_meta(&mut event, meta);
                event
            }));
        }
    }

    usage
}

struct FileRead {
    events: Vec<CachedEvent>,
    discovered_project: Option<String>,
    warnings: u64,
    bytes_read: u64,
    end_offset: u64,
    complete_offset: u64,
}

fn read_file_from(
    path: &Path,
    session: &str,
    start_offset: u64,
    known_project: Option<&str>,
) -> Option<FileRead> {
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
    let mut tracker = WorkspaceTracker::new(known_project);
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
        match parse_line(&line, session, &mut tracker) {
            Ok(Some(event)) => {
                complete_offset += n;
                events.push(CachedEvent::from_event(&event));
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
    let discovered_project = tracker.resolve();
    let project_name = discovered_project
        .as_deref()
        .unwrap_or(UNATTRIBUTED_PROJECT);
    for event in &mut events {
        event.project = project_name.to_owned();
        event.cwd.clone_from(&discovered_project);
    }
    Some(FileRead {
        events,
        discovered_project,
        warnings,
        bytes_read,
        end_offset: start_offset + bytes_read,
        complete_offset,
    })
}

fn collect_into(brain_root: &Path, usage: &mut AgyUsage) {
    let meta_map = load_conversation_meta(brain_root);
    for (session, file) in transcript_files(brain_root, &mut usage.warnings) {
        read_file(&file, &session, meta_map.get(session.as_str()), usage);
    }
}

#[derive(Debug, Clone)]
struct ConversationMeta {
    cwd: Option<String>,
    subagent: Option<String>,
}

fn load_conversation_meta(brain_root: &Path) -> HashMap<String, ConversationMeta> {
    let Some(db_path) = brain_root.parent().map(|p| p.join(SUMMARIES_DB_FILENAME)) else {
        return HashMap::new();
    };
    if !db_path.is_file() {
        return HashMap::new();
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(&db_path, flags) else {
        return HashMap::new();
    };
    if conn.execute_batch("PRAGMA query_only = ON;").is_err() {
        return HashMap::new();
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, workspace_uris, agent_name, parent_conversation_id FROM conversation_summaries",
    ) else {
        return HashMap::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    }) else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    for (id, uris, agent_name, parent_id) in rows.flatten() {
        let cwd = parse_workspace_uri(uris.as_deref());
        let is_child = parent_id.as_deref().is_some_and(|p| !p.is_empty());
        let subagent = if is_child {
            agent_name.filter(|a| !a.is_empty())
        } else {
            None
        };
        if cwd.is_some() || subagent.is_some() {
            map.insert(id, ConversationMeta { cwd, subagent });
        }
    }
    map
}

fn parse_workspace_uri(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let uris: Vec<String> = serde_json::from_str(raw).ok()?;
    uris.iter().find_map(|uri| normalize_abs_path(uri))
}

fn apply_conversation_meta(event: &mut UsageEvent, meta: Option<&ConversationMeta>) {
    let Some(meta) = meta else {
        return;
    };
    if let Some(ref cwd) = meta.cwd {
        event.cwd = Some(cwd.clone());
    }
    if let Some(ref subagent) = meta.subagent {
        event.subagent = Some(subagent.clone());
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

fn read_file(path: &Path, session: &str, meta: Option<&ConversationMeta>, usage: &mut AgyUsage) {
    let Some(read) = read_file_from(path, session, 0, None) else {
        usage.warnings += 1;
        return;
    };
    let partial_tail = read.complete_offset < read.end_offset;
    usage.warnings += read.warnings + u64::from(partial_tail);
    usage.events.extend(read.events.iter().map(|e| {
        let mut event = e.to_event(Harness::Agy);
        apply_conversation_meta(&mut event, meta);
        event
    }));
}

fn parse_line(
    line: &[u8],
    session: &str,
    tracker: &mut WorkspaceTracker,
) -> Result<Option<UsageEvent>, ()> {
    let entry: RawEntry = serde_json::from_slice(line).map_err(|_| ())?;
    tracker.observe_entry(&entry);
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
        cwd: None,
        subagent: None,
        session: session.to_string(),
        timestamp: response.created_at.unwrap_or_default(),
        input,
        output,
        cache_read,
        cache_write: 0,
    }))
}

const MAX_FALLBACK_CANDIDATES: usize = 16;

const TOOL_DIR_KEYS: &[&str] = &["Cwd", "cwd", "DirectoryPath", "SearchPath"];
const TOOL_PATH_KEYS: &[&str] = &[
    "Path",
    "TargetFile",
    "AbsolutePath",
    "FilePath",
    "ScriptPath",
];

#[derive(Default)]
struct WorkspaceTracker {
    explicit: Option<String>,
    root: Option<String>,
    fallbacks: Vec<String>,
}

impl WorkspaceTracker {
    fn new(known_project: Option<&str>) -> Self {
        Self {
            explicit: known_project.map(str::to_owned),
            root: None,
            fallbacks: Vec::new(),
        }
    }

    fn observe_entry(&mut self, entry: &RawEntry) {
        if self.explicit.is_some() {
            return;
        }
        for field in [&entry.cwd, &entry.workspace, &entry.workspace_path] {
            if let Some(raw) = field.as_ref().and_then(serde_json::Value::as_str) {
                self.add_explicit(raw);
                if self.explicit.is_some() {
                    return;
                }
            }
        }
        if let Some(text) = entry.content.as_ref().and_then(serde_json::Value::as_str) {
            if let Some(explicit) = extract_explicit_workspace(text) {
                self.add_explicit(&explicit);
                if self.explicit.is_some() {
                    return;
                }
            }
            if self.root.is_none() {
                for uri_path in extract_file_uri_paths(text) {
                    self.add_candidate(&uri_path, false);
                    if self.root.is_some() {
                        break;
                    }
                }
            }
        }
        if let Some(calls) = entry
            .tool_calls
            .as_ref()
            .and_then(serde_json::Value::as_array)
        {
            for call in calls {
                let Some(args) = call
                    .get("args")
                    .or_else(|| call.get("arguments"))
                    .and_then(serde_json::Value::as_object)
                else {
                    continue;
                };
                for &key in TOOL_DIR_KEYS {
                    if let Some(raw) = args.get(key).and_then(serde_json::Value::as_str) {
                        let unquoted = unwrap_json_string(raw);
                        self.add_candidate(&unquoted, true);
                    }
                }
                for &key in TOOL_PATH_KEYS {
                    if let Some(raw) = args.get(key).and_then(serde_json::Value::as_str) {
                        let unquoted = unwrap_json_string(raw);
                        self.add_candidate(&unquoted, false);
                    }
                }
            }
        }
    }

    fn add_explicit(&mut self, raw: &str) {
        let Some(norm) = normalize_abs_path(raw) else {
            return;
        };
        if is_ignored_path(&norm) || !has_min_depth(&norm, 1) {
            return;
        }
        self.explicit = Some(norm);
    }

    fn add_candidate(&mut self, raw: &str, is_dir: bool) {
        let Some(norm) = normalize_abs_path(raw) else {
            return;
        };
        if is_ignored_path(&norm) {
            return;
        }
        if self.root.is_none() {
            if let Some(git_root) = find_git_root(Path::new(&norm), is_dir) {
                self.root = Some(git_root);
                return;
            }
            if let Some(wt_root) = ao_worktree_root(&norm) {
                self.root = Some(wt_root);
                return;
            }
        }
        if is_temp_path(&norm) {
            return;
        }
        let dir = if is_dir {
            norm
        } else {
            dir_for_file_path(&norm)
        };
        if !has_min_depth(&dir, 2) || is_home_root(&dir) {
            return;
        }
        if self.fallbacks.len() < MAX_FALLBACK_CANDIDATES
            && !self.fallbacks.iter().any(|existing| existing == &dir)
        {
            self.fallbacks.push(dir);
        }
    }

    fn resolve(&self) -> Option<String> {
        if let Some(ref explicit) = self.explicit {
            return Some(explicit.clone());
        }
        if let Some(ref root) = self.root {
            return Some(root.clone());
        }
        if self.fallbacks.is_empty() {
            return None;
        }
        if self.fallbacks.len() == 1 {
            return Some(self.fallbacks[0].clone());
        }
        if let Some(common) = common_ancestor(&self.fallbacks) {
            if has_min_depth(&common, 2) && !is_home_root(&common) && !is_temp_path(&common) {
                return Some(common);
            }
        }
        Some(self.fallbacks[0].clone())
    }
}

fn unwrap_json_string(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        if let Ok(inner) = serde_json::from_str::<String>(trimmed) {
            return inner;
        }
        return trimmed[1..trimmed.len() - 1].to_owned();
    }
    trimmed.to_owned()
}

fn normalize_abs_path(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '<' | '>'));
    let without_scheme = trimmed.strip_prefix("file://").unwrap_or(trimmed);
    let without_frag = without_scheme
        .split(['#', '?'])
        .next()
        .unwrap_or(without_scheme);
    if !without_frag.starts_with('/') {
        return None;
    }
    let clean = without_frag.trim_end_matches('/');
    if clean.is_empty() {
        return None;
    }
    Some(clean.to_owned())
}

fn extract_explicit_workspace(text: &str) -> Option<String> {
    let mut expect_workspace_bullet = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if expect_workspace_bullet {
            if let Some(rest) = trimmed.strip_prefix("- ") {
                if let Some(path) = take_path_token(rest) {
                    return Some(path);
                }
            }
            if !trimmed.is_empty() {
                expect_workspace_bullet = false;
            }
        }
        if trimmed == "Active Workspaces:" {
            expect_workspace_bullet = true;
            continue;
        }
        for prefix in ["Command Working Directory:", "Workspace:"] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                if let Some(path) = take_path_token(rest) {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn take_path_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let end = trimmed
        .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')' | ']' | '}'))
        .unwrap_or(trimmed.len());
    normalize_abs_path(&trimmed[..end])
}

fn extract_file_uri_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(idx) = rest.find("file:///") {
        let after = &rest[idx + "file://".len()..];
        let end = after
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ')' | ']' | '}' | '>')
            })
            .unwrap_or(after.len());
        if let Some(path) = normalize_abs_path(&after[..end]) {
            out.push(path);
        }
        rest = &after[end..];
    }
    out
}

fn is_ignored_path(path: &str) -> bool {
    const SYSTEM_PREFIXES: &[&str] = &[
        "/proc",
        "/sys",
        "/dev",
        "/etc",
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/var/log",
        "/var/cache",
    ];
    for prefix in SYSTEM_PREFIXES {
        if path == *prefix || path.starts_with(&format!("{prefix}/")) {
            return true;
        }
    }
    const INTERNAL_SEGMENTS: &[&str] = &[
        "/.gemini/",
        "/.claude/",
        "/.aiglobal/",
        "/.config/",
        "/.local/",
        "/.cache/",
        "/.agents/",
        "/.ao/data/artifacts/",
        "/.ao/data/skills/",
        "/.ao/data/logs/",
    ];
    for seg in INTERNAL_SEGMENTS {
        if path.contains(seg) || path.ends_with(seg.trim_end_matches('/')) {
            return true;
        }
    }
    false
}

fn is_temp_path(path: &str) -> bool {
    path == "/tmp"
        || path.starts_with("/tmp/")
        || path == "/var/tmp"
        || path.starts_with("/var/tmp/")
}

fn is_home_root(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    parts.len() == 2 && matches!(parts[0], "home" | "Users")
}

fn has_min_depth(path: &str, min_components: usize) -> bool {
    path.split('/').filter(|s| !s.is_empty()).count() >= min_components
}

fn find_git_root(path: &Path, is_dir: bool) -> Option<String> {
    let mut cur = if is_dir {
        path
    } else {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_dir() => path,
            _ => path.parent()?,
        }
    };
    loop {
        let cur_str = cur.to_str()?;
        if !has_min_depth(cur_str, 2) || is_home_root(cur_str) {
            return None;
        }
        if fs::symlink_metadata(cur.join(".git")).is_ok() {
            return Some(cur_str.to_owned());
        }
        cur = cur.parent()?;
    }
}

fn ao_worktree_root(path: &str) -> Option<String> {
    let marker = "/.ao/data/worktrees/";
    let idx = path.find(marker)?;
    let prefix = &path[..idx + marker.len()];
    let tail = &path[idx + marker.len()..];
    let mut parts = tail.split('/').filter(|s| !s.is_empty());
    let project = parts.next()?;
    let worktree = parts.next()?;
    Some(format!("{prefix}{project}/{worktree}"))
}

fn dir_for_file_path(path: &str) -> String {
    let p = Path::new(path);
    let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
        return path.to_owned();
    };
    let looks_like_file = name.contains('.')
        || matches!(
            name,
            "Makefile" | "Dockerfile" | "LICENSE" | "README" | "Justfile"
        );
    if looks_like_file {
        if let Some(parent) = p.parent().and_then(|parent| parent.to_str()) {
            if !parent.is_empty() && parent != "/" {
                return parent.to_owned();
            }
        }
    }
    path.to_owned()
}

fn common_ancestor(paths: &[String]) -> Option<String> {
    let first: Vec<&str> = paths
        .first()?
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let mut prefix_len = first.len();
    for path in &paths[1..] {
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let shared = first
            .iter()
            .zip(parts.iter())
            .take_while(|(a, b)| a == b)
            .count();
        prefix_len = prefix_len.min(shared);
        if prefix_len == 0 {
            return None;
        }
    }
    Some(format!("/{}", first[..prefix_len].join("/")))
}
