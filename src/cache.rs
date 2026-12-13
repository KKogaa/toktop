//! Cache efficiency (hit ratio, USD saved) and incremental on-disk usage cache.
//!
//! Which cache fields a harness reports is a property of its log format, not of the
//! usage seen, so a harness that never reports a field shows `n/a`, never `0`.
//!
//! The incremental usage cache lives under `$XDG_CACHE_HOME/toktop/usage-cache.json`
//! (falling back to `~/.cache/toktop/usage-cache.json`), carries [`CACHE_VERSION`], and
//! tracks per-file byte offsets + Linux inode/size/mtime plus a cheap SQLite change
//! marker for OpenCode so repeat runs skip unchanged data and parse only appended bytes.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::pricing::{Price, Prices};
use crate::sources::{Harness, Roots};
use crate::usage::{UsageEvent, UsageTotals};

const TOKENS_PER_PRICE_UNIT: f64 = 1_000_000.0;
const CACHE_FILENAME: &str = "usage-cache.json";

/// Bump whenever the on-disk cache format or parser semantics change.
pub const CACHE_VERSION: u32 = 4;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Cache token fields a harness writes to its logs (ADR 0002).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheFields {
    pub read: bool,
    pub write: bool,
}

impl CacheFields {
    pub fn of(harness: Harness) -> Self {
        match harness {
            Harness::ClaudeCode | Harness::Opencode | Harness::Copilot => CacheFields {
                read: true,
                write: true,
            },
            // PLANNER_RESPONSE has `cache_read_tokens` but no cache-write field.
            Harness::Agy => CacheFields {
                read: true,
                write: false,
            },
        }
    }

    /// Fields for totals that mix `harnesses`. A hit ratio needs every harness to report
    /// cache reads, or the input of the others would dilute it; a cache-write sum only
    /// needs one harness that reports writes.
    pub fn across(harnesses: &[Harness]) -> Self {
        CacheFields {
            read: harnesses.iter().all(|&h| Self::of(h).read),
            write: harnesses.iter().any(|&h| Self::of(h).write),
        }
    }
}

/// Share of prompt tokens served from cache: `cache_read / (input + cache_read)`, in `0..=1`.
/// `None` when there are no input or cache-read tokens.
pub fn hit_ratio(totals: &UsageTotals) -> Option<f64> {
    let prompt = totals.input + totals.cache_read;
    (prompt > 0).then(|| totals.cache_read as f64 / prompt as f64)
}

/// USD saved by reading `totals.cache_read` tokens from cache instead of as input.
pub fn saved_usd(price: &Price, totals: &UsageTotals) -> f64 {
    totals.cache_read as f64 * (price.input - price.cache_read) / TOKENS_PER_PRICE_UNIT
}

/// [`saved_usd`] at the effective price of `model`; `None` when it has no known price.
pub fn model_saved_usd(prices: &Prices, model: &str, totals: &UsageTotals) -> Option<f64> {
    prices.price(model).map(|price| saved_usd(&price, totals))
}

/// Path to the incremental usage cache under `$XDG_CACHE_HOME`, else `<home>/.cache`.
///
/// Only reads `$XDG_CACHE_HOME` when `roots.home` matches `$HOME`, so tests using
/// temporary `Roots` stay isolated from the user's real cache directory.
pub fn cache_path(roots: &Roots) -> PathBuf {
    let xdg = match std::env::var_os("HOME").map(PathBuf::from) {
        Some(env_home) if env_home == roots.home => std::env::var_os("XDG_CACHE_HOME"),
        _ => None,
    };
    resolve_cache_path(roots, xdg)
}

/// [`cache_path`] with an explicit `XDG_CACHE_HOME` value.
pub fn resolve_cache_path(roots: &Roots, xdg_cache_home: Option<OsString>) -> PathBuf {
    xdg_cache_home
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| roots.home.join(".cache"))
        .join("toktop")
        .join(CACHE_FILENAME)
}

/// Counters describing how much work [`crate::sources::collect_with_stats`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CacheStats {
    /// True when an existing cache file was corrupt or had a different version and was rebuilt.
    pub rebuilt: bool,
    /// Unchanged files served straight from cache without opening them.
    pub files_reused: u64,
    /// Append-only transcript files where only bytes after the cached offset were parsed.
    pub files_incremental: u64,
    /// Files parsed from byte 0 (new, truncated, replaced, or modified in place).
    pub files_reparsed: u64,
    /// Raw transcript/JSON bytes read and parsed during this collection.
    pub bytes_parsed: u64,
    /// True when OpenCode's SQLite database matched its cached marker and was not queried.
    pub db_reused: bool,
}

/// Linux file identity and modification fingerprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub ino: u64,
    pub size: u64,
    pub mtime_secs: i64,
    pub mtime_nanos: i64,
}

impl FileStamp {
    pub fn from_metadata(meta: &fs::Metadata) -> Self {
        Self {
            ino: meta.ino(),
            size: meta.len(),
            mtime_secs: meta.mtime(),
            mtime_nanos: meta.mtime_nsec(),
        }
    }
}

/// Change marker for a SQLite WAL file (stat metadata plus the 32-byte WAL header).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalStamp {
    pub stamp: FileStamp,
    pub header: [u8; 32],
}

/// Cheap change marker for OpenCode's `opencode.db` + optional `-wal` sidecar.
///
/// Captures file metadata, SQLite's header change counter (bytes 24..28) and
/// version-valid-for field (bytes 92..96), plus the `-wal` file's metadata and
/// 32-byte header when present, so writes within the same filesystem mtime tick
/// are still detected without opening SQLite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqliteMarker {
    pub db_stamp: FileStamp,
    pub change_counter: u32,
    pub version_valid_for: u32,
    pub wal: Option<WalStamp>,
}

impl SqliteMarker {
    pub fn read(db_path: &Path) -> io::Result<Self> {
        let meta = fs::metadata(db_path)?;
        let db_stamp = FileStamp::from_metadata(&meta);
        let mut header = [0u8; 100];
        let read_len = read_prefix(db_path, &mut header)?;
        let change_counter = if read_len >= 28 {
            u32::from_be_bytes([header[24], header[25], header[26], header[27]])
        } else {
            0
        };
        let version_valid_for = if read_len >= 96 {
            u32::from_be_bytes([header[92], header[93], header[94], header[95]])
        } else {
            0
        };

        let mut wal_os = db_path.as_os_str().to_os_string();
        wal_os.push("-wal");
        let wal_path = PathBuf::from(wal_os);
        let wal = match fs::metadata(&wal_path) {
            Ok(wal_meta) if wal_meta.len() == 0 => None,
            Ok(wal_meta) => {
                let mut wal_header = [0u8; 32];
                read_prefix(&wal_path, &mut wal_header)?;
                Some(WalStamp {
                    stamp: FileStamp::from_metadata(&wal_meta),
                    header: wal_header,
                })
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };

        Ok(Self {
            db_stamp,
            change_counter,
            version_valid_for,
            wal,
        })
    }
}

fn read_prefix(path: &Path, buf: &mut [u8]) -> io::Result<usize> {
    let mut file = File::open(path)?;
    let mut total = 0;
    while total < buf.len() {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(total)
}

/// Compact serializable mirror of [`UsageEvent`] (harness is implied by the cache section).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedEvent {
    #[serde(rename = "m")]
    pub model: String,
    #[serde(rename = "p")]
    pub project: String,
    #[serde(rename = "c", default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(rename = "a", default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<String>,
    #[serde(rename = "s")]
    pub session: String,
    #[serde(rename = "t")]
    pub timestamp: String,
    #[serde(rename = "i")]
    pub input: u64,
    #[serde(rename = "o")]
    pub output: u64,
    #[serde(rename = "r")]
    pub cache_read: u64,
    #[serde(rename = "w")]
    pub cache_write: u64,
}

impl CachedEvent {
    pub fn from_event(event: &UsageEvent) -> Self {
        Self {
            model: event.model.clone(),
            project: event.project.clone(),
            cwd: event.cwd.clone(),
            subagent: event.subagent.clone(),
            session: event.session.clone(),
            timestamp: event.timestamp.clone(),
            input: event.input,
            output: event.output,
            cache_read: event.cache_read,
            cache_write: event.cache_write,
        }
    }

    pub fn to_event(&self, harness: Harness) -> UsageEvent {
        UsageEvent {
            harness,
            model: self.model.clone(),
            project: self.project.clone(),
            cwd: self.cwd.clone(),
            subagent: self.subagent.clone(),
            session: self.session.clone(),
            timestamp: self.timestamp.clone(),
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
        }
    }
}

/// One deduplicated Claude Code event along with its `message.id` + `requestId` key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeCachedEntry {
    #[serde(rename = "mid")]
    pub message_id: String,
    #[serde(rename = "rid")]
    pub request_id: String,
    #[serde(rename = "e")]
    pub event: CachedEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaudeFileCache {
    pub stamp: FileStamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_stamp: Option<FileStamp>,
    /// Byte offset up to which complete lines were parsed.
    pub offset: u64,
    pub entries: Vec<ClaudeCachedEntry>,
    pub warnings: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgyFileCache {
    pub stamp: FileStamp,
    /// Byte offset up to which complete lines were parsed.
    pub offset: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub events: Vec<CachedEvent>,
    pub warnings: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpencodeDbCache {
    pub marker: SqliteMarker,
    pub events: Vec<CachedEvent>,
    pub warnings: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported_schema: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegacyFileCache {
    pub stamp: FileStamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<CachedEvent>,
    pub warnings: u64,
}

/// On-disk incremental usage cache across all harnesses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageCache {
    pub version: u32,
    #[serde(default)]
    pub claude_files: BTreeMap<String, ClaudeFileCache>,
    #[serde(default)]
    pub agy_files: BTreeMap<String, AgyFileCache>,
    #[serde(default)]
    pub opencode_dbs: BTreeMap<String, OpencodeDbCache>,
    #[serde(default)]
    pub opencode_legacy_files: BTreeMap<String, LegacyFileCache>,
    #[serde(default)]
    pub copilot_dbs: BTreeMap<String, OpencodeDbCache>,
    #[serde(skip)]
    dirty: bool,
}

impl Default for UsageCache {
    fn default() -> Self {
        Self {
            version: CACHE_VERSION,
            claude_files: BTreeMap::new(),
            agy_files: BTreeMap::new(),
            opencode_dbs: BTreeMap::new(),
            opencode_legacy_files: BTreeMap::new(),
            copilot_dbs: BTreeMap::new(),
            dirty: false,
        }
    }
}

impl UsageCache {
    /// Load cache from `path`. Missing, corrupt, or older-version files return an
    /// empty cache marked dirty so it will be written on save.
    ///
    /// Returns `(cache, rebuilt)` where `rebuilt` is true when an existing file was
    /// unreadable, corrupt, or had a mismatched version.
    pub fn load(path: &Path) -> (Self, bool) {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut cache = Self::default();
                cache.mark_dirty();
                return (cache, false);
            }
            Err(_) => {
                let mut cache = Self::default();
                cache.mark_dirty();
                return (cache, true);
            }
        };

        match serde_json::from_slice::<UsageCache>(&bytes) {
            Ok(cache) if cache.version == CACHE_VERSION => (cache, false),
            _ => {
                let mut cache = Self::default();
                cache.mark_dirty();
                (cache, true)
            }
        }
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Persist atomically (write sibling temp file, then rename) when dirty.
    pub fn save_if_dirty(&mut self, path: &Path) -> io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let payload =
            serde_json::to_vec(self).map_err(|err| io::Error::new(io::ErrorKind::Other, err))?;
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!("{CACHE_FILENAME}.tmp.{}.{seq}", std::process::id());
        let tmp_path = path.with_file_name(tmp_name);
        let write_result = (|| -> io::Result<()> {
            let mut file = File::create(&tmp_path)?;
            file.write_all(&payload)?;
            file.flush()?;
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        } else {
            self.dirty = false;
        }
        write_result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(input: u64, cache_read: u64) -> UsageTotals {
        UsageTotals {
            input,
            output: 7,
            cache_read,
            cache_write: 11,
        }
    }

    #[test]
    fn hit_ratio_is_cache_reads_over_prompt_tokens() {
        assert_eq!(hit_ratio(&prompt(1_000, 3_000)), Some(0.75));
        assert_eq!(hit_ratio(&prompt(1_000, 0)), Some(0.0));
        assert_eq!(hit_ratio(&prompt(0, 500)), Some(1.0));
    }

    #[test]
    fn no_prompt_tokens_has_no_ratio_rather_than_zero() {
        assert_eq!(hit_ratio(&prompt(0, 0)), None);
    }

    #[test]
    fn savings_are_cache_reads_at_input_minus_cache_read_price() {
        // claude-opus-5-5: $4 input, $0.20 cache read per million tokens.
        let saved =
            model_saved_usd(&Prices::builtin(), "claude-opus-5-5", &prompt(1, 3_000_000)).unwrap();
        assert!((saved - 11.4).abs() < 1e-9, "{saved}");
        assert_eq!(
            model_saved_usd(&Prices::builtin(), "claude-opus-5-5", &prompt(1_000_000, 0)),
            Some(0.0)
        );
    }

    #[test]
    fn unpriced_model_has_no_savings() {
        assert_eq!(
            model_saved_usd(&Prices::builtin(), "mystery-model-1", &prompt(1, 1_000)),
            None
        );
    }

    #[test]
    fn agy_reports_cache_reads_but_not_writes() {
        assert_eq!(
            CacheFields::of(Harness::Agy),
            CacheFields {
                read: true,
                write: false
            }
        );
        for h in [Harness::ClaudeCode, Harness::Opencode] {
            assert_eq!(
                CacheFields::of(h),
                CacheFields {
                    read: true,
                    write: true
                }
            );
        }
    }

    #[test]
    fn mixed_totals_need_every_harness_for_reads_and_any_for_writes() {
        assert_eq!(
            CacheFields::across(&[Harness::Agy]),
            CacheFields::of(Harness::Agy)
        );
        assert_eq!(
            CacheFields::across(&Harness::ALL),
            CacheFields {
                read: true,
                write: true
            }
        );
    }
}
