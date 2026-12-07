//! Parsers for vendor CLI model-listing output (`agy models`, `opencode models`).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// One model reported by a vendor CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredModel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// Output of parsing a CLI's stdout: deduplicated models plus count of skipped malformed lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParseResult {
    pub models: Vec<DiscoveredModel>,
    pub malformed: usize,
}

/// Parse `agy models` stdout: skips blank lines and the `Fetching available models...` status
/// line, then parses `<id>\t<display name>` rows.
pub fn parse_agy_models(stdout: &str) -> ParseResult {
    let mut seen = HashSet::new();
    let mut out = ParseResult::default();
    for raw in stdout.lines() {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("Fetching available models") {
            continue;
        }
        let Some((id_part, name_part)) = line.split_once('\t') else {
            out.malformed += 1;
            continue;
        };
        let id = id_part.trim();
        let display_name = name_part.trim();
        if id.is_empty() || id.chars().any(char::is_whitespace) || display_name.is_empty() {
            out.malformed += 1;
            continue;
        }
        if seen.insert(id.to_owned()) {
            out.models.push(DiscoveredModel {
                id: id.to_owned(),
                display_name: Some(display_name.to_owned()),
            });
        }
    }
    out
}

/// Parse `opencode models [provider]` stdout: one `<provider>/<model>` per line.
pub fn parse_opencode_models(stdout: &str) -> ParseResult {
    let mut seen = HashSet::new();
    let mut out = ParseResult::default();
    for raw in stdout.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let valid = !trimmed.chars().any(char::is_whitespace)
            && trimmed
                .split_once('/')
                .is_some_and(|(provider, model)| !provider.is_empty() && !model.is_empty());
        if !valid {
            out.malformed += 1;
            continue;
        }
        if seen.insert(trimmed.to_owned()) {
            out.models.push(DiscoveredModel {
                id: trimmed.to_owned(),
                display_name: None,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agy_models_and_counts_malformed_lines() {
        let input = "\
Fetching available models...\r\n\
\n\
gemini-4-neon-high\tGemini 4 Neon (High)\n\
claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)\n\
gemini-4-neon-high\tGemini 4 Neon (High)\n\
not-a-tab-line\n\
bad id\tHas Space\n\
missing-name\t   \n";
        let res = parse_agy_models(input);
        assert_eq!(res.malformed, 3);
        assert_eq!(
            res.models,
            vec![
                DiscoveredModel {
                    id: "gemini-4-neon-high".to_owned(),
                    display_name: Some("Gemini 4 Neon (High)".to_owned()),
                },
                DiscoveredModel {
                    id: "claude-opus-5-5-medium".to_owned(),
                    display_name: Some("Claude Opus 5.5 (Medium)".to_owned()),
                },
            ]
        );
    }

    #[test]
    fn parses_opencode_models_and_counts_malformed_lines() {
        let input = "\
zai-coding-plan/glm-5.3\n\
zai-coding-plan/glm-5.3-flash\n\
zai-coding-plan/glm-5.3\n\
\n\
no-provider-slash\n\
/leading-slash\n\
trailing-slash/\n\
bad provider/model\n";
        let res = parse_opencode_models(input);
        assert_eq!(res.malformed, 4);
        assert_eq!(
            res.models,
            vec![
                DiscoveredModel {
                    id: "zai-coding-plan/glm-5.3".to_owned(),
                    display_name: None,
                },
                DiscoveredModel {
                    id: "zai-coding-plan/glm-5.3-flash".to_owned(),
                    display_name: None,
                },
            ]
        );
    }
}
