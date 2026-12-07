//! On-disk cache for CLI-discovered model lists (`$XDG_CACHE_HOME/toktop/models.json`).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::parse::DiscoveredModel;

const VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheEntry {
    /// When a CLI fetch was last started, successful or not (epoch ms).
    pub last_attempt_ms: Option<i64>,
    /// When the cached `models` list was last fetched successfully (epoch ms).
    pub fetched_at_ms: Option<i64>,
    /// Error from the last attempt; cleared by a successful fetch.
    pub error: Option<String>,
    /// Last good model list returned by the CLI.
    #[serde(default)]
    pub models: Vec<DiscoveredModel>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ModelStore {
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, CacheEntry>,
}

impl ModelStore {
    /// Missing, corrupt, or other-version files read as empty.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<ModelStore>(&text).ok())
            .filter(|store| store.version == VERSION)
            .unwrap_or_else(|| ModelStore {
                version: VERSION,
                entries: BTreeMap::new(),
            })
    }

    pub fn entry(&self, key: &str) -> Option<&CacheEntry> {
        self.entries.get(key)
    }

    pub fn set(&mut self, key: &str, entry: CacheEntry) {
        self.entries.insert(key.to_owned(), entry);
    }

    /// Write atomically so concurrent invocations never see a half-written cache.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, path)
    }
}
