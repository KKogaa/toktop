use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, Row};

use crate::cache::{CacheStats, CachedEvent, OpencodeDbCache, SqliteMarker, UsageCache};
use crate::sources::opencode::open_read_only;
use crate::sources::Harness;
use crate::usage::UsageEvent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CopilotUsageDatabase {
    SessionStore,
}

impl CopilotUsageDatabase {
    fn filename(self) -> &'static str {
        match self {
            Self::SessionStore => "session-store.db",
        }
    }
}

const UNSUPPORTED_SCHEMA_HINT: &str =
    "expected SQLite table `assistant_usage_events`; update Copilot CLI or toktop";
const REQUIRED_USAGE_COLUMNS: [&str; 7] = [
    "session_id",
    "model",
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "created_at",
];

pub fn roots(home: &Path) -> Vec<PathBuf> {
    vec![db_path(home)]
}

pub fn db_path(home: &Path) -> PathBuf {
    home.join(".copilot")
        .join(CopilotUsageDatabase::SessionStore.filename())
}

#[derive(Debug, Default)]
pub struct CopilotUsage {
    pub events: Vec<UsageEvent>,
    pub warnings: u64,
    pub unsupported_schema: Option<String>,
}

pub(crate) fn collect_all_cached(
    paths: &[PathBuf],
    cache: &mut UsageCache,
    stats: &mut CacheStats,
) -> CopilotUsage {
    let Some(db_path) = paths.iter().find(|p| {
        p.file_name()
            .is_some_and(|name| name == CopilotUsageDatabase::SessionStore.filename())
    }) else {
        if !cache.copilot_dbs.is_empty() {
            cache.copilot_dbs.clear();
            cache.mark_dirty();
        }
        return CopilotUsage::default();
    };
    collect_db_cached(db_path, cache, stats)
}

fn collect_db_cached(
    db_path: &Path,
    cache: &mut UsageCache,
    stats: &mut CacheStats,
) -> CopilotUsage {
    let key = db_path.to_string_lossy().into_owned();
    let marker = SqliteMarker::read(db_path).ok();

    if let Some(marker) = marker {
        if let Some(cached) = cache.copilot_dbs.get(&key).filter(|c| c.marker == marker) {
            stats.db_reused = true;
            return CopilotUsage {
                events: cached
                    .events
                    .iter()
                    .map(|e| e.to_event(Harness::Copilot))
                    .collect(),
                warnings: cached.warnings,
                unsupported_schema: cached.unsupported_schema.clone(),
            };
        }
    }

    let (usage, cacheable) = collect_db_inner(db_path);
    if cacheable {
        if let Some(marker) = marker {
            let events = usage.events.iter().map(CachedEvent::from_event).collect();
            cache.copilot_dbs.retain(|k, _| k == &key);
            cache.copilot_dbs.insert(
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

pub fn collect_db(db_path: &Path) -> CopilotUsage {
    collect_db_inner(db_path).0
}

struct CopilotSchema {
    has_sessions_cwd: bool,
    has_sessions_repo: bool,
}

enum SchemaReadError {
    Unsupported,
    IoOrLocked,
}

fn table_columns(conn: &Connection, pragma: &str) -> Result<HashSet<String>, SchemaReadError> {
    let mut stmt = conn
        .prepare(pragma)
        .map_err(|_| SchemaReadError::IoOrLocked)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|_| SchemaReadError::IoOrLocked)?;
    let mut cols = HashSet::new();
    for row in rows {
        let name = row.map_err(|_| SchemaReadError::IoOrLocked)?;
        cols.insert(name.to_ascii_lowercase());
    }
    Ok(cols)
}

fn inspect_schema(conn: &Connection) -> Result<CopilotSchema, SchemaReadError> {
    let usage_cols = table_columns(conn, "PRAGMA table_info(assistant_usage_events)")?;
    if !REQUIRED_USAGE_COLUMNS
        .iter()
        .all(|col| usage_cols.contains(*col))
    {
        return Err(SchemaReadError::Unsupported);
    }
    let session_cols = table_columns(conn, "PRAGMA table_info(sessions)")?;
    let has_sessions_id = session_cols.contains("id");
    Ok(CopilotSchema {
        has_sessions_cwd: has_sessions_id && session_cols.contains("cwd"),
        has_sessions_repo: has_sessions_id && session_cols.contains("repository"),
    })
}

fn usage_query(schema: &CopilotSchema) -> &'static str {
    match (schema.has_sessions_cwd, schema.has_sessions_repo) {
        (true, true) => {
            "SELECT e.session_id, e.model, e.input_tokens, e.output_tokens, \
             e.cache_read_tokens, e.cache_write_tokens, e.created_at, s.cwd, s.repository \
             FROM assistant_usage_events e LEFT JOIN sessions s ON s.id = e.session_id"
        }
        (true, false) => {
            "SELECT e.session_id, e.model, e.input_tokens, e.output_tokens, \
             e.cache_read_tokens, e.cache_write_tokens, e.created_at, s.cwd, NULL \
             FROM assistant_usage_events e LEFT JOIN sessions s ON s.id = e.session_id"
        }
        (false, true) => {
            "SELECT e.session_id, e.model, e.input_tokens, e.output_tokens, \
             e.cache_read_tokens, e.cache_write_tokens, e.created_at, NULL, s.repository \
             FROM assistant_usage_events e LEFT JOIN sessions s ON s.id = e.session_id"
        }
        (false, false) => {
            "SELECT session_id, model, input_tokens, output_tokens, \
             cache_read_tokens, cache_write_tokens, created_at, NULL, NULL \
             FROM assistant_usage_events"
        }
    }
}

struct RawUsageRow {
    session_id: String,
    model: String,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    cache_read_tokens: Option<i64>,
    cache_write_tokens: Option<i64>,
    created_at: Option<String>,
    cwd: Option<String>,
    repository: Option<String>,
}

fn read_raw_row(row: &Row<'_>) -> rusqlite::Result<RawUsageRow> {
    Ok(RawUsageRow {
        session_id: row.get(0)?,
        model: row.get(1)?,
        input_tokens: row.get(2)?,
        output_tokens: row.get(3)?,
        cache_read_tokens: row.get(4)?,
        cache_write_tokens: row.get(5)?,
        created_at: row.get(6)?,
        cwd: row.get(7)?,
        repository: row.get(8)?,
    })
}

fn normalize_timestamp(raw: Option<String>) -> String {
    let Some(s) = raw else {
        return String::new();
    };
    let trimmed = s.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() == 19 && bytes[4] == b'-' && bytes[7] == b'-' && bytes[10] == b' ' {
        format!("{}T{}Z", &trimmed[..10], &trimmed[11..])
    } else {
        trimmed.to_owned()
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn convert_row(row: RawUsageRow) -> Result<Option<UsageEvent>, ()> {
    let model = row.model.trim().to_owned();
    if model.is_empty() {
        return Err(());
    }
    let raw_input = row.input_tokens.unwrap_or(0).max(0) as u64;
    let output = row.output_tokens.unwrap_or(0).max(0) as u64;
    let cache_read = row.cache_read_tokens.unwrap_or(0).max(0) as u64;
    let cache_write = row.cache_write_tokens.unwrap_or(0).max(0) as u64;
    let input = raw_input.saturating_sub(cache_read.saturating_add(cache_write));
    if input == 0 && output == 0 && cache_read == 0 && cache_write == 0 {
        return Ok(None);
    }
    let cwd = non_empty(row.cwd);
    let repository = non_empty(row.repository);
    let project = cwd
        .clone()
        .or_else(|| repository.clone())
        .unwrap_or_default();
    Ok(Some(UsageEvent {
        harness: Harness::Copilot,
        model,
        project,
        cwd,
        subagent: None,
        session: row.session_id.trim().to_owned(),
        timestamp: normalize_timestamp(row.created_at),
        input,
        output,
        cache_read,
        cache_write,
    }))
}

fn read_usage_rows(conn: &Connection, schema: &CopilotSchema, usage: &mut CopilotUsage) -> bool {
    let Ok(mut stmt) = conn.prepare(usage_query(schema)) else {
        usage.warnings += 1;
        return false;
    };
    let Ok(rows) = stmt.query_map([], read_raw_row) else {
        usage.warnings += 1;
        return false;
    };
    let mut cacheable = true;
    for row in rows {
        let Ok(raw) = row else {
            usage.warnings += 1;
            cacheable = false;
            continue;
        };
        match convert_row(raw) {
            Ok(Some(event)) => usage.events.push(event),
            Ok(None) => {}
            Err(()) => usage.warnings += 1,
        }
    }
    cacheable
}

fn collect_db_inner(db_path: &Path) -> (CopilotUsage, bool) {
    let mut usage = CopilotUsage::default();
    let Ok(conn) = open_read_only(db_path) else {
        usage.warnings += 1;
        return (usage, false);
    };

    let schema = match inspect_schema(&conn) {
        Ok(schema) => schema,
        Err(SchemaReadError::Unsupported) => {
            usage.unsupported_schema = Some(UNSUPPORTED_SCHEMA_HINT.to_owned());
            return (usage, true);
        }
        Err(SchemaReadError::IoOrLocked) => {
            usage.warnings += 1;
            return (usage, false);
        }
    };

    let cacheable = read_usage_rows(&conn, &schema, &mut usage);
    (usage, cacheable)
}

#[cfg(test)]
mod tests {
    use super::normalize_timestamp;

    #[test]
    fn sqlite_datetime_normalizes_to_utc_rfc3339() {
        assert_eq!(
            normalize_timestamp(Some("2026-12-07 18:05:16".to_owned())),
            "2026-12-07T18:05:16Z"
        );
        assert_eq!(
            normalize_timestamp(Some("2026-12-07T23:05:16.767Z".to_owned())),
            "2026-12-07T23:05:16.767Z"
        );
        assert_eq!(normalize_timestamp(None), "");
    }
}
