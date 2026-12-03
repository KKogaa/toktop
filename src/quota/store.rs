//! toktop's own quota cache: last good snapshot and last attempt per harness (ADR 0004 rule 7).

use std::collections::BTreeMap;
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

#[derive(Debug, Default, Serialize, Deserialize)]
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
