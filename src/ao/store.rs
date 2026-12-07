//! Cache for `ao` CLI session metadata at `$XDG_CACHE_HOME/toktop/ao.json`
//! (fallback `~/.cache/toktop/ao.json`). Stores only non-secret parsed fields.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::client::{AoPr, ProjectAgentConfigs};

const VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedAoSession {
    pub id: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub prs: Vec<AoPr>,
    #[serde(default)]
    pub is_terminated: bool,
    #[serde(default)]
    pub last_activity_at: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AoStore {
    version: u32,
    pub last_attempt_ms: Option<i64>,
    pub fetched_at_ms: Option<i64>,
    pub error: Option<String>,
    #[serde(default)]
    pub include_terminated: bool,
    #[serde(default)]
    pub sessions: Vec<CachedAoSession>,
    #[serde(default)]
    pub project_configs: BTreeMap<String, ProjectAgentConfigs>,
}

impl AoStore {
    /// Missing, corrupt, or other-version files read as empty.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<AoStore>(&text).ok())
            .filter(|store| store.version == VERSION)
            .unwrap_or_else(|| AoStore {
                version: VERSION,
                ..AoStore::default()
            })
    }

    pub fn new_snapshot(
        now_ms: i64,
        include_terminated: bool,
        sessions: Vec<CachedAoSession>,
        project_configs: BTreeMap<String, ProjectAgentConfigs>,
    ) -> Self {
        Self {
            version: VERSION,
            last_attempt_ms: Some(now_ms),
            fetched_at_ms: Some(now_ms),
            error: None,
            include_terminated,
            sessions,
            project_configs,
        }
    }

    /// Write atomically so another instance never reads a half-written file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, path)
    }
}
