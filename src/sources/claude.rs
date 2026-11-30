//! Claude Code: `~/.claude/projects/**/*.jsonl`. Parsing lands in story `claude-usage`.

use std::path::{Path, PathBuf};

pub fn roots(home: &Path) -> Vec<PathBuf> {
    vec![home.join(".claude").join("projects")]
}
