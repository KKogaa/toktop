//! OpenCode: `~/.local/share/opencode/opencode.db` (SQLite). Parsing lands in story `opencode-usage`.

use std::path::{Path, PathBuf};

pub fn roots(home: &Path) -> Vec<PathBuf> {
    vec![home
        .join(".local")
        .join("share")
        .join("opencode")
        .join("opencode.db")]
}
