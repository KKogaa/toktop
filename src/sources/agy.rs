//! Antigravity: `~/.gemini/antigravity-{acp,cli}/brain/*/.system_generated/logs/transcript.jsonl`.
//! Parsing lands in story `agy-usage`.

use std::path::{Path, PathBuf};

pub fn roots(home: &Path) -> Vec<PathBuf> {
    ["antigravity-acp", "antigravity-cli"]
        .iter()
        .map(|d| home.join(".gemini").join(d).join("brain"))
        .collect()
}
