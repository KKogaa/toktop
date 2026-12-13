//! OpenCode: `~/.local/share/opencode/opencode.db` (SQLite) and legacy
//! `~/.local/share/opencode/storage/message/` JSON files (ADR 0002).
//!
//! SQLite is opened strictly read-only (`SQLITE_OPEN_READ_ONLY`, `PRAGMA query_only = ON`,
//! and a busy timeout) so a running OpenCode instance is never blocked or modified.
//! When `opencode.db` exists it takes precedence over legacy JSON files to avoid
//! double-counting. Reasoning tokens are folded into `UsageEvent.output`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;

use crate::cache::{
    CacheStats, CachedEvent, FileStamp, LegacyFileCache, OpencodeDbCache, SqliteMarker, UsageCache,
};
use crate::sources::Harness;
use crate::usage::UsageEvent;

const DB_FILENAME: &str = "opencode.db";
const BUSY_TIMEOUT: Duration = Duration::from_millis(500);
const UNSUPPORTED_SCHEMA_HINT: &str =
    "expected SQLite table `message` with column `data`; update toktop to support this OpenCode schema";

pub fn roots(home: &Path) -> Vec<PathBuf> {
    let base = home.join(".local").join("share").join("opencode");
    vec![base.join(DB_FILENAME), base.join("storage").join("message")]
}

/// `opencode.db` under `home`.
pub fn db_path(home: &Path) -> PathBuf {
    home.join(".local")
        .join("share")
        .join("opencode")
        .join(DB_FILENAME)
}

/// Open `db_path` strictly read-only, with a busy timeout and `query_only`.
pub(crate) fn open_read_only(db_path: &Path) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.execute_batch("PRAGMA query_only = ON;")?;
    Ok(conn)
}

/// Events collected from OpenCode storage, read warnings, and any schema error hint.
#[derive(Debug, Default)]
pub struct OpencodeUsage {
    pub events: Vec<UsageEvent>,
    pub warnings: u64,
    pub unsupported_schema: Option<String>,
}

#[derive(Deserialize)]
struct RawRole {
    #[serde(default)]
    role: Option<String>,
}

#[derive(Deserialize)]
struct AssistantMessage {
    #[serde(rename = "modelID", default)]
    model_id: Option<String>,
    #[serde(rename = "providerID", default)]
    provider_id: Option<String>,
    #[serde(rename = "sessionID", default)]
    session_id: Option<String>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    path: Option<MessagePath>,
    #[serde(default)]
    time: Option<MessageTime>,
    #[serde(default)]
    tokens: Option<Tokens>,
}

#[derive(Deserialize)]
struct MessagePath {
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Deserialize)]
struct MessageTime {
    #[serde(default)]
    created: Option<i64>,
}

#[derive(Deserialize)]
struct Tokens {
    #[serde(default)]
    input: u64,
    #[serde(default)]
    output: u64,
    #[serde(default)]
    reasoning: u64,
    #[serde(default)]
    cache: CacheTokens,
}

#[derive(Deserialize, Default)]
struct CacheTokens {
    #[serde(default)]
    read: u64,
    #[serde(default)]
    write: u64,
}

/// Collect OpenCode usage from discovered paths.
///
/// Prefers `opencode.db` when present so legacy `storage/message` files are not
/// double-counted alongside the SQLite database.
pub fn collect_all(paths: &[PathBuf]) -> OpencodeUsage {
    if let Some(db_path) = paths
        .iter()
        .find(|p| p.file_name().is_some_and(|name| name == DB_FILENAME))
    {
        return collect_db(db_path);
    }
    if let Some(legacy_dir) = paths.first() {
        return collect_legacy(legacy_dir);
    }
    OpencodeUsage::default()
}

/// Collect OpenCode usage using `cache` to skip querying SQLite or re-parsing legacy
/// JSON files when their change markers have not moved.
pub(crate) fn collect_all_cached(
    paths: &[PathBuf],
    cache: &mut UsageCache,
    stats: &mut CacheStats,
) -> OpencodeUsage {
    if let Some(db_path) = paths
        .iter()
        .find(|p| p.file_name().is_some_and(|name| name == DB_FILENAME))
    {
        if !cache.opencode_legacy_files.is_empty() {
            cache.opencode_legacy_files.clear();
            cache.mark_dirty();
        }
        return collect_db_cached(db_path, cache, stats);
    }
    if !cache.opencode_dbs.is_empty() {
        cache.opencode_dbs.clear();
        cache.mark_dirty();
    }
    if let Some(legacy_dir) = paths.first() {
        return collect_legacy_cached(legacy_dir, cache, stats);
    }
    if !cache.opencode_legacy_files.is_empty() {
        cache.opencode_legacy_files.clear();
        cache.mark_dirty();
    }
    OpencodeUsage::default()
}

fn collect_db_cached(
    db_path: &Path,
    cache: &mut UsageCache,
    stats: &mut CacheStats,
) -> OpencodeUsage {
    let key = db_path.to_string_lossy().into_owned();
    let marker = SqliteMarker::read(db_path).ok();

    if let Some(marker) = marker {
        if let Some(cached) = cache.opencode_dbs.get(&key) {
            if cached.marker == marker {
                stats.db_reused = true;
                return OpencodeUsage {
                    events: cached
                        .events
                        .iter()
                        .map(|e| e.to_event(Harness::Opencode))
                        .collect(),
                    warnings: cached.warnings,
                    unsupported_schema: cached.unsupported_schema.clone(),
                };
            }
        }
    }

    let (usage, cacheable) = collect_db_inner(db_path);
    if cacheable {
        if let Some(marker) = marker {
            let events = usage.events.iter().map(CachedEvent::from_event).collect();
            cache.opencode_dbs.retain(|k, _| k == &key);
            cache.opencode_dbs.insert(
                key,
                OpencodeDbCache {
                    marker,
                    events,
                    warnings: usage.warnings,
                    unsupported_schema: usage.unsupported_schema.clone(),
                },
            );
            cache.mark_dirty();
        }
    }
    usage
}

fn collect_legacy_cached(
    message_root: &Path,
    cache: &mut UsageCache,
    stats: &mut CacheStats,
) -> OpencodeUsage {
    let mut usage = OpencodeUsage::default();
    let files = json_files(message_root, &mut usage.warnings);
    let mut active_keys: HashSet<String> = HashSet::with_capacity(files.len());

    for file in &files {
        let key = file.to_string_lossy().into_owned();
        active_keys.insert(key.clone());

        let Ok(meta) = fs::metadata(file) else {
            usage.warnings += 1;
            continue;
        };
        let stamp = FileStamp::from_metadata(&meta);

        if let Some(cached) = cache.opencode_legacy_files.get(&key) {
            if cached.stamp == stamp {
                stats.files_reused += 1;
                usage.warnings += cached.warnings;
                if let Some(event) = &cached.event {
                    usage.events.push(event.to_event(Harness::Opencode));
                }
                continue;
            }
        }

        let Ok(bytes) = fs::read(file) else {
            usage.warnings += 1;
            continue;
        };
        stats.files_reparsed += 1;
        stats.bytes_parsed += bytes.len() as u64;
        let fallback_session = fallback_session_for_file(file, message_root);
        let (cached_event, file_warnings) =
            match parse_message(&bytes, fallback_session.as_deref(), None, None) {
                Ok(Some(event)) => {
                    let cached = CachedEvent::from_event(&event);
                    usage.events.push(event);
                    (Some(cached), 0)
                }
                Ok(None) => (None, 0),
                Err(()) => {
                    usage.warnings += 1;
                    (None, 1)
                }
            };
        cache.opencode_legacy_files.insert(
            key,
            LegacyFileCache {
                stamp,
                event: cached_event,
                warnings: file_warnings,
            },
        );
        cache.mark_dirty();
    }

    let before = cache.opencode_legacy_files.len();
    cache
        .opencode_legacy_files
        .retain(|k, _| active_keys.contains(k));
    if cache.opencode_legacy_files.len() != before {
        cache.mark_dirty();
    }

    usage
}

/// Read OpenCode usage from a SQLite `opencode.db` file strictly read-only.
pub fn collect_db(db_path: &Path) -> OpencodeUsage {
    collect_db_inner(db_path).0
}

fn collect_db_inner(db_path: &Path) -> (OpencodeUsage, bool) {
    let mut usage = OpencodeUsage::default();
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(db_path, flags) else {
        usage.warnings += 1;
        return (usage, false);
    };
    if conn.busy_timeout(BUSY_TIMEOUT).is_err()
        || conn.execute_batch("PRAGMA query_only = ON;").is_err()
    {
        usage.warnings += 1;
        return (usage, false);
    }

    let schema = match inspect_message_schema(&conn) {
        Ok(schema) => schema,
        Err(SchemaReadError::Unsupported) => {
            usage.unsupported_schema = Some(UNSUPPORTED_SCHEMA_HINT.to_string());
            return (usage, true);
        }
        Err(SchemaReadError::IoOrLocked) => {
            usage.warnings += 1;
            return (usage, false);
        }
    };

    let session_schema = inspect_session_schema(&conn);
    let sql = build_message_query(schema, session_schema);

    let Ok(mut stmt) = conn.prepare(sql) else {
        usage.warnings += 1;
        return (usage, false);
    };
    let Ok(mut rows) = stmt.query([]) else {
        usage.warnings += 1;
        return (usage, false);
    };

    let mut cacheable = true;
    loop {
        match rows.next() {
            Ok(Some(row)) => {
                let Ok(data) = row.get::<_, String>(0) else {
                    usage.warnings += 1;
                    continue;
                };
                let session_id = row.get::<_, Option<String>>(1).ok().flatten();
                let session_dir = row.get::<_, Option<String>>(2).ok().flatten();
                let parent_id = row.get::<_, Option<String>>(3).ok().flatten();
                match parse_message(
                    data.as_bytes(),
                    session_id.as_deref(),
                    session_dir.as_deref(),
                    parent_id.as_deref(),
                ) {
                    Ok(Some(event)) => usage.events.push(event),
                    Ok(None) => {}
                    Err(()) => usage.warnings += 1,
                }
            }
            Ok(None) => break,
            Err(_) => {
                usage.warnings += 1;
                cacheable = false;
                break;
            }
        }
    }

    (usage, cacheable)
}

#[derive(Clone, Copy)]
struct MessageSchema {
    has_session_id: bool,
}

#[derive(Clone, Copy, Default)]
struct SessionSchema {
    has_id: bool,
    has_directory: bool,
    has_parent_id: bool,
}

fn build_message_query(msg: MessageSchema, session: SessionSchema) -> &'static str {
    if !msg.has_session_id {
        return "SELECT data, NULL, NULL, NULL FROM message";
    }
    if !session.has_id {
        return "SELECT data, session_id, NULL, NULL FROM message";
    }
    match (session.has_directory, session.has_parent_id) {
        (true, true) => {
            "SELECT m.data, m.session_id, s.directory, s.parent_id FROM message m LEFT JOIN session s ON s.id = m.session_id"
        }
        (true, false) => {
            "SELECT m.data, m.session_id, s.directory, NULL FROM message m LEFT JOIN session s ON s.id = m.session_id"
        }
        (false, true) => {
            "SELECT m.data, m.session_id, NULL, s.parent_id FROM message m LEFT JOIN session s ON s.id = m.session_id"
        }
        (false, false) => "SELECT data, session_id, NULL, NULL FROM message",
    }
}

fn inspect_session_schema(conn: &Connection) -> SessionSchema {
    let Ok(mut stmt) = conn.prepare("PRAGMA table_info(session)") else {
        return SessionSchema::default();
    };
    let Ok(names) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return SessionSchema::default();
    };
    let mut schema = SessionSchema::default();
    for name in names.flatten() {
        if name.eq_ignore_ascii_case("id") {
            schema.has_id = true;
        } else if name.eq_ignore_ascii_case("directory") {
            schema.has_directory = true;
        } else if name.eq_ignore_ascii_case("parent_id") {
            schema.has_parent_id = true;
        }
    }
    schema
}

enum SchemaReadError {
    Unsupported,
    IoOrLocked,
}

fn inspect_message_schema(conn: &Connection) -> Result<MessageSchema, SchemaReadError> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(message)")
        .map_err(|_| SchemaReadError::IoOrLocked)?;
    let mut rows = stmt.query([]).map_err(|_| SchemaReadError::IoOrLocked)?;

    let mut has_data = false;
    let mut has_session_id = false;
    loop {
        match rows.next() {
            Ok(Some(row)) => {
                if let Ok(name) = row.get::<_, String>(1) {
                    if name.eq_ignore_ascii_case("data") {
                        has_data = true;
                    } else if name.eq_ignore_ascii_case("session_id") {
                        has_session_id = true;
                    }
                }
            }
            Ok(None) => break,
            Err(_) => return Err(SchemaReadError::IoOrLocked),
        }
    }

    if !has_data {
        return Err(SchemaReadError::Unsupported);
    }

    Ok(MessageSchema { has_session_id })
}

/// Read OpenCode usage from legacy `storage/message/**/*.json` files.
pub fn collect_legacy(message_root: &Path) -> OpencodeUsage {
    let mut usage = OpencodeUsage::default();
    for file in json_files(message_root, &mut usage.warnings) {
        let Ok(bytes) = fs::read(&file) else {
            usage.warnings += 1;
            continue;
        };
        let fallback_session = fallback_session_for_file(&file, message_root);
        match parse_message(&bytes, fallback_session.as_deref(), None, None) {
            Ok(Some(event)) => usage.events.push(event),
            Ok(None) => {}
            Err(()) => usage.warnings += 1,
        }
    }
    usage
}

fn json_files(root: &Path, warnings: &mut u64) -> Vec<PathBuf> {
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
            } else if file_type.is_file() && path.extension().is_some_and(|e| e == "json") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn fallback_session_for_file(file: &Path, message_root: &Path) -> Option<String> {
    let relative = file.strip_prefix(message_root).ok()?;
    let mut components = relative.components();
    let first = components.next()?;
    if components.next().is_some() {
        Some(first.as_os_str().to_string_lossy().into_owned())
    } else {
        file.file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
    }
}

fn parse_message(
    bytes: &[u8],
    fallback_session: Option<&str>,
    session_dir: Option<&str>,
    parent_id: Option<&str>,
) -> Result<Option<UsageEvent>, ()> {
    let raw: RawRole = serde_json::from_slice(bytes).map_err(|_| ())?;
    if raw.role.as_deref() != Some("assistant") {
        return Ok(None);
    }

    let msg: AssistantMessage = serde_json::from_slice(bytes).map_err(|_| ())?;
    let Some(tokens) = msg.tokens else {
        return Ok(None);
    };
    let output = tokens.output.saturating_add(tokens.reasoning);
    if tokens.input == 0 && output == 0 && tokens.cache.read == 0 && tokens.cache.write == 0 {
        return Ok(None);
    }

    let model_id = msg.model_id.filter(|m| !m.is_empty()).ok_or(())?;
    let model = match msg.provider_id.filter(|p| !p.is_empty()) {
        Some(provider) if !model_id.contains('/') => format!("{provider}/{model_id}"),
        _ => model_id,
    };
    let msg_cwd = msg.path.and_then(|p| p.cwd).filter(|cwd| !cwd.is_empty());
    let cwd = msg_cwd
        .clone()
        .or_else(|| session_dir.filter(|d| !d.is_empty()).map(str::to_owned));
    let project = msg_cwd.unwrap_or_default();
    let subagent = if parent_id.is_some_and(|p| !p.is_empty()) {
        msg.agent
            .filter(|a| !a.is_empty())
            .or_else(|| msg.mode.filter(|m| !m.is_empty()))
    } else {
        None
    };
    let session = msg
        .session_id
        .filter(|s| !s.is_empty())
        .or_else(|| {
            fallback_session
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_default();
    let timestamp = msg
        .time
        .and_then(|t| t.created)
        .and_then(format_epoch_ms_utc)
        .unwrap_or_default();

    Ok(Some(UsageEvent {
        harness: Harness::Opencode,
        model,
        project,
        cwd,
        subagent,
        session,
        timestamp,
        input: tokens.input,
        output,
        cache_read: tokens.cache.read,
        cache_write: tokens.cache.write,
    }))
}

fn format_epoch_ms_utc(ms: i64) -> Option<String> {
    if ms < 0 {
        return None;
    }
    let secs = ms / 1000;
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    if !(0..=9999).contains(&year) {
        return None;
    }

    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}

#[cfg(test)]
mod tests {
    use super::format_epoch_ms_utc;

    #[test]
    fn epoch_ms_converts_to_utc_rfc3339() {
        assert_eq!(
            format_epoch_ms_utc(0).as_deref(),
            Some("1970-01-01T00:00:00Z")
        );
        assert_eq!(
            format_epoch_ms_utc(1_709_251_199_999).as_deref(),
            Some("2024-02-29T23:59:59Z")
        );
        assert_eq!(
            format_epoch_ms_utc(1_793_527_200_000).as_deref(),
            Some("2026-11-01T10:00:00Z")
        );
        assert_eq!(format_epoch_ms_utc(-1), None);
    }
}
