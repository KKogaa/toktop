//! toktop's own quota cache: last good snapshot and last attempt per harness (ADR 0004 rule 7).

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::QuotaSnapshot;
use crate::sources::Harness;

const VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StoreEntry {
    /// When a fetch was last started, successful or not.
    pub last_attempt_ms: Option<i64>,
    /// Error of the last attempt; cleared by a successful one.
    pub error: Option<String>,
    /// Last good snapshots.
    #[serde(default)]
    pub snapshots: Vec<QuotaSnapshot>,
}

/// An exclusive `flock`, released on drop or when the process dies.
#[derive(Debug)]
pub struct FileLock(#[allow(dead_code)] File);

fn flock(path: &Path, operation: libc::c_int) -> io::Result<FileLock> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    // SAFETY: the descriptor stays open for as long as `file` lives.
    if unsafe { libc::flock(file.as_raw_fd(), operation) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(FileLock(file))
}

/// `Ok(None)` when another holder has the lock.
pub fn try_lock(path: &Path) -> io::Result<Option<FileLock>> {
    match flock(path, libc::LOCK_EX | libc::LOCK_NB) {
        Ok(lock) => Ok(Some(lock)),
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(err) => Err(err),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Store {
    version: u32,
    #[serde(default)]
    harnesses: BTreeMap<String, StoreEntry>,
}

impl Store {
    /// Missing, corrupt or other-version files read as empty.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<Store>(&text).ok())
            .filter(|store| store.version == VERSION)
            .unwrap_or_else(|| Store {
                version: VERSION,
                harnesses: BTreeMap::new(),
            })
    }

    /// Load, edit and save under a lock, so concurrent instances don't undo each other's writes.
    /// The lock is only held for the edit, never across a fetch. When the lock or the file can't
    /// be written, the edit still applies to what was read.
    pub fn update<T>(path: &Path, edit: impl FnOnce(&mut Self) -> T) -> T {
        let _lock = flock(&path.with_extension("json.lock"), libc::LOCK_EX).ok();
        let mut store = Self::load(path);
        let before = store.clone();
        let out = edit(&mut store);
        if store != before {
            let _ = store.save(path);
        }
        out
    }

    pub fn entry(&self, harness: Harness) -> Option<&StoreEntry> {
        self.harnesses.get(harness.name())
    }

    pub fn set(&mut self, harness: Harness, entry: StoreEntry) {
        self.harnesses.insert(harness.name().to_owned(), entry);
    }

    /// Write atomically so a second instance never reads a half-written file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, path)
    }
}
